use super::checked_directory;
use crate::domain::AssetKind;
use crate::domain::Event;
use crate::domain::EventRecord;
use crate::domain::RecordingId;
use crate::domain::RecordingStatus;
use crate::storage::RecordingStore;
use crate::storage::path_safety::direct;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use sha2::Digest;
use sha2::Sha256;
use std::fs;
use std::fs::File;
use std::io::Read;
use std::path::Path;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Candidate {
    pub id: RecordingId,
    pub digest: [u8; 32],
    pub size: u64,
    pub non_silent: bool,
    pub duration_us: u64,
    pub playback: bool,
}

#[cfg(windows)]
pub(super) fn one_link(file: &File) -> Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION;
    use windows::Win32::Storage::FileSystem::GetFileInformationByHandle;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns the handle throughout the query, info is writable.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &raw mut info) }?;
    Ok(info.nNumberOfLinks == 1)
}

#[cfg(unix)]
pub(super) fn one_link(file: &File) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink() == 1)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn one_link(_: &File) -> Result<bool> {
    Ok(false)
}

pub(super) fn owned_file(path: &Path, hash: &mut Sha256) -> Result<File> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && direct(path, &meta)?,
        "not a regular capture file"
    );
    let file = File::open(path)?;
    ensure!(one_link(&file)?, "linked recording");
    let modified = meta.modified()?.duration_since(std::time::UNIX_EPOCH)?;
    hash.update(modified.as_nanos().to_le_bytes());
    hash.update(meta.len().to_le_bytes());
    Ok(file)
}

impl Candidate {
    pub(super) fn receipt(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(self.id.to_string());
        hash.update(self.digest);
        hash.finalize().into()
    }

    /// Only a complete unedited three-event capture can qualify. Arbitrary
    /// imports, incomplete work, derivatives and even empty clip plans stay put.
    pub(super) fn inspect(
        original: &Path,
        directory: &Path,
        id: RecordingId,
        below_ms: u32,
    ) -> Result<Self> {
        let source = directory.join("source");
        checked_directory(directory)?;
        checked_directory(&source)?;
        ensure!(
            fs::read_dir(directory)?.count() == 3 && fs::read_dir(&source)?.count() == 1,
            "recording has additional files or pending work"
        );
        let mut hash = Sha256::new();
        let manifest = directory.join("manifest.json");
        let events = directory.join("events.ndjson");
        let mf = owned_file(&manifest, &mut hash)?;
        let ev = owned_file(&events, &mut hash)?;
        ensure!(
            mf.metadata()?.len() <= 64 * 1024 && ev.metadata()?.len() <= 64 * 1024,
            "not a bare capture"
        );
        let mut materialized = String::new();
        (&mf).take(65_537).read_to_string(&mut materialized)?;
        ensure!(materialized.len() <= 65_536, "manifest changed");
        let rec = RecordingStore::parse_manifest(id, &materialized)?;
        ensure!(
            rec.id == id
                && rec.status == RecordingStatus::Saved
                && rec.failure.is_none()
                && rec.clip_plan.is_none()
                && rec.clips.is_empty()
                && rec.transcripts.is_empty(),
            "recording is incomplete or has results"
        );
        let name = match rec.source.kind {
            AssetKind::MicrophoneRecording => "microphone.wav",
            AssetKind::PlaybackRecording => "playback.wav",
            _ => return Err(eyre!("not live audio")),
        };
        ensure!(
            Path::new(&rec.source.path) == original.join(id.to_string()).join("source").join(name),
            "external source"
        );
        let mut contents = String::new();
        (&ev).take(65_537).read_to_string(&mut contents)?;
        ensure!(contents.len() <= 65_536, "journal changed");
        let records = contents
            .lines()
            .map(facet_json::from_str::<EventRecord>)
            .collect::<Result<Vec<_>, _>>()?;
        ensure!(
            matches!(records.as_slice(), [
            EventRecord {event: Event::RecordingCreated {source, ..}, ..},
            EventRecord {event: Event::RecordingStarted {..}, ..},
            EventRecord {event: Event::RecordingSaved {..}, ..}
        ] if *source == rec.source)
                && records
                    .iter()
                    .zip(1_u64..)
                    .all(|(r, n)| r.event.recording_id() == id
                        && r.sequence == n
                        && r.schema_version == crate::domain::EVENT_SCHEMA_VERSION),
            "unexpected or incomplete capture journal"
        );
        hash.update(contents);
        hash.update(materialized);
        let mut file = owned_file(&source.join(name), &mut hash)?;
        let bytes = file.metadata()?.len();
        let (non_silent, duration_us) = inspect_wave(&mut file, bytes, below_ms, &mut hash)?;
        Ok(Self {
            id,
            digest: hash.finalize().into(),
            size: bytes + mf.metadata()?.len() + ev.metadata()?.len(),
            non_silent,
            duration_us,
            playback: name == "playback.wav",
        })
    }
}

/// Match only the exact `WAVE_FORMAT_EXTENSIBLE` layout written by our
/// mono float32 capture writer. Read a fixed header before any samples, so
/// large, uncertain or malformed files are out of scope. Hash every byte.
fn inspect_wave(
    file: &mut File,
    bytes: u64,
    below_ms: u32,
    hash: &mut Sha256,
) -> Result<(bool, u64)> {
    const IEEE_FLOAT: [u8; 16] = [3, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113];
    let mut header = [0u8; 68];
    file.read_exact(&mut header)?;
    let field =
        |i: usize| u32::from_le_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]);
    let rate = field(24);
    let data_len = field(64);
    ensure!(
        &header[..4] == b"RIFF"
            && u64::from(field(4)) + 8 == bytes
            && &header[8..16] == b"WAVEfmt "
            && field(16) == 40
            && header[20..24] == [254, 255, 1, 0]
            && (8_000..=384_000).contains(&rate)
            && field(28) == rate * 4
            && header[32..44] == [4, 0, 32, 0, 22, 0, 32, 0, 1, 0, 0, 0]
            && header[44..60] == IEEE_FLOAT
            && &header[60..64] == b"data"
            && data_len > 0
            && data_len.is_multiple_of(4)
            && bytes == 68 + u64::from(data_len)
            && u64::from(data_len / 4) * 1000 < u64::from(below_ms) * u64::from(rate),
        "not a short complete native capture"
    );
    hash.update(header);
    let mut non_silent = false;
    let mut remaining = usize::try_from(data_len)?;
    let mut buffer = [0; 8192];
    while remaining > 0 {
        let n = remaining.min(buffer.len());
        let block = &mut buffer[..n];
        file.read_exact(block)?;
        hash.update(&*block);
        for raw in block.as_chunks::<4>().0 {
            let sample = f32::from_le_bytes(*raw);
            ensure!(sample.is_finite(), "invalid sample");
            non_silent |= sample != 0.0;
        }
        remaining -= n;
    }
    ensure!(
        file.read(&mut buffer[..1])? == 0,
        "capture changed during inspection"
    );
    Ok((
        non_silent,
        u64::from(data_len / 4) * 1_000_000 / u64::from(rate),
    ))
}
