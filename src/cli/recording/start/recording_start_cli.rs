use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::recording_control;
use crate::recording_control::RecordingControlAction;
use crate::recording_control::RecordingControlStatus;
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

/// Request starting live recording.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "CTMP TypeGraph exports braced empty structs as Thing::Record as required by host invocation"
)]
pub struct RecordingStartArgs {}

cloud_terrastodon_registry::register_thing!(RecordingStartArgs);
cloud_terrastodon_registry::register_operation!(RecordingStartArgs, provider);

impl ProviderOperation for RecordingStartArgs {
    type Service = AppHome;
    type Output = RecordingControlStatus;
    type Error = eyre::Report;
    type Subspace = SingleActionSubspace;

    fn subspace(&self) -> Self::Subspace {
        Self::Subspace::Default
    }

    fn subspace_spec(_: Self::Subspace) -> ActionSubspaceSpec {
        ActionSubspaceSpec::leaf(&[Effect::Write])
    }

    fn invoke<'a>(
        self,
        service: &'a Self::Service,
        scope: &'a CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            recording_control::apply(service, RecordingControlAction::Start)
        })
    }
}

impl RecordingStartArgs {
    /// # Errors
    ///
    /// Returns an error if the recording control state cannot be updated.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self, app_home: &AppHome) -> Result<CliOutput> {
        let status = recording_control::apply(app_home, RecordingControlAction::Start)?;
        Ok(CliOutput::facet(status, Some(Duration::from_secs(1))))
    }
}
