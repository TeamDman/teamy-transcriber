use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::recording_prune::Library;
use crate::recording_prune::PruneRequest;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Preview or reversibly quarantine short, complete recordings with no transcript or edits.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct RecordingPruneArgs {
    /// Select recordings strictly shorter than this many milliseconds (1–60000).
    #[facet(args::named)]
    pub below_ms: Option<u32>,
    /// Inspect ONLY the private library. Omit to inspect only regular recordings.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub private: bool,
    /// Also include non-silent untranscribed audio. May include short speech!
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub include_untranscribed: bool,
    /// Explicitly require a read-only preview. This is the default.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub dry_run: bool,
    /// Confirm a specific preview ID with unchanged threshold, scope and selection.
    #[facet(args::named)]
    pub quarantine: Option<String>,
    /// Restore a quarantine batch ID in its original library. Never overwrites.
    #[facet(args::named)]
    pub restore: Option<String>,
}

impl RecordingPruneArgs {
    pub(crate) fn run(self, home: &AppHome, cancel: &CancellationScope) -> Result<CliOutput> {
        let scope = if self.private {
            Library::Private
        } else {
            Library::Regular
        };
        let request = PruneRequest::from_options(
            self.below_ms,
            self.include_untranscribed,
            self.dry_run,
            self.quarantine,
            self.restore.as_deref(),
        )?;
        Ok(CliOutput::facet(
            request.run(home, scope, || cancel.is_cancelled(), |_| {})?,
            None,
        ))
    }
}
