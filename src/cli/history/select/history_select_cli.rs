use crate::cli::output::CliOutput;
use crate::daemon::DaemonClient;
use crate::daemon::StudioWindowCommand;
use crate::daemon::StudioWindowReply;
use crate::history::TranscriptFolder;
use crate::paths::AppHome;
use crate::ui_egui::nav::PageKind;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct HistorySelectArgs {
    /// Exact ID reported by history list.
    #[facet(args::positional)]
    pub id: String,
    /// Include the selected local text and event previews in the result.
    #[facet(args::named, default)]
    pub text: bool,
    /// Also navigate an attached Studio window to the selected History tab.
    #[facet(args::named)]
    pub hwnd: Option<isize>,
}

impl HistorySelectArgs {
    pub(crate) async fn invoke(
        self,
        home: &AppHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        let folder = TranscriptFolder::configured(home)?;
        let entry = folder.entry(&self.id)?;
        if let Some(hwnd) = self.hwnd {
            let mut client = DaemonClient::connect_if_running(home)
                .await?
                .ok_or_else(|| eyre::eyre!("No running Studio owner"))?;
            match client
                .transcript_control(
                    Some(hwnd),
                    StudioWindowCommand::SelectHistory {
                        folder: folder.path.clone(),
                        id: self.id,
                    },
                    cancellation,
                )
                .await?
            {
                StudioWindowReply::PageSelected {
                    page: PageKind::History,
                    ..
                } => {}
                StudioWindowReply::Error { message } => return Err(eyre::eyre!("{message}")),
                _ => return Err(eyre::eyre!("Unexpected history selection reply")),
            }
        }
        if self.text {
            Ok(CliOutput::facet(
                crate::history::Preview::load(&folder.path, entry)?,
                None,
            ))
        } else {
            Ok(CliOutput::facet(entry, None))
        }
    }
}
