use arbitrary::Arbitrary;
use facet::Facet;

/// Origin of a live microphone session registered with the daemon.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Facet, Arbitrary)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum MicSessionKind {
    Studio,
    CliListen,
    CtmpListen,
}

impl MicSessionKind {
    /// Human-readable label for CLI and Studio UI tables.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Studio => "Studio",
            Self::CliListen => "CLI listen",
            Self::CtmpListen => "CTMP listen",
        }
    }
}
