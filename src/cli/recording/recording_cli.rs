use crate::cli::output::CliOutput;
use crate::cli::recording::clean::RecordingCleanArgs;
use crate::cli::recording::clip::ClipArgs;
use crate::cli::recording::create::RecordingCreateArgs;
use crate::cli::recording::export::RecordingExportArgs;
use crate::cli::recording::list::RecordingListArgs;
use crate::cli::recording::prepare::RecordingPrepareArgs;
use crate::cli::recording::prune::RecordingPruneArgs;
use crate::cli::recording::recovery::RecordingRecoveryArgs;
use crate::cli::recording::retry::RecordingRetryArgs;
use crate::cli::recording::show::RecordingShowArgs;
use crate::cli::recording::start::RecordingStartArgs;
use crate::cli::recording::stop::RecordingStopArgs;
use crate::cli::recording::toggle::RecordingToggleArgs;
use crate::cli::recording::transcribe::RecordingTranscribeArgs;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Recording and clip commands.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct RecordingArgs {
    /// The recording subcommand to run.
    #[facet(args::subcommand)]
    pub command: RecordingCommand,
}

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[repr(u8)]
pub enum RecordingCommand {
    /// Manage immutable recording clips.
    Clip(ClipArgs),
    /// Remove completed microphone and playback recording intermediates.
    Clean(RecordingCleanArgs),
    /// Create a durable recording manifest for an audio, video, or microphone source.
    Create(RecordingCreateArgs),
    /// Export committed transcript text for a recording.
    Export(RecordingExportArgs),
    /// List saved recordings and their source, status, and clip/transcript counts.
    List(RecordingListArgs),
    /// Normalize a WAV recording into local 16 kHz mono audio.
    Prepare(RecordingPrepareArgs),
    /// Preview, quarantine or restore short unedited recordings.
    Prune(RecordingPruneArgs),
    /// Inspect and flush pending captures, or retry failed recognition.
    Recovery(RecordingRecoveryArgs),
    /// Retry selected recognition streams on a retained live recording.
    Retry(RecordingRetryArgs),
    /// Show a recording manifest or inspect current live recording state.
    Show(RecordingShowArgs),
    /// Request starting live recording.
    Start(RecordingStartArgs),
    /// Request stopping live recording.
    Stop(RecordingStopArgs),
    /// Toggle the desired live recording state.
    Toggle(RecordingToggleArgs),
    /// Transcribe a prepared recording with the selected local word engine.
    Transcribe(RecordingTranscribeArgs),
}

impl RecordingArgs {
    /// # Errors
    ///
    /// This function returns an error if the recording subcommand fails.
    pub async fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        match self.command {
            RecordingCommand::Clip(args) => args.invoke(app_home).await,
            RecordingCommand::Clean(args) => args.invoke(app_home).await,
            RecordingCommand::Create(args) => args.invoke(app_home).await,
            RecordingCommand::Export(args) => args.invoke(app_home).await,
            RecordingCommand::List(args) => args.invoke(app_home).await,
            RecordingCommand::Prepare(args) => args.invoke(app_home).await,
            RecordingCommand::Prune(args) => args.run(app_home, cancellation),
            RecordingCommand::Recovery(args) => args.run(app_home, cache_home, cancellation).await,
            RecordingCommand::Retry(args) => args.run(app_home, cache_home, cancellation).await,
            RecordingCommand::Show(args) => args.invoke(app_home).await,
            RecordingCommand::Start(args) => args.invoke(app_home).await,
            RecordingCommand::Stop(args) => args.invoke(app_home).await,
            RecordingCommand::Toggle(args) => args.invoke(app_home).await,
            RecordingCommand::Transcribe(args) => {
                args.invoke(app_home, cache_home, cancellation).await
            }
        }
    }
}
