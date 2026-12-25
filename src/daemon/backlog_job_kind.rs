use arbitrary::Arbitrary;
use facet::Facet;

/// Category of transcription job tracked in the daemon backlog.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Facet, Arbitrary)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum BacklogJobKind {
    LiveUtterance,
    FileTranscription,
}

impl BacklogJobKind {
    /// Human-readable label for tables and CLI output.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::LiveUtterance => "Live utterance",
            Self::FileTranscription => "File transcribe",
        }
    }
}
