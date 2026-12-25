use super::attune::DaemonAttuneArgs;
use super::backlog::DaemonBacklogArgs;
use super::start::DaemonStartArgs;
use super::status::DaemonStatusArgs;
use super::stop::DaemonStopArgs;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Manage the resident shared-model daemon, microphone leases, and priority backlog.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct DaemonArgs {
    /// Daemon subcommand to execute.
    #[facet(args::subcommand)]
    pub command: DaemonCommand,
}

/// Subcommands for managing and inspecting the resident daemon.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum DaemonCommand {
    /// Run the resident shared-model daemon in the current process until stopped or idle timeout elapses.
    Start(DaemonStartArgs),
    /// Request a graceful shutdown of the running resident daemon.
    Stop(DaemonStopArgs),
    /// Report resident daemon status, loaded models, active mic leases, and active sessions.
    Status(DaemonStatusArgs),
    /// Inspect the live priority transcription backlog.
    Backlog(DaemonBacklogArgs),
    /// Attach a read-only live view to an active daemon microphone session's event stream.
    Attune(DaemonAttuneArgs),
}

impl DaemonArgs {
    /// # Errors
    ///
    /// Returns an error if the selected daemon subcommand fails.
    pub async fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        match self.command {
            DaemonCommand::Start(args) => args.invoke(app_home, cache_home, cancellation).await,
            DaemonCommand::Stop(args) => args.invoke(app_home).await,
            DaemonCommand::Status(args) => args.invoke(app_home).await,
            DaemonCommand::Backlog(args) => args.invoke(app_home).await,
            DaemonCommand::Attune(args) => args.invoke(app_home, cancellation).await,
        }
    }
}
