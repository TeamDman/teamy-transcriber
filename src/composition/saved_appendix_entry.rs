use super::AppendixEntry;
use chrono::DateTime;
use chrono::Utc;
use facet::Facet;
use uuid::Uuid;

/// Persisted JSON representation of one timestamped [`AppendixEntry`].
#[derive(Clone, Eq, PartialEq, Facet)]
pub(crate) struct SavedAppendixEntry {
    pub id: Uuid,
    pub created_at: String,
    pub updated_at: String,
    pub text: String,
}

impl SavedAppendixEntry {
    /// Snapshot a live [`AppendixEntry`] for atomic JSON persistence.
    #[must_use]
    pub fn from_entry(entry: &AppendixEntry) -> Self {
        Self {
            id: entry.id,
            created_at: entry.created_at.to_rfc3339(),
            updated_at: entry.updated_at.to_rfc3339(),
            text: entry.text.clone(),
        }
    }

    /// Convert back to a live [`AppendixEntry`], falling back to `fallback_at` if a timestamp is malformed.
    #[must_use]
    pub fn into_entry(self, fallback_at: DateTime<Utc>) -> AppendixEntry {
        let updated_at = parse_utc(&self.updated_at).unwrap_or(fallback_at);
        let created_at = parse_utc(&self.created_at).unwrap_or(updated_at);
        AppendixEntry {
            id: self.id,
            created_at,
            updated_at,
            text: self.text,
        }
    }
}

impl std::fmt::Debug for SavedAppendixEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedAppendixEntry")
            .field("id", &self.id)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("bytes", &self.text.len())
            .finish_non_exhaustive()
    }
}

pub(super) fn parse_utc(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}
