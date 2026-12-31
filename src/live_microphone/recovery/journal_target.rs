//! Resolve a deferred pair against the same storage scope as its audio.
//! Recheck at creation time, including for a supplemental retry journal.
use super::Fault;
use crate::history::TranscriptFolder;
use crate::live_microphone::StudioTranscriptFile;
use crate::paths::AppHome;
use crate::recording_prune::checked_directory;
use crate::storage::RecordingStore;
use crate::ui_egui::transcript_directory::TranscriptDirectory;
use chrono::DateTime;
use chrono::Utc;
use eyre::Result;
use std::fs;
use std::path::PathBuf;

pub(super) struct JournalTarget {
    home: AppHome,
    directory: PathBuf,
    labels: [String; 2],
}

impl JournalTarget {
    pub(super) fn new(store: &RecordingStore, target: &(PathBuf, [String; 2])) -> Self {
        Self {
            home: AppHome(store.root().to_owned()),
            directory: target.0.clone(),
            labels: target.1.clone(),
        }
    }

    pub(super) fn open(&self, at: DateTime<Utc>, fault: Fault) -> Result<StudioTranscriptFile> {
        if self.directory == self.home.join("transcripts") {
            // The private library always uses its own default directory.
            // Never create a child through a newly redirected library root.
            fs::create_dir_all(self.home.as_ref())?;
            checked_directory(self.home.as_ref())?;
            fs::create_dir_all(&self.directory)?;
            checked_directory(&self.directory)?;
        } else {
            // A custom folder belongs to the regular library. The same
            // canonical path checks protect History and the live writer.
            let choice = TranscriptDirectory::Custom(self.directory.clone());
            TranscriptFolder::resolve(&self.home, &choice, false)?.validate(true)?;
        }
        StudioTranscriptFile::open(&self.directory, at, self.labels.clone(), fault)
    }
}
