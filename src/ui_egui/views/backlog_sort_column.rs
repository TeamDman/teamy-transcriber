//! Sortable columns for the Studio Transcription Backlog table.

/// Column used to sort the Studio Transcription Backlog table.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BacklogSortColumn {
    #[default]
    Priority,
    State,
    Kind,
    Source,
    Submitted,
}

impl BacklogSortColumn {
    /// Human-readable column header label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Priority => "Priority",
            Self::State => "State",
            Self::Kind => "Kind",
            Self::Source => "Source",
            Self::Submitted => "Submitted",
        }
    }
}
