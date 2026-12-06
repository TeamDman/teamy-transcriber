use super::transcript_merge_output::TranscriptMergeOutput;
use crate::cli::output::CliOutput;
use crate::transcript::TranscriptMergeRequest;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use std::time::Duration;
use teamy_cancellation::CancellationScope;

/// Merge the complete records currently present in two timestamped transcript files.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct TranscriptMergeArgs {
    /// Timestamped transcript file written by microphone capture.
    #[facet(args::named)]
    pub mic: String,
    /// Timestamped transcript file written by playback capture.
    #[facet(args::named)]
    pub playback: String,
    /// Also copy the readable transcript to the clipboard when there are entries.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub copy: bool,
}

impl TranscriptMergeArgs {
    /// # Errors
    /// Returns an error if an input transcript cannot be read or a record is invalid.
    pub fn invoke(self, cancellation: &CancellationScope) -> Result<CliOutput> {
        let entries = TranscriptMergeRequest {
            mic: self.mic.into(),
            playback: self.playback.into(),
        }
        .merge(cancellation)?;
        Ok(CliOutput::custom(
            TranscriptMergeOutput {
                entries,
                copy: self.copy,
            },
            Some(Duration::from_secs(5)),
        ))
    }
}
