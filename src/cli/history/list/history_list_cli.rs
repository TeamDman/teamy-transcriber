use crate::cli::output::CliOutput;
use crate::history::TranscriptFolder;
use crate::paths::AppHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct HistoryListArgs;

impl HistoryListArgs {
    pub(crate) fn invoke(home: &AppHome) -> Result<CliOutput> {
        Ok(CliOutput::facet(
            TranscriptFolder::configured(home)?.list()?,
            None,
        ))
    }
}
