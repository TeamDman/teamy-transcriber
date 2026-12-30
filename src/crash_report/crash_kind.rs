//! Classification of unhandled crash sources captured in crash reports.

/// Whether a crash originated from a Rust panic or a fatal error returned from `main`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CrashKind {
    /// An unhandled Rust panic captured by the global panic hook.
    Panic {
        location: Option<String>,
        message: String,
    },
    /// A fatal `eyre::Report` that propagated out of `main`.
    FatalError {
        summary: String,
        debug_chain: String,
    },
}

impl CrashKind {
    /// Human-readable crash classification for the report header.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Panic { .. } => "Unhandled panic",
            Self::FatalError { .. } => "Fatal error returned from main",
        }
    }

    /// Concise single-paragraph crash summary for dialogs and report headers.
    #[must_use]
    pub fn headline(&self) -> &str {
        match self {
            Self::Panic { message, .. } => message.as_str(),
            Self::FatalError { summary, .. } => summary.as_str(),
        }
    }
}
