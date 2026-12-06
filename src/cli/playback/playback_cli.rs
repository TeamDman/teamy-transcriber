use super::list::PlaybackListArgs;
use super::transcribe::PlaybackTranscribeArgs;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Inspect or transcribe Windows playback audio.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct PlaybackArgs {
    /// The playback subcommand to run.
    #[facet(args::subcommand)]
    pub command: PlaybackCommand,
}

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[repr(u8)]
pub enum PlaybackCommand {
    /// List active Windows playback endpoints.
    List(PlaybackListArgs),
    /// Transcribe playback audio live; Ctrl+C stops capture and drains queued work.
    Transcribe(PlaybackTranscribeArgs),
}

impl PlaybackArgs {
    /// # Errors
    /// Returns playback inventory, capture, model, persistence or output errors.
    pub fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        match self.command {
            PlaybackCommand::List(PlaybackListArgs) => PlaybackListArgs::invoke(),
            PlaybackCommand::Transcribe(args) => args.invoke(app_home, cache_home, cancellation),
        }
    }
}
