use crate::cli::cloud_terrastodon::install::CloudTerrastodonInstallArgs;
use crate::cli::output::CliOutput;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;

/// Cloud Terrastodon integration commands.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct CloudTerrastodonArgs {
    /// The Cloud Terrastodon subcommand to run.
    #[facet(args::subcommand)]
    pub command: CloudTerrastodonCommand,
}

/// Cloud Terrastodon subcommands.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[repr(u8)]
pub enum CloudTerrastodonCommand {
    /// Register this executable as a Cloud Terrastodon module.
    Install(CloudTerrastodonInstallArgs),
}

impl CloudTerrastodonArgs {
    /// # Errors
    ///
    /// This function will return an error if the subcommand fails.
    pub async fn invoke(self) -> Result<CliOutput> {
        match self.command {
            CloudTerrastodonCommand::Install(args) => args.invoke().await,
        }
    }
}
