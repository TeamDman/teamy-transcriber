use crate::cli::output::CliOutput;
use crate::domain::RecordingId;
use crate::live_microphone::recovery::RecoveryAction;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Recognize a finalized retained live window. Writes separate recovery files, never sends.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent CLI flags for streams, storage scope and owner"
)]
pub struct RecordingRetryArgs {
    /// Recording UUID from the selected library.
    #[facet(args::positional)]
    pub recording_id: RecordingId,
    /// Run the currently selected word model.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub words: bool,
    /// Run the selected IPA model.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub phonemes: bool,
    /// Read only the private library.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub private: bool,
    /// Use the regular daemon directly instead of a connected Studio.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub daemon: bool,
    /// Target a particular Studio window.
    #[facet(args::named)]
    pub hwnd: Option<isize>,
}

impl RecordingRetryArgs {
    pub(crate) async fn run(
        self,
        home: &AppHome,
        cache: &CacheHome,
        cancel: &CancellationScope,
    ) -> Result<CliOutput> {
        eyre::ensure!(
            self.words || self.phonemes,
            "choose --words, --phonemes, or both"
        );
        let action = RecoveryAction::RetryRecording {
            recording_id: self.recording_id,
            words: self.words,
            phonemes: self.phonemes,
        };
        super::super::recovery::execute(
            home,
            cache,
            cancel,
            action,
            self.private,
            self.daemon,
            self.hwnd,
        )
        .await
    }
}
