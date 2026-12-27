use super::status_report::StatusReport;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use arbitrary::Arbitrary;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use cloud_terrastodon_registry::SingleActionSubspace;
use eyre::Result;
use facet::Facet;
use std::time::Duration;
use teamy_cancellation::CancellationScope;

/// Inspect overall Teamy Transcriber status: resident daemon, live processes, open Studio windows,
/// and OS-reported RAM/VRAM usage.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "CTMP TypeGraph exports braced empty structs as Thing::Record as required by host invocation"
)]
pub struct StatusArgs {}

cloud_terrastodon_registry::register_thing!(StatusArgs);
cloud_terrastodon_registry::register_operation!(StatusArgs, provider);

impl ProviderOperation for StatusArgs {
    type Service = AppHome;
    type Output = StatusReport;
    type Error = eyre::Report;
    type Subspace = SingleActionSubspace;

    fn subspace(&self) -> Self::Subspace {
        Self::Subspace::Default
    }

    fn subspace_spec(_: Self::Subspace) -> ActionSubspaceSpec {
        ActionSubspaceSpec::leaf(&[Effect::Read])
    }

    fn invoke<'a>(
        self,
        service: &'a Self::Service,
        scope: &'a CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            StatusReport::collect(service, scope).await
        })
    }
}

impl StatusArgs {
    /// # Errors
    ///
    /// Returns an error if IPC communication with a running daemon fails or the command is cancelled.
    pub async fn invoke(
        self,
        app_home: &AppHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        let report = StatusReport::collect(app_home, cancellation).await?;
        Ok(CliOutput::facet(report, Some(Duration::from_secs(5))))
    }
}

#[cfg(test)]
mod tests {
    use super::StatusArgs;
    use crate::cli::Cli;
    use crate::cli::Command;
    use crate::cli::output::OutputFormat;

    #[test]
    fn parses_top_level_status_command() {
        let cli: Cli = figue::from_slice(&["status"]).into_result().unwrap().value;
        assert_eq!(cli.command, Some(Command::Status(StatusArgs {})));
        assert_eq!(cli.global_args.output_format, None);
    }

    #[test]
    fn parses_top_level_status_with_json_output_format() {
        let cli: Cli = figue::from_slice(&["--output-format", "json", "status"])
            .into_result()
            .unwrap()
            .value;
        assert_eq!(cli.command, Some(Command::Status(StatusArgs {})));
        assert_eq!(cli.global_args.output_format, Some(OutputFormat::Json));
    }

    #[test]
    fn parses_top_level_status_with_trailing_json_output_format() {
        let cli: Cli = figue::from_slice(&["status", "--output-format", "json"])
            .into_result()
            .unwrap()
            .value;
        assert_eq!(cli.command, Some(Command::Status(StatusArgs {})));
        assert_eq!(cli.global_args.output_format, Some(OutputFormat::Json));
    }
}
