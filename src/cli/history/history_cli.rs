use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Browse saved sessions and local typed additions in the configured folder.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct HistoryArgs {
    #[facet(args::subcommand)]
    pub command: HistoryCommand,
}

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[repr(u8)]
pub enum HistoryCommand {
    /// List grouped transcript pairs, local messages and recoverable sessions.
    List(super::list::HistoryListArgs),
    /// Inspect one ID from history list. Use --text to explicitly include contents.
    Select(super::select::HistorySelectArgs),
    /// Locate a saved file in the file manager or return only its path.
    Reveal(super::reveal::HistoryRevealArgs),
}

impl HistoryArgs {
    pub(crate) async fn invoke(
        self,
        home: &AppHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        match self.command {
            HistoryCommand::List(_) => super::list::HistoryListArgs::invoke(home),
            HistoryCommand::Select(a) => a.invoke(home, cancellation).await,
            HistoryCommand::Reveal(a) => a.invoke(home),
        }
    }
}
