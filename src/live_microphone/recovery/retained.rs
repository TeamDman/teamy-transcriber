use super::CaptureReceipt;
use super::MAX_RATE;
use super::PendingCapture;
use super::RecoveryQueue;
use super::Results;
use super::SavePhase;
use super::disk;
use super::recovery_artifact::RecoveryArtifact;
use crate::capture::LiveAudioSource;
use crate::domain::AssetKind;
use crate::domain::Event;
use crate::domain::EventRecord;
use crate::domain::RecordingId;
use crate::domain::RecordingStatus;
use crate::recording_prune::checked_directory;
use crate::recording_prune::checked_file;
use crate::storage::RecordingStore;
use chrono::Utc;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use sha2::Digest;
use sha2::Sha256;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use uuid::Uuid;

const MAX_WAV: u64 = (MAX_RATE as u64) * 30 * 4 + 4096;

fn confirmed_source(store: &RecordingStore, id: RecordingId) -> Result<LiveAudioSource> {
    let dir = store.recording_dir(id);
    for path in [
        store.root(),
        &store.root().join("recordings"),
        &dir,
        &dir.join("source"),
    ] {
        checked_directory(path)?;
    }
    // The original failure can have torn the *tail* of events.ndjson or
    // manifest.json. Only the three acquisition receipts are needed.
    let events = store.events_path(id);
    let source = if events.try_exists()? {
        let mut buf = Vec::new();
        checked_file(&events, 16 * 1024 * 1024)?
            .take(256 * 1024)
            .read_to_end(&mut buf)?;
        let first = buf
            .split(|b| *b == b'\n')
            .take(3)
            .enumerate()
            .map(|(index, line)| -> Result<EventRecord> {
                let line_no = index + 1;
                let text = std::str::from_utf8(line)
                    .wrap_err_with(|| format!("capture receipt line {line_no}"))?;
                facet_json::from_str(text).map_err(|error| {
                    eyre!(
                        "capture receipt line {line_no}: {}",
                        crate::diagnostic::json(&error)
                    )
                })
            })
            .collect::<Result<Vec<_>>>()
            .map_err(|e| eyre!("capture receipts are incomplete: {e:#}"))?;
        let [
            EventRecord {
                event: Event::RecordingCreated { source, .. },
                ..
            },
            EventRecord {
                event: Event::RecordingStarted { .. },
                ..
            },
            EventRecord {
                event: Event::RecordingSaved { .. },
                ..
            },
        ] = first.as_slice()
        else {
            return Err(eyre!("only finalized live recordings can be retried"));
        };
        ensure!(
            first.iter().all(|e| e.event.recording_id() == id),
            "recording ID mismatch"
        );
        source.clone()
    } else {
        let mut bytes = Vec::new();
        checked_file(&store.manifest_path(id), 4 * 1024 * 1024)?
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|e| eyre!("invalid capture manifest encoding: {e}"))?;
        let rec = RecordingStore::parse_manifest(id, text)
            .map_err(|e| eyre!("capture manifest is incomplete: {e}"))?;
        ensure!(
            rec.status == RecordingStatus::Saved,
            "only finalized live recordings can be retried"
        );
        rec.source
    };
    let kind = match source.kind {
        AssetKind::MicrophoneRecording => LiveAudioSource::Microphone,
        AssetKind::PlaybackRecording => LiveAudioSource::Playback,
        _ => {
            return Err(eyre!(
                "retry is limited to acquired microphone or playback windows"
            ));
        }
    };
    ensure!(
        Path::new(&source.path) == dir.join(format!("source/{}.wav", kind.name())),
        "recording source does not match its library and ID"
    );
    Ok(kind)
}

fn source_bytes(store: &RecordingStore, id: RecordingId, kind: LiveAudioSource) -> Result<Vec<u8>> {
    let path = store
        .recording_dir(id)
        .join(format!("source/{}.wav", kind.name()));
    let mut bytes = Vec::new();
    checked_file(&path, MAX_WAV)?
        .take(MAX_WAV + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= usize::try_from(MAX_WAV)?, "source changed");
    Ok(bytes)
}

