use crate::cli::output::CliOutput;
use crate::domain::ClipId;
use crate::domain::Command;
use crate::domain::RecordingId;
use crate::domain::TimeRange;
use crate::paths::AppHome;
use crate::storage::RecordingStore;
use arbitrary::Arbitrary;
use eyre::Context;
use eyre::Result;
use facet::Facet;
use figue as args;
use std::time::Duration;

/// Manage immutable recording clips.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct ClipArgs {
    /// The clip subcommand to run.
    #[facet(args::subcommand)]
    pub command: ClipCommand,
}

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[repr(u8)]
pub enum ClipCommand {
    /// Add one source-time clip to a recording.
    Add(ClipAddArgs),
}

/// Summary of a newly added recording clip.
#[derive(Facet, Debug)]
pub struct ClipAddReport {
    pub recording_id: String,
    pub clip_id: String,
    pub start_us: u64,
    pub end_us: u64,
}

/// Add an immutable source-time clip to a persisted recording.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct ClipAddArgs {
    /// Recording UUID returned by recording create.
    #[facet(args::positional)]
    pub recording_id: RecordingId,
    /// Inclusive start position in microseconds.
    #[facet(args::positional)]
    pub start_us: u64,
    /// Exclusive end position in microseconds.
    #[facet(args::positional)]
    pub end_us: u64,
}

impl ClipArgs {
    /// # Errors
    ///
    /// Returns an error when the clip command cannot be persisted.
    pub async fn invoke(self, app_home: &AppHome) -> Result<CliOutput> {
        match self.command {
            ClipCommand::Add(args) => args.invoke(app_home).await,
        }
    }
}

impl ClipAddArgs {
    /// # Errors
    ///
    /// Returns an error when the recording ID or range is invalid, or the
    /// recording event receipt cannot be updated.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self, app_home: &AppHome) -> Result<CliOutput> {
        let source_range = TimeRange::new(self.start_us, self.end_us)?;
        let store = RecordingStore::new(app_home.as_ref());
        let mut state = store
            .load_state(self.recording_id)
            .wrap_err("failed to load recording event state")?;
        let clip_id = ClipId::new();
        store
            .apply_command(
                &mut state,
                Command::AddClip {
                    recording_id: self.recording_id,
                    clip_id,
                    source_range,
                },
            )
            .wrap_err("failed to persist clip")?;

        Ok(CliOutput::facet(
            ClipAddReport {
                recording_id: self.recording_id.to_string(),
                clip_id: clip_id.to_string(),
                start_us: source_range.start_us,
                end_us: source_range.end_us,
            },
            Some(Duration::from_secs(1)),
        ))
    }
}
