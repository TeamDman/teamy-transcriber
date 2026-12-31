use crate::cli::output::CliOutput;
use crate::daemon::DaemonClient;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::speech;
use crate::speech::Profile;
use crate::speech::SpeechEngine;
use crate::speech::tiny::TinyModel;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use std::path::Path;
use std::time::Instant;
use teamy_cancellation::CancellationScope;

/// Compare a `TinyASR` streaming session with the unmodified file pass. No sidecars or capture.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct ModelCompareArgs {
    /// Existing 16 kHz mono WAV (up to 90 seconds).
    #[facet(args::named)]
    pub audio: String,
    /// Folder with the pinned `TinyASR` package. Defaults to the saved `TinyASR` path.
    #[facet(args::named)]
    pub model_dir: Option<String>,
    /// Optional comma-separated synthetic test phrases for full-context streaming re-decodes only.
    #[facet(args::named)]
    pub glossary: Option<String>,
}

cloud_terrastodon_registry::register_thing!(ModelCompareArgs);
cloud_terrastodon_registry::register_operation!(ModelCompareArgs, provider);

impl cloud_terrastodon_registry::ProviderOperation for ModelCompareArgs {
    type Service = (AppHome, CacheHome);
    type Output = speech::Comparison;
    type Error = eyre::Report;
    type Subspace = cloud_terrastodon_registry::SingleActionSubspace;
    fn subspace(&self) -> Self::Subspace {
        Self::Subspace::Default
    }
    fn subspace_spec(_: Self::Subspace) -> cloud_terrastodon_registry::ActionSubspaceSpec {
        use cloud_terrastodon_registry::ActionSubspaceSpec;
        use cloud_terrastodon_registry::Effect;
        ActionSubspaceSpec::leaf(&[Effect::Read])
    }
    fn invoke<'a>(
        self,
        service: &'a Self::Service,
        scope: &'a teamy_cancellation::CancellationScope,
    ) -> cloud_terrastodon_registry::ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            self.report(&service.0, &service.1, scope).await
        })
    }
}

impl ModelCompareArgs {
    pub(crate) async fn run(
        self,
        home: &AppHome,
        cache: &CacheHome,
        cancel: &CancellationScope,
    ) -> Result<CliOutput> {
        Ok(CliOutput::facet(
            self.report(home, cache, cancel).await?,
            None,
        ))
    }
    async fn report(
        self,
        home: &AppHome,
        cache: &CacheHome,
        cancel: &CancellationScope,
    ) -> Result<speech::Comparison> {
        cancel.bail_if_cancelled()?;
        let profile = Profile::resolve(
            home,
            cache,
            Some(SpeechEngine::Tinyasr),
            self.model_dir.as_deref(),
        )?;
        profile.validate()?;
        let model_dir = profile.dir.canonicalize()?;
        let audio = Path::new(&self.audio).canonicalize()?;
        speech::validate_comparison(&audio, self.glossary.as_deref())?;
        let report =
            if let Some(mut client) = DaemonClient::connect_for_workload(home, cache).await? {
                client
                    .compare_speech(model_dir, audio, self.glossary, cancel)
                    .await?
            } else {
                let mut slot = speech::WordSlot::for_home(home);
                slot.retain()?;
                let start = Instant::now();
                let model = TinyModel::load(&model_dir)?;
                speech::compare(
                    &model,
                    u64::try_from(start.elapsed().as_millis())?,
                    &audio,
                    self.glossary.as_deref(),
                    cancel,
                )?
            };
        Ok(report)
    }
}
