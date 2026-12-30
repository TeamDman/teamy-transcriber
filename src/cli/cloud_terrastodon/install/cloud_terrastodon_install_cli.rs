use crate::cli::output::CliOutput;
use arbitrary::Arbitrary;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use figue as args;
use std::process::Command;
use std::time::Duration;

/// Register this executable as a Cloud Terrastodon module.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct CloudTerrastodonInstallArgs {
    /// Register the executable in place instead of copying it into the module directory.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub in_place: bool,
}

/// Registration result returned by `cloud-terrastodon install`.
#[derive(Facet, Debug)]
pub struct CloudTerrastodonInstallReport {
    pub executable: String,
    pub in_place: bool,
}

impl CloudTerrastodonInstallArgs {
    /// # Errors
    ///
    /// This function will return an error if the running executable cannot be resolved,
    /// if `cloud_terrastodon` cannot be launched, or if it exits unsuccessfully.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self) -> Result<CliOutput> {
        let executable = std::env::current_exe()
            .wrap_err("failed to resolve the running teamy-transcriber executable")?;
        let mut command = Command::new("cloud_terrastodon");
        command.args(["mod", "add"]).arg(&executable);
        if self.in_place {
            command.arg("--in-place");
        }
        let status = command
            .status()
            .wrap_err("failed to run `cloud_terrastodon mod add`")?;
        ensure!(
            status.success(),
            "`cloud_terrastodon mod add` failed with {status}"
        );
        Ok(CliOutput::facet(
            CloudTerrastodonInstallReport {
                executable: executable.display().to_string(),
                in_place: self.in_place,
            },
            Some(Duration::from_secs(10)),
        ))
    }
}
