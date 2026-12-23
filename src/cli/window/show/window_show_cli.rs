use crate::cli::output::CliOutput;
use crate::cli::window::WindowActionReport;
use crate::cli::window::control_studio_window;
use arbitrary::Arbitrary;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use cloud_terrastodon_registry::SingleActionSubspace;
use eyre::Result;
use facet::Facet;
use figue as args;
use std::time::Duration;

/// Show or restore an open Teamy Transcriber Studio window.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct WindowShowArgs {
    /// Optional Win32 window handle from `window list`.
    #[facet(args::named)]
    pub hwnd: Option<isize>,
}

cloud_terrastodon_registry::register_thing!(WindowShowArgs);
cloud_terrastodon_registry::register_operation!(WindowShowArgs, provider);

impl ProviderOperation for WindowShowArgs {
    type Service = ();
    type Output = WindowActionReport;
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
        (): &'a Self::Service,
        scope: &'a teamy_cancellation::CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            Ok(control_studio_window("show", self.hwnd))
        })
    }
}

impl WindowShowArgs {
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
            control_studio_window("show", self.hwnd),
            Some(Duration::from_secs(1)),
        ))
    }
}
