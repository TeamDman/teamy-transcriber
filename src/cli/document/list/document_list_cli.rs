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
use facet::Facet;
use figue as args;
use std::fs;
use std::path::Path;
use std::time::Duration;

/// Summary metadata for one saved transcript document.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct DocumentSummary {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub modified_rfc3339: Option<String>,
}

/// List saved transcript documents without mutating storage.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct DocumentListArgs {
    /// Override the directory scanned for transcript documents.
    #[facet(args::named)]
    pub dir: Option<String>,
}

cloud_terrastodon_registry::register_thing!(DocumentListArgs);
cloud_terrastodon_registry::register_operation!(DocumentListArgs, provider);

impl ProviderOperation for DocumentListArgs {
    type Service = AppHome;
    type Output = Vec<DocumentSummary>;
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
            list_documents(service, self.dir.as_deref())
        })
    }
}

impl DocumentListArgs {
    /// # Errors
    ///
    /// Returns an error if the transcript directory cannot be read.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self, app_home: &AppHome) -> Result<CliOutput> {
        let documents = list_documents(app_home, self.dir.as_deref())?;
        Ok(CliOutput::facet(documents, Some(Duration::from_secs(5))))
    }
}

pub(crate) fn is_transcript_document(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("txt")
                || ext.eq_ignore_ascii_case("md")
                || ext.eq_ignore_ascii_case("ndjson")
        })
}

pub(crate) fn list_documents(
    app_home: &AppHome,
    override_dir: Option<&str>,
) -> Result<Vec<DocumentSummary>> {
    let dir = resolve_transcript_directory(app_home, override_dir)?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir)
        .wrap_err_with(|| format!("reading transcript directory {}", dir.display()))?
    {
        let entry = entry.wrap_err("reading transcript directory entry")?;
        let path = entry.path();
        if !entry.file_type()?.is_file() || !is_transcript_document(&path) {
            continue;
        }
        let metadata = entry.metadata()?;
        let modified_rfc3339 = metadata
            .modified()
            .ok()
            .map(|time| DateTime::<Utc>::from(time).to_rfc3339_opts(SecondsFormat::Millis, true));
        entries.push(DocumentSummary {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: path.display().to_string(),
            size_bytes: metadata.len(),
            modified_rfc3339,
        });
    }
    entries.sort_by(|left, right| {
        right
            .modified_rfc3339
            .cmp(&left.modified_rfc3339)
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use uuid::Uuid;

    #[test]
    fn list_documents_includes_ndjson_plain_txt_and_markdown_files() -> Result<()> {
        let dir = env::temp_dir().join(format!("transcriber-doc-list-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir)?;
        for name in [
            "20261223T071000Z.plain.txt",
            "20261223T071000Z.detailed.ndjson",
            "notes.md",
            "ignore.wav",
        ] {
            fs::write(dir.join(name), "sample\n")?;
        }
        let home = AppHome(dir.clone());
        let listed = list_documents(&home, Some(&dir.display().to_string()))?;
        let mut names: Vec<_> = listed.into_iter().map(|doc| doc.name).collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "20261223T071000Z.detailed.ndjson",
                "20261223T071000Z.plain.txt",
                "notes.md",
            ]
        );
        let _cleanup = fs::remove_dir_all(&dir);
        Ok(())
    }
}