impl RecoveryQueue {
    pub(super) fn retained(
        &self,
        store: RecordingStore,
        id: RecordingId,
        words: bool,
        phones: bool,
    ) -> Result<Arc<PendingCapture>> {
        ensure!(words || phones, "select words, phonemes, or both");
        ensure!(
            !self.high(),
            "recovery queue full. Flush before retrying another recording"
        );
        ensure!(
            self.find(id).is_none(),
            "already in memory. Use Retry missing on this item"
        );
        let _pin = store.pin(id)?;
        let source = confirmed_source(&store, id)?;
        let bytes = source_bytes(&store, id, source)?;
        let hash = Sha256::digest(&bytes).into();
        let mut wav = hound::WavReader::new(bytes.as_slice())?;
        let spec = wav.spec();
        let rate = spec.sample_rate;
        ensure!(
            spec.channels == 1
                && spec.sample_format == hound::SampleFormat::Float
                && spec.bits_per_sample == 32
                && (1..=MAX_RATE).contains(&rate)
                && (1..=rate * 30).contains(&wav.duration()),
            "expected a complete native mono float WAV of at most 30 seconds"
        );
        let samples = wav
            .samples::<f32>()
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ensure!(
            samples.len() == usize::try_from(wav.duration())?
                && samples.iter().all(|v| v.is_finite()),
            "invalid or incomplete audio"
        );
        let row = Arc::new(PendingCapture {
            id,
            source,
            store,
            at: Utc::now(),
            duration_ms: (samples.len() as u64) * 1000 / u64::from(rate),
            samples: samples.into(),
            rate,
            keep: true,
            words,
            phones,
            target: None,
            session: Uuid::new_v4(),
            fault: self.fault.clone(),
            counter: Arc::default(),
            seq: OnceLock::default(),
            results: Mutex::default(),
            receipt: Mutex::new(CaptureReceipt {
                source: true,
                source_hash: Some(hash),
                ..Default::default()
            }),
            journal: Mutex::default(),
            binding: Mutex::default(),
            explicit: OnceLock::new(),
            ready: AtomicBool::default(),
            local_only: AtomicBool::default(),
            released: AtomicBool::default(),
            retained: true,
            preserve: AtomicBool::default(),
        });
        self.admit(Arc::clone(&row))?;
        Ok(row)
    }
}

impl CaptureReceipt {
    pub(super) fn save_retained(&mut self, row: &PendingCapture, result: &Results) -> Result<()> {
        self.source = false;
        let _pin = row.store.pin(row.id)?;
        ensure!(
            confirmed_source(&row.store, row.id)? == row.source,
            "source changed"
        );
        let hash = Sha256::digest(source_bytes(&row.store, row.id, row.source)?);
        ensure!(
            Some(hash.into()) == self.source_hash,
            "recording audio changed. No files were replaced"
        );
        self.source = true;
        let dir = row.store.recording_dir(row.id);
        let mut errors = Vec::new();
        for (suffix, done, words, phonemes) in [
            (
                "words",
                &mut self.manifest,
                result.words.as_deref().cloned(),
                None,
            ),
            (
                "phonemes",
                &mut self.phones,
                None,
                result.phones.as_deref().cloned(),
            ),
        ] {
            let name = dir.join(format!("recovery-{}-{suffix}.json", row.session));
            disk::recheck(&name, done)?;
            if done.is_some() || (words.is_none() && phonemes.is_none()) {
                continue;
            }
            let artifact = RecoveryArtifact {
                schema_version: 1,
                recording_id: row.id,
                attempt_id: row.session.to_string(),
                requested_at: row.at.to_rfc3339(),
                source_sha256: format!("{hash:x}"),
                words,
                phonemes,
            };
            let outcome = (|| -> Result<()> {
                row.fault.check(if suffix == "words" {
                    "retry-words"
                } else {
                    "retry-phonemes"
                })?;
                let body = facet_json::to_string_pretty(&artifact)?;
                disk::publish(&name, body.as_bytes(), false)?;
                *done = Some(Sha256::digest(body.as_bytes()).into());
                Ok(())
            })();
            if let Err(e) = outcome {
                errors.push(format!("{suffix}: {e:#}"));
            }
        }
        ensure!(errors.is_empty(), "{}", errors.join(" / "));
        self.issue = None;
        if !result.failed()
            && (!row.words || self.manifest.is_some())
            && (!row.phones || self.phones.is_some())
        {
            self.phase = SavePhase::Released;
        }
        Ok(())
    }
}
