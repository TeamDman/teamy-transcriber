use crate::cli::document::list::list_documents;
use crate::cli::document::resolve_transcript_directory;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use arbitrary::Arbitrary;
use chrono::DateTime;
use chrono::SecondsFormat;
use chrono::Utc;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use cloud_terrastodon_registry::SingleActionSubspace;
use eyre::Context;
use eyre::Result;
use eyre::eyre;
use facet::Facet;
use figue as args;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

/// Contents and metadata for one saved transcript document.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct DocumentShowReport {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub modified_rfc3339: Option<String>,
    pub content: String,
}

/// Show a saved transcript document (or the most recently modified document when omitted).
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct DocumentShowArgs {
    /// Transcript filename or path; omitted selects the latest saved document.
    #[facet(args::positional)]
    pub document: Option<String>,
    /// Override the directory searched for transcript documents.
    #[facet(args::named)]
    pub dir: Option<String>,
}

cloud_terrastodon_registry::register_thing!(DocumentShowArgs);
cloud_terrastodon_registry::register_operation!(DocumentShowArgs, provider);

impl ProviderOperation for DocumentShowArgs {
    type Service = AppHome;
    type Output = DocumentShowReport;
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
        scope: &'a teamy_cancellation::CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            show_document(service, self.document.as_deref(), self.dir.as_deref())
        })
    }
}

impl DocumentShowArgs {
    /// # Errors
    ///
    /// Returns an error if the document does not exist or cannot be read.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self, app_home: &AppHome) -> Result<CliOutput> {
        let report = show_document(app_home, self.document.as_deref(), self.dir.as_deref())?;
        Ok(CliOutput::facet(report, Some(Duration::from_secs(5))))
    }
}

fn show_document(
    app_home: &AppHome,
    document: Option<&str>,
    override_dir: Option<&str>,
) -> Result<DocumentShowReport> {
    let path = if let Some(selector) = document {
        let trimmed = selector.trim();
        eyre::ensure!(!trimmed.is_empty(), "document selector cannot be empty");
        let candidate = PathBuf::from(trimmed);
        if candidate.is_absolute() || candidate.exists() {
            candidate
        } else {
            resolve_transcript_directory(app_home, override_dir)?.join(trimmed)
        }
    } else {
        let documents = list_documents(app_home, override_dir)?;
        let latest = documents
            .into_iter()
            .next()
            .ok_or_else(|| eyre!("no saved transcript documents found"))?;
        PathBuf::from(latest.path)
    };
    let metadata = fs::metadata(&path)
        .wrap_err_with(|| format!("reading transcript metadata {}", path.display()))?;
    let content = fs::read_to_string(&path)
        .wrap_err_with(|| format!("reading transcript document {}", path.display()))?;
    let modified_rfc3339 = metadata
        .modified()
        .ok()
        .map(|time| DateTime::<Utc>::from(time).to_rfc3339_opts(SecondsFormat::Millis, true));
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    Ok(DocumentShowReport {
        name,
        path: path.display().to_string(),
        size_bytes: metadata.len(),
        modified_rfc3339,
        content,
    })
}
