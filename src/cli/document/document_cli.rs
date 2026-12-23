use crate::cli::document::list::DocumentListArgs;
use crate::cli::document::show::DocumentShowArgs;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::ui_egui::studio_settings::StudioSettings;
use crate::ui_egui::transcript_directory::TranscriptDirectory;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use std::path::PathBuf;

/// Saved transcript document inspection commands.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct DocumentArgs {
    /// The document subcommand to run.
    #[facet(args::subcommand)]
    pub command: DocumentCommand,
}

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[repr(u8)]
pub enum DocumentCommand {
    /// List saved transcript documents in the configured transcript directory.
    List(DocumentListArgs),
    /// Show the contents of a saved transcript document.
    Show(DocumentShowArgs),
}

impl DocumentArgs {
    /// # Errors
    ///
    /// Returns an error if the document subcommand fails.
    pub async fn invoke(self, app_home: &AppHome) -> Result<CliOutput> {
        match self.command {
            DocumentCommand::List(args) => args.invoke(app_home).await,
            DocumentCommand::Show(args) => args.invoke(app_home).await,
        }
    }
}

pub(crate) fn resolve_transcript_directory(
    app_home: &AppHome,
    override_dir: Option<&str>,
) -> Result<PathBuf> {
    if let Some(dir) = override_dir {
        let trimmed = dir.trim();
        eyre::ensure!(!trimmed.is_empty(), "--dir cannot be empty");
        return Ok(PathBuf::from(trimmed));
    }
    let settings = StudioSettings::load(app_home)?;
    match settings.transcript_directory {
        TranscriptDirectory::Default => Ok(app_home.file_path("transcripts")),
        TranscriptDirectory::Custom(path) => Ok(path),
    }
}
