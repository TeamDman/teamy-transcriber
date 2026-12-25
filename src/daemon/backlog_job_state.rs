use arbitrary::Arbitrary;
use facet::Facet;

/// Lifecycle state of one job in the priority inference backlog.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Facet, Arbitrary)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum BacklogJobState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl BacklogJobState {
    /// Whether this job has not yet reached a terminal state.
    #[must_use]
    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    /// Human-readable label for tables and CLI output.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }
}
