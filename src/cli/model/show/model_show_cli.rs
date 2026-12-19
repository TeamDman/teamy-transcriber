use crate::cli::output::CliOutput;
use crate::native_whisper::selection::DEFAULT_REPOSITORY;
use crate::native_whisper::selection::DEFAULT_REVISION;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::WhisperModelDir;
use crate::transcription::LocalModelInventory;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use std::time::Duration;

#[derive(Facet, Debug)]
pub struct ModelShowReport {
    path: String,
    exists: bool,
    file_count: usize,
    download_policy: String,
}

/// Show the local model directory without downloading or modifying it.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "CTMP TypeGraph exports braced empty structs as Thing::Record as required by host invocation"
)]
pub struct ModelShowArgs {}

cloud_terrastodon_registry::register_thing!(ModelShowArgs);
cloud_terrastodon_registry::register_operation!(ModelShowArgs, provider);

impl cloud_terrastodon_registry::ProviderOperation for ModelShowArgs {
    type Service = (AppHome, CacheHome);
    type Output = ModelShowReport;
    type Error = eyre::Report;
    type Subspace = cloud_terrastodon_registry::SingleActionSubspace;

    fn subspace(&self) -> Self::Subspace {
        Self::Subspace::Default
    }

    fn subspace_spec(_: Self::Subspace) -> cloud_terrastodon_registry::ActionSubspaceSpec {
        cloud_terrastodon_registry::ActionSubspaceSpec::leaf(&[
            cloud_terrastodon_registry::Effect::Read,
        ])
    }

    fn invoke<'a>(
        self,
        service: &'a Self::Service,
        _scope: &'a teamy_cancellation::CancellationScope,
    ) -> cloud_terrastodon_registry::ExecutionFuture<'a, Self::Output> {
        Box::pin(async move { Self::report(&service.0, &service.1) })
    }
}

impl ModelShowArgs {
    /// # Errors
    ///
    /// This function returns an error when the model directory cannot be inspected.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self, app_home: &AppHome, cache_home: &CacheHome) -> Result<CliOutput> {
        Ok(CliOutput::facet(
            Self::report(app_home, cache_home)?,
            Some(Duration::from_secs(5)),
        ))
    }

    fn report(app_home: &AppHome, cache_home: &CacheHome) -> Result<ModelShowReport> {
        let model_home = WhisperModelDir::resolve(app_home, cache_home)?;
        let inventory = LocalModelInventory::inspect(model_home)?;

        Ok(ModelShowReport {
            path: inventory.root.display().to_string(),
            exists: inventory.exists,
            file_count: inventory.file_count,
            download_policy: format!(
                "download explicitly with hf download {DEFAULT_REPOSITORY} --revision {DEFAULT_REVISION} --quiet; then run teamy-transcriber model prepare"
            ),
        })
    }
}
