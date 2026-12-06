use crate::cli::output::CliOutput;
use crate::cli::transcript::live::TranscriptLiveArgs;
use crate::cli::transcript::merge::TranscriptMergeArgs;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Transcribe a call live or merge timestamped transcript files.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct TranscriptArgs {
    /// The transcript subcommand to run.
    #[facet(args::subcommand)]
    pub command: TranscriptCommand,
}

/// Transcript subcommands.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[repr(u8)]
pub enum TranscriptCommand {
    /// Transcribe microphone and playback audio live in one process.
    Live(TranscriptLiveArgs),
    /// Combine microphone and playback transcripts in capture order.
    Merge(TranscriptMergeArgs),
}

impl TranscriptArgs {
    /// # Errors
    /// Returns capture, model or transcript errors.
    pub fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        match self.command {
            TranscriptCommand::Live(args) => args.invoke(app_home, cache_home, cancellation),
            TranscriptCommand::Merge(args) => args.invoke(cancellation),
        }
    }
}
