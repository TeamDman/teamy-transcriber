use crate::dot_bridge;
use arbitrary::Arbitrary;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use cloud_terrastodon_registry::SingleActionSubspace;
use facet::Facet;
use std::time::Duration;
use teamy_cancellation::CancellationScope;
pub use teamy_dot_bridge_protocol::RelayState as DotBridgeStatus;
use tokio::time::timeout;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "CTMP TypeGraph exports braced empty structs as Thing::Record as required by host invocation"
)]
pub struct DotBridgeStatusArgs {}

cloud_terrastodon_registry::register_thing!(DotBridgeStatusArgs);
cloud_terrastodon_registry::register_operation!(DotBridgeStatusArgs, provider);

impl ProviderOperation for DotBridgeStatusArgs {
    type Service = ();
    type Output = DotBridgeStatus;
    type Error = eyre::Report;
    type Subspace = SingleActionSubspace;

    fn subspace(&self) -> Self::Subspace {
        SingleActionSubspace::Default
    }

    fn subspace_spec(_: Self::Subspace) -> ActionSubspaceSpec {
        ActionSubspaceSpec::leaf(&[Effect::Read])
    }

    fn invoke<'a>(
        self,
        (): &'a (),
        scope: &'a CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            let result = tokio::select! {
                () = scope.cancelled() => {
                    scope.bail_if_cancelled()?;
                    return Ok(DotBridgeStatus::Unreachable);
                },
                val = timeout(Duration::from_secs(3), dot_bridge::inspect()) => val,
            };
            Ok(match result {
                Ok(Ok(paired)) => paired.status.state,
                Ok(Err(state)) => state,
                Err(elapsed) => {
                    tracing::warn!(%elapsed, "timed out inspecting Dot bridge status");
                    DotBridgeStatus::Unreachable
                }
            })
        })
    }
}
