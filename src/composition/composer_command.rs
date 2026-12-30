use facet::Facet;
use uuid::Uuid;

/// Only the live owner can accept edits. An old retry cannot append twice.
#[derive(Clone, Eq, PartialEq, Facet)]
#[facet(tag = "action", rename_all = "snake_case")]
#[repr(u8)]
pub enum ComposerCommand {
    Status,
    Append {
        document: Uuid,
        revision: u64,
        text: String,
    },
    Edit {
        document: Uuid,
        revision: u64,
        text: String,
    },
    EditEntry {
        document: Uuid,
        revision: u64,
        entry_id: Uuid,
        text: String,
    },
    RemoveEntry {
        document: Uuid,
        revision: u64,
        entry_id: Uuid,
    },
}

impl std::fmt::Debug for ComposerCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Status => "Status",
            Self::Append { .. } => "Append (redacted)",
            Self::Edit { .. } => "Edit (redacted)",
            Self::EditEntry { .. } => "EditEntry (redacted)",
            Self::RemoveEntry { .. } => "RemoveEntry",
        })
    }
}
