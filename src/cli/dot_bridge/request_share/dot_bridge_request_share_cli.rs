use crate::dot_share_request;
use crate::dot_share_request::ShareRequest;
use crate::paths::AppHome;
use arbitrary::Arbitrary;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use cloud_terrastodon_registry::SingleActionSubspace;
use facet::Facet;
use teamy_cancellation::CancellationScope;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "CTMP TypeGraph exports braced empty structs as Thing::Record as required by host invocation"
)]
pub struct DotBridgeRequestShareArgs {}

cloud_terrastodon_registry::register_thing!(DotBridgeRequestShareArgs);
cloud_terrastodon_registry::register_operation!(DotBridgeRequestShareArgs, provider);

impl ProviderOperation for DotBridgeRequestShareArgs {
    type Service = AppHome;
    type Output = ShareRequest;
    type Error = eyre::Report;
    type Subspace = SingleActionSubspace;

    fn subspace(&self) -> Self::Subspace {
        SingleActionSubspace::Default
    }

    fn subspace_spec(_: Self::Subspace) -> ActionSubspaceSpec {
        ActionSubspaceSpec::leaf(&[Effect::Write])
    }

    fn invoke<'a>(
        self,
        service: &'a AppHome,
        scope: &'a CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            dot_share_request::queue(service)
        })
    }
}
