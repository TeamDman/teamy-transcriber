pub mod cache;
pub mod cloud_terrastodon;
pub mod composer;
pub(crate) mod cuda_whisper_options;
pub mod daemon;
pub mod decode_token_limit;
pub mod doctor;
pub mod document;
#[cfg(feature = "dot")]
pub mod dot_bridge;
pub mod facet_shape;
pub mod global_args;
pub mod gui;
pub mod history;
pub mod home;
pub mod listen;
pub(crate) mod live_transcribe_args;
pub mod live_transcribe_mode;
pub mod microphone;
pub mod model;
pub mod output;
pub mod output_shape;
pub mod phones;
pub mod playback;
pub mod positive_milliseconds;
pub mod recording;
pub mod recording_chunk_milliseconds;
pub mod status;
pub mod studio_preferences;
pub mod transcribe;
pub mod transcript;
pub mod utterances;
pub mod verify;
pub mod window;
use crate::cli::cache::CacheArgs;
use crate::cli::cloud_terrastodon::CloudTerrastodonArgs;
use crate::cli::cuda_whisper_options::studio_cuda_options;
use crate::cli::daemon::DaemonArgs;
use crate::cli::doctor::DoctorArgs;
use crate::cli::document::DocumentArgs;
use crate::cli::global_args::GlobalArgs;
use crate::cli::gui::GuiArgs;
use crate::cli::home::HomeArgs;
use crate::cli::listen::ListenArgs;
use crate::cli::microphone::MicrophoneArgs;
use crate::cli::model::ModelArgs;
use crate::cli::output::CliOutput;
use crate::cli::playback::PlaybackArgs;
use crate::cli::recording::RecordingArgs;
use crate::cli::status::StatusArgs;
use crate::cli::utterances::UtterancesArgs;
use crate::cli::verify::VerifyArgs;
use crate::cli::window::WindowArgs;
pub use crate::microphone_chunk_milliseconds;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Context;
use facet::Facet;
use figue::FigueBuiltins;
use figue::{self as args};
use std::ffi::OsString;
use teamy_cancellation::CancellationScope;
use tokio::runtime::Builder as RuntimeBuilder;

/// Local-first audio and video transcription utility.
///
/// Environment variables:
/// - `TEAMY_TRANSCRIBER_HOME_DIR` overrides the resolved application home directory.
/// - `TEAMY_TRANSCRIBER_CACHE_DIR` overrides the resolved cache directory.
/// - `RUST_LOG` provides a tracing filter when `--log-filter` is omitted.
#[derive(Facet, Arbitrary, Debug)]
pub struct Cli {
    /// Global arguments (`debug`, `log_filter`, `log_file`).
    #[facet(flatten)]
    pub global_args: GlobalArgs,

    /// Standard CLI options (help, version, completions).
    #[facet(flatten)]
    #[arbitrary(default)]
    pub builtins: FigueBuiltins,

    /// The command to run; omitted opens the studio window.
    #[facet(args::subcommand)]
    pub command: Option<Command>,
}

impl PartialEq for Cli {
    fn eq(&self, other: &Self) -> bool {
        // Ignore builtins in comparison since FigueBuiltins doesn't implement PartialEq
        self.global_args == other.global_args && self.command == other.command
    }
}

impl Cli {
    /// Build the configured [`figue::Config`] for `teamy-transcriber`, including
    /// strict CLI parsing, help metadata, `--shape`, and the top-level `shape`
    /// command.
    ///
    /// # Panics
    ///
    /// Panics if the `Cli` Facet schema is invalid.
    #[must_use]
    pub fn driver_config(args: Vec<OsString>, version: String) -> figue::Config<Self> {
        figue::builder::<Self>()
            .expect("schema should be valid")
            .cli(move |cli| cli.args_os(args).strict())
            .help(move |help| {
                help.version(version)
                    .include_implementation_source_file(true)
                    .include_implementation_github_url(
                        "TeamDman/teamy-transcriber",
                        env!("GIT_REVISION"),
                    )
            })
            .shape(output_shape::configure_shape)
            .build()
    }

    /// # Errors
    ///
    /// This function will return an error if the tokio runtime cannot be built or if the command fails.
    pub fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> eyre::Result<CliOutput> {
        let Some(command) = self.command else {
            return crate::ui_egui::run(
                app_home,
                cache_home,
                studio_cuda_options(app_home)?,
                cancellation,
            )
            .map(|()| CliOutput::none(None));
        };
        let mut builder = if matches!(&command, Command::Gui(gui) if gui.headless) {
            RuntimeBuilder::new_current_thread()
        } else {
            RuntimeBuilder::new_multi_thread()
        };
        let runtime = builder
            .enable_all()
            .build()
            .wrap_err("Failed to build tokio runtime")?;
        runtime.block_on(async move { command.invoke(app_home, cache_home, cancellation).await })
    }
}

