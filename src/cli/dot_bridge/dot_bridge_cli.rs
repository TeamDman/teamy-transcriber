use super::connect::DotBridgeConnectArgs;
use super::request_share::DotBridgeRequestShareArgs;
use super::send::DotBridgeSendArgs;
use super::status::DotBridgeStatusArgs;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use arbitrary::Arbitrary;
use cloud_terrastodon_registry::ProviderOperation;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct DotBridgeArgs {
    #[facet(args::subcommand)]
    pub command: DotBridgeCommand,
}

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[repr(u8)]
pub enum DotBridgeCommand {
    /// Start or reuse Teamy Codex and check local pairing. Never arms sharing.
    Connect(DotBridgeConnectArgs),
    /// Check local Dot pairing, without starting capture or sending a transcript.
    Status(DotBridgeStatusArgs),
    /// Ask Studio to show the consent control. Does not arm sharing or send any text.
    RequestShare(DotBridgeRequestShareArgs),
    /// Send one explicitly approved UTF-8 message from stdin. Never arms capture.
    Send(DotBridgeSendArgs),
}

impl DotBridgeArgs {
    /// Execute the selected `dot-bridge` subcommand.
    ///
    /// # Errors
    /// Returns an error if the local relay cannot be reached, verified, or signaled.
    pub async fn invoke(
        self,
        home: &AppHome,
        scope: &CancellationScope,
    ) -> eyre::Result<CliOutput> {
        match self.command {
            DotBridgeCommand::Connect(args) => args.invoke(scope).await,
            DotBridgeCommand::Send(args) => args.invoke(home, scope).await,
            DotBridgeCommand::RequestShare(request) => {
                Ok(CliOutput::facet(request.invoke(home, scope).await?, None))
            }
            DotBridgeCommand::Status(status) => {
                Ok(CliOutput::facet(status.invoke(&(), scope).await?, None))
            }
        }
    }
}
