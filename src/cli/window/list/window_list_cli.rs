use crate::cli::output::CliOutput;
use crate::cli::window::WindowSummary;
use crate::cli::window::list_studio_windows;
use arbitrary::Arbitrary;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use cloud_terrastodon_registry::SingleActionSubspace;
use eyre::Result;
use facet::Facet;
use std::time::Duration;

/// List open Teamy Transcriber Studio windows.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "CTMP TypeGraph exports braced empty structs as Thing::Record as required by host invocation"
)]
pub struct WindowListArgs {}

cloud_terrastodon_registry::register_thing!(WindowListArgs);
cloud_terrastodon_registry::register_operation!(WindowListArgs, provider);

impl ProviderOperation for WindowListArgs {
    type Service = ();
    type Output = Vec<WindowSummary>;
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
        (): &'a Self::Service,
        scope: &'a teamy_cancellation::CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            Ok(list_studio_windows())
        })
    }
}

impl WindowListArgs {
    /// # Errors
    ///
    /// Returns an error if output rendering fails.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self) -> Result<CliOutput> {
        Ok(CliOutput::facet(
            list_studio_windows(),
            Some(Duration::from_secs(1)),
        ))
    }
}
