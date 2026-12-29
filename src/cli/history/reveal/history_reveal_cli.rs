use crate::cli::output::CliOutput;
use crate::history::TranscriptFolder;
use crate::history::checked;
use crate::paths::AppHome;
use crate::ui_egui::control_bar_state::launch_in_explorer;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[facet(rename_all = "kebab-case")]
pub struct HistoryRevealArgs {
    /// Exact ID reported by history list.
    #[facet(args::positional)]
    pub id: String,
    /// Select the detailed journal instead of the default readable file.
    #[facet(args::named, default)]
    pub detailed: bool,
    /// Return only the resolved path. Do not launch a file manager.
    #[facet(args::named, default)]
    pub path_only: bool,
}

impl HistoryRevealArgs {
    pub(crate) fn invoke(self, home: &AppHome) -> Result<CliOutput> {
        let folder = TranscriptFolder::configured(home)?;
        let entry = folder.entry(&self.id)?;
        let path = if self.detailed {
            entry.detailed.as_deref()
        } else {
            entry.primary()
        }
        .ok_or_else(|| eyre::eyre!("This file is missing from the session"))?;
        checked(&folder.path, path)?;
        if !self.path_only {
            launch_in_explorer(path).map_err(|e| eyre::eyre!("{e}"))?;
        }
        Ok(CliOutput::facet(path.to_path_buf(), None))
    }
}
