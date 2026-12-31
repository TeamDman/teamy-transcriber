use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::recording_cleanup;
use crate::storage::RecordingStore;
use arbitrary::Arbitrary;
use eyre::Context;
use eyre::Result;
use facet::Facet;
use figue as args;
use std::time::Duration;

/// Remove completed microphone and playback recordings, preserving unfinished work and imported media.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct RecordingCleanArgs {
    /// Show how many recordings would be removed without deleting anything.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub dry_run: bool,
}

/// Summary of completed recordings removed or eligible for cleanup.
#[derive(Facet, Debug)]
pub struct RecordingCleanReport {
    pub dry_run: bool,
    pub eligible: usize,
    pub removed: usize,
    pub preserved: usize,
}

impl RecordingCleanArgs {
    /// # Errors
    /// Returns an error if recordings cannot be inspected or an eligible directory cannot be removed.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self, app_home: &AppHome) -> Result<CliOutput> {
        let store = RecordingStore::new(app_home.as_ref());
        let recordings = store
            .list_recordings()
            .wrap_err("failed to inspect recordings before cleanup")?;
        let eligible: Vec<_> = recordings
            .iter()
            .filter(|recording| {
                recording_cleanup::is_completed_capture(&store, recording)
                    && !recording_cleanup::protected_from_clean(&store, recording.id)
            })
            .map(|recording| recording.id)
            .collect();
        let mut removed = 0;
        if !self.dry_run {
            for id in &eligible {
                eyre::ensure!(
                    !recording_cleanup::protected_from_clean(&store, *id),
                    "recording {id} changed during cleanup"
                );
                recording_cleanup::remove_completed_capture(&store, *id).wrap_err_with(|| {
                    format!(
                        "recording clean removed {removed} recording(s) before stopping at {id}; rerun after resolving the error"
                    )
                })?;
                removed += 1;
            }
        }
        Ok(CliOutput::facet(
            RecordingCleanReport {
                dry_run: self.dry_run,
                eligible: eligible.len(),
                removed,
                preserved: recordings.len() - eligible.len(),
            },
            Some(Duration::from_secs(10)),
        ))
    }
}
