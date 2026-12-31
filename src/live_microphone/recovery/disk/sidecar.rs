//! Prepare remaining outputs, flush them, then publish under the recording pin.
//! Each success has an independent receipt. A manifest can only follow its log.
use super::CaptureReceipt;
use super::Fault;
use super::PendingCapture;
use super::Results;
use super::check_dir;
use super::checked_file;
use super::digest;
use super::wav;
use crate::storage::RecordingStore;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use sha2::Digest;
use sha2::Sha256;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use tempfile::NamedTempFile;

struct Sidecar {
    tmp: NamedTempFile,
    path: PathBuf,
    hash: [u8; 32],
}

pub(in crate::live_microphone::recovery) fn publish_new(
    path: &Path,
    body: &[u8],
) -> Result<[u8; 32]> {
    let prepared = Sidecar::bytes(path.to_owned(), body)?;
    prepared.tmp.as_file().sync_all()?;
    prepared.publish()
}

impl Sidecar {
    fn bytes(path: PathBuf, body: &[u8]) -> Result<Self> {
        let mut tmp = NamedTempFile::new_in(path.parent().ok_or_else(|| eyre!("missing parent"))?)?;
        tmp.write_all(body)?;
        Ok(Self {
            tmp,
            path,
            hash: Sha256::digest(body).into(),
        })
    }

    fn normalized(dir: &Path, row: &PendingCapture) -> Result<Self> {
        row.fault.check("normalize")?;
        let audio = dir.join("audio");
        fs::create_dir_all(&audio)?;
        check_dir(dir, &audio, Path::new("audio"))?;
        let mut tmp = NamedTempFile::new_in(&audio)?;
        let hash = wav::write(tmp.as_file_mut(), &row.pcm()?, 16_000, None)?;
        Ok(Self {
            tmp,
            path: audio.join("normalized-16khz-mono.wav"),
            hash,
        })
    }

    fn sync(self, fault: &Fault, point: &'static str) -> Result<Self> {
        fault.check(point)?;
        self.tmp.as_file().sync_all()?;
        Ok(self)
    }

    fn publish(self) -> Result<[u8; 32]> {
        checked_file(self.tmp.path(), 32 * 1024 * 1024)?;
        self.tmp.persist_noclobber(&self.path)?;
        Ok(self.hash)
    }

    fn replace(self, expected: Option<[u8; 32]>) -> Result<[u8; 32]> {
        ensure!(
            Some(digest(&self.path)?) == expected,
            "capture metadata changed before publication"
        );
        self.tmp.persist(&self.path)?;
        Ok(self.hash)
    }
}

impl CaptureReceipt {
    pub(super) fn save_outputs(
        &mut self,
        dir: &Path,
        row: &PendingCapture,
        results: &Results,
        events: Vec<u8>,
    ) -> Result<()> {
        let phones = results
            .phones
            .as_ref()
            .filter(|_| self.phones.is_none())
            .map(|chunks| {
                row.fault.check("phones.json")?;
                let bytes = facet_json::to_string_pretty(chunks.as_ref())?;
                Sidecar::bytes(dir.join("phones.json"), bytes.as_bytes())
            });
        let normalized = ((row.words || row.phones) && self.normalized.is_none())
            .then(|| Sidecar::normalized(dir, row));

        // Preparing the manifest can fail even after the log write succeeded.
        // Keep that log eligible for publication and retry only the manifest.
        let mut log = None;
        let manifest = results
            .words
            .as_ref()
            .filter(|_| self.manifest.is_none())
            .map(|words| {
                let (updated, state) = self.word_snapshot(row, words, events)?;
                if let Some(body) = updated {
                    row.fault.check("lifecycle-append")?;
                    log = Some(Ok(Sidecar::bytes(row.store.events_path(row.id), &body)?));
                }
                row.fault.check("manifest")?;
                let recording = state
                    .recording(row.id)
                    .ok_or_else(|| eyre!("missing live recording"))?;
                let bytes = RecordingStore::manifest_bytes(recording)?;
                Sidecar::bytes(row.store.manifest_path(row.id), &bytes)
            });

        let [phones, normalized, log, manifest] = [
            (phones, "phones-sync"),
            (normalized, "normalize-sync"),
            (log, "lifecycle-sync"),
            (manifest, "manifest-sync"),
        ]
        .map(|(pending, point)| {
            pending.map(|file| file.and_then(|file| file.sync(&row.fault, point)))
        });
        let mut errors = Vec::new();
        for (file, label, saved) in [
            (phones, "phones.json", &mut self.phones),
            (normalized, "normalized WAV", &mut self.normalized),
        ] {
            if let Some(outcome) = file {
                match outcome.and_then(Sidecar::publish) {
                    Ok(hash) => *saved = Some(hash),
                    Err(e) => errors.push(format!("{label}: {e:#}")),
                }
            }
        }
        let lifecycle = (|| -> Result<()> {
            if let Some(file) = log {
                self.events_hash = Some(file?.replace(self.events_hash)?);
                self.word_events = true;
            }
            if let Some(file) = manifest {
                self.manifest = Some(file?.replace(self.initial_manifest)?);
            }
            Ok(())
        })();
        if let Err(e) = lifecycle {
            errors.push(format!("clip lifecycle: {e:#}"));
        }
        ensure!(errors.is_empty(), "{}", errors.join(" / "));
        Ok(())
    }
}
