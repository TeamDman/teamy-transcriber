use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::speech;
use crate::speech::SpeechEngine;
use arbitrary::Arbitrary;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use figue as args;

/// Inspect local word engines, check a package, or explicitly select it for future jobs.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct ModelSpeechArgs {
    /// Check whisper or tinyasr. Without --save, nothing changes.
    #[facet(args::named)]
    pub engine: Option<SpeechEngine>,
    /// Prepared Whisper package or the directory containing the two pinned `TinyASR` gzip files.
    #[facet(args::named)]
    pub model_dir: Option<String>,
    /// cpu for `TinyASR`, cuda:0 (or another ordinal) or auto for Whisper.
    #[facet(args::named)]
    pub device: Option<String>,
    /// Language code. This integration currently supports English (en).
    #[facet(args::named)]
    pub language: Option<String>,
    /// Require an exact model repository revision before accepting the package.
    #[facet(args::named)]
    pub revision: Option<String>,
    /// Persist the checked selection for new jobs and the next Studio Start.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub save: bool,
}

cloud_terrastodon_registry::register_thing!(ModelSpeechArgs);
cloud_terrastodon_registry::register_operation!(ModelSpeechArgs, provider);

impl cloud_terrastodon_registry::ProviderOperation for ModelSpeechArgs {
    type Service = (AppHome, CacheHome);
    type Output = speech::Inventory;
    type Error = eyre::Report;
    type Subspace = super::SpeechSubspace;
    fn subspace(&self) -> Self::Subspace {
        if self.save {
            Self::Subspace::Select
        } else {
            Self::Subspace::Inspect
        }
    }
    fn subspace_spec(subspace: Self::Subspace) -> cloud_terrastodon_registry::ActionSubspaceSpec {
        use cloud_terrastodon_registry::ActionSubspaceSpec;
        use cloud_terrastodon_registry::Effect;
        match subspace {
            Self::Subspace::Inspect => ActionSubspaceSpec::leaf(&[Effect::Read]),
            Self::Subspace::Select => ActionSubspaceSpec::leaf(&[Effect::Read, Effect::Write]),
        }
    }
    fn invoke<'a>(
        self,
        service: &'a Self::Service,
        scope: &'a teamy_cancellation::CancellationScope,
    ) -> cloud_terrastodon_registry::ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            self.report(&service.0, &service.1)
        })
    }
}

impl ModelSpeechArgs {
    pub(crate) fn run(self, home: &AppHome, cache: &CacheHome) -> Result<CliOutput> {
        Ok(CliOutput::facet(self.report(home, cache)?, None))
    }
    fn report(self, home: &AppHome, cache: &CacheHome) -> Result<speech::Inventory> {
        ensure!(
            self.language.as_deref().is_none_or(|s| s == "en"),
            "only English (en) is currently supported"
        );
        let report = if let Some(engine) = self.engine {
            speech::configure(
                home,
                cache,
                engine,
                self.model_dir.as_deref(),
                self.device.as_deref(),
                self.revision.as_deref(),
                self.save,
            )?
        } else {
            ensure!(
                !self.save
                    && self.model_dir.is_none()
                    && self.revision.is_none()
                    && self.device.is_none()
                    && self.language.is_none(),
                "choose --engine whisper or --engine tinyasr"
            );
            speech::inventory(home, cache)?
        };
        Ok(report)
    }
}
