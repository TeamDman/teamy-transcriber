use crate::cli::output::CliOutput;
use crate::daemon::DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES;
use crate::daemon::DaemonClient;
use crate::daemon::DaemonStatusReport;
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

/// Inspect the resident daemon's status, shared models, active mic leases, and sessions.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "CTMP TypeGraph exports braced empty structs as Thing::Record as required by host invocation"
)]
pub struct DaemonStatusArgs {}

cloud_terrastodon_registry::register_thing!(DaemonStatusArgs);
cloud_terrastodon_registry::register_operation!(DaemonStatusArgs, provider);

impl ProviderOperation for DaemonStatusArgs {
    type Service = AppHome;
    type Output = DaemonStatusReport;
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
            query_daemon_status(service).await
        })
    }
}

impl DaemonStatusArgs {
    /// # Errors
    ///
    /// Returns an error if IPC communication with a running daemon fails.
    pub async fn invoke(self, app_home: &AppHome) -> Result<CliOutput> {
        let report = query_daemon_status(app_home).await?;
        Ok(CliOutput::facet(report, Some(Duration::from_secs(5))))
    }
}

pub(crate) async fn query_daemon_status(app_home: &AppHome) -> Result<DaemonStatusReport> {
    let Some(mut client) = DaemonClient::connect_if_running(app_home).await? else {
        return Ok(DaemonStatusReport::not_running(
            DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES,
        ));
    };
    client.status().await
}
