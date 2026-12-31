use crate::cli::output::CliOutput;
use crate::native_whisper::selection::DEFAULT_REPOSITORY;
use crate::native_whisper::selection::DEFAULT_REVISION;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::speech::SpeechEngine;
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
    speech: crate::speech::Inventory,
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
        let speech = crate::speech::inventory(app_home, cache_home)?;
        let package = speech
            .packages
            .iter()
            .find(|p| p.engine == speech.selected)
            .ok_or_else(|| eyre::eyre!("missing selected speech profile"))?;
        let inventory = package.files()?;
        let download_policy=match speech.selected{
            SpeechEngine::Tinyasr=>"Select the pinned TinyASR and Silero files with model speech --engine tinyasr --model-dir <folder> --save. No automatic download.".to_string(),
            SpeechEngine::Whisper=>format!("Use hf download {DEFAULT_REPOSITORY} --revision {DEFAULT_REVISION} --quiet then teamy-transcriber model prepare for the default Whisper package.")
        };
        Ok(ModelShowReport {
            speech,
            path: inventory.root.display().to_string(),
            exists: inventory.exists,
            file_count: inventory.file_count,
            download_policy,
        })
    }
}
