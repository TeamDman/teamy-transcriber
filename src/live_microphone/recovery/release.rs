//! A failed window may need a temporary recovery WAV even with Keep recordings
//! off. Once every requested result is safe, retire only files this receipt
//! owns. Never recursively remove a directory that another tool could edit.
use super::CaptureReceipt;
use super::PendingCapture;
use super::SavePhase;
use super::disk::digest;
use crate::recording_prune::checked_directory;
use crate::recording_prune::checked_file;
use crate::storage::recording_access::reserve_move;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

fn only_entries(dir: &Path, names: &[&str]) -> Result<()> {
    checked_directory(dir)?;
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        ensure!(
            names.iter().any(|allowed| name == *allowed),
            "unexpected files in temporary capture. Preserve them elsewhere before flushing"
        );
    }
    Ok(())
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

impl CaptureReceipt {
    pub(super) fn release_temporary(&mut self, row: &PendingCapture) -> Result<()> {
        ensure!(
            !row.keep_source() && !row.retained,
            "cannot retire a retained recording"
        );
        let store = &row.store;
        let dir = store.recording_dir(row.id);
        checked_directory(store.root())?;
        checked_directory(&store.root().join("recordings"))?;
        checked_directory(&dir)?;
        let _exclusive = reserve_move(&dir)?;
        only_entries(
            &dir,
            &[
                ".capture-pending",
                "source",
                "audio",
                "events.ndjson",
                "manifest.json",
                "phones.json",
            ],
        )?;
        let marker = dir.join(".capture-pending");
        if self.phase != SavePhase::Releasing || exists(&marker)? {
            checked_file(&marker, 0)?;
        }
        let source = dir.join("source");
        let wav = format!("{}.wav", row.source.name());
        if exists(&source)? {
            only_entries(&source, &[&wav])?;
        }
        let audio = dir.join("audio");
        if exists(&audio)? {
            only_entries(&audio, &["normalized-16khz-mono.wav"])?;
        }
        let targets = [
            (audio.join("normalized-16khz-mono.wav"), self.normalized),
            (dir.join("phones.json"), self.phones),
            (
                store.manifest_path(row.id),
                self.manifest.or(self.initial_manifest),
            ),
            (store.events_path(row.id), self.events_hash),
            (source.join(wav), self.source_hash),
        ];
        // Validate the entire set before the first removal. On a sharing
        // violation remember the cleanup stage and resume only that work.
        let mut owned = Vec::new();
        for (path, expected) in targets {
            if exists(&path)? {
                let expected = expected.ok_or_else(|| eyre!("unowned capture artifact"))?;
                ensure!(
                    digest(&path)? == expected,
                    "temporary capture changed on disk"
                );
                owned.push(path);
            } else {
                ensure!(
                    self.phase == SavePhase::Releasing || expected.is_none(),
                    "temporary capture is incomplete"
                );
            }
        }
        self.phase = SavePhase::Releasing;
        for path in owned {
            fs::remove_file(&path)?;
            if path.parent() == Some(source.as_path()) {
                self.source = false;
            }
            row.fault.check("release")?;
        }
        self.source = false;
        for folder in [audio, source] {
            if exists(&folder)? {
                fs::remove_dir(folder)?;
            }
        }
        if exists(&marker)? {
            fs::remove_file(&marker)?;
        }
        fs::remove_dir(dir)?;
        self.phase = SavePhase::Released;
        self.issue = None;
        Ok(())
    }
}