/// Top-level teamy-transcriber commands.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum Command {
    /// Cache-related commands.
    Cache(CacheArgs),
    /// Cloud Terrastodon integration commands.
    CloudTerrastodon(CloudTerrastodonArgs),
    /// Manage the resident shared-model daemon, mic leases, and priority backlog.
    Daemon(DaemonArgs),
    /// Report local paths and transcription-runtime readiness.
    Doctor(DoctorArgs),
    /// Inspect or edit the current local appendix in a running Studio.
    Composer(composer::ComposerArgs),
    /// Browse grouped sessions and local messages in the configured transcript folder.
    History(history::HistoryArgs),
    /// Inspect saved transcript documents.
    Document(DocumentArgs),
    #[cfg(feature = "dot")]
    /// Inspect the local opt-in Send to Dot bridge.
    DotBridge(dot_bridge::DotBridgeArgs),
    /// Home-related commands.
    Home(HomeArgs),
    /// Open Studio or run an isolated headless check.
    Gui(GuiArgs),
    /// Stream live microphone utterances until cancelled or `--duration-ms` elapses.
    Listen(ListenArgs),
    /// Local model inspection commands.
    Model(ModelArgs),
    /// Local microphone inventory commands.
    Microphone(MicrophoneArgs),
    /// List playback devices and transcribe Windows computer audio.
    Playback(PlaybackArgs),
    /// Recording and clip commands.
    Recording(RecordingArgs),
    /// Inspect overall daemon, process, open Studio window, and RAM/VRAM status.
    Status(StatusArgs),
    /// Inspect saved Studio preferences or change them while Studio is closed.
    StudioPreferences(studio_preferences::StudioPreferencesArgs),
    /// Transcribe one or more media files, printing text or writing sidecar files.
    Transcribe(transcribe::TranscribeArgs),
    /// Transcribe a call live or merge timestamped transcript files.
    Transcript(transcript::TranscriptArgs),
    /// Query saved transcript utterances with `--after` or `--since` cutoffs.
    Utterances(UtterancesArgs),
    /// Reproducible local speech verification commands.
    Verify(VerifyArgs),
    /// Inspect or control open Studio windows.
    Window(WindowArgs),
    /// Recognize IPA phones directly from a media file.
    Phones(phones::PhonesArgs),
}

impl Command {
    /// # Errors
    /// Returns an error if Facet cannot reflect the active command variant.
    pub fn name(&self) -> eyre::Result<&'static str> {
        let command = facet::Peek::new(self)
            .into_enum()
            .map_err(|error| eyre::eyre!("Could not reflect command enum: {error}"))?;
        let variant = command
            .active_variant()
            .map_err(|error| eyre::eyre!("Could not reflect active command variant: {error}"))?;
        Ok(variant.effective_name())
    }

    /// # Errors
    ///
    /// This function will return an error if the subcommand fails.
    pub async fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> eyre::Result<CliOutput> {
        cancellation.bail_if_cancelled()?;
        match self {
            Command::Cache(args) => args.invoke(cache_home).await,
            Command::CloudTerrastodon(args) => args.invoke().await,
            Command::Daemon(args) => args.invoke(app_home, cache_home, cancellation).await,
            Command::Doctor(args) => args.invoke(app_home, cache_home).await,
            Command::Composer(args) => args.invoke(app_home, cancellation).await,
            Command::History(args) => args.invoke(app_home, cancellation).await,
            Command::Document(args) => args.invoke(app_home).await,
            #[cfg(feature = "dot")]
            Command::DotBridge(args) => args.invoke(app_home, cancellation).await,
            Command::Home(args) => args.invoke(app_home).await,
            Command::Gui(args) => args.invoke(app_home, cache_home, cancellation).await,
            Command::Listen(args) => args.invoke(app_home, cache_home, cancellation),
            Command::Model(args) => args.invoke(app_home, cache_home, cancellation).await,
            Command::Microphone(args) => args.invoke(app_home, cache_home, cancellation).await,
            Command::Playback(args) => args.invoke(app_home, cache_home, cancellation),
            Command::Recording(args) => args.invoke(app_home, cache_home, cancellation).await,
            Command::Status(args) => args.invoke(app_home, cancellation).await,
            Command::StudioPreferences(args) => args.invoke(app_home),
            Command::Transcribe(args) => args.invoke(app_home, cache_home, cancellation),
            Command::Transcript(args) => args.invoke(app_home, cache_home, cancellation),
            Command::Utterances(args) => args.invoke(app_home).await,
            Command::Verify(args) => args.invoke(app_home, cache_home).await,
            Command::Window(args) => args.invoke(app_home, cancellation).await,
            Command::Phones(args) => args.invoke(app_home, cancellation),
        }
    }
}
