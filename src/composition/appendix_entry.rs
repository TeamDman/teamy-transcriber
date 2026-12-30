use chrono::DateTime;
use chrono::Utc;
use uuid::Uuid;

/// One timestamped typed or pasted block belonging to a Live document's appendix.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct AppendixEntry {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub text: String,
}

impl AppendixEntry {
    /// Create a fresh entry stamped at `now`.
    #[must_use]
    pub fn new(text: String, now: DateTime<Utc>) -> Self {
        Self {
            id: Uuid::new_v4(),
            created_at: now,
            updated_at: now,
            text,
        }
    }

    /// Whether this entry contains any non-whitespace characters.
    #[must_use]
    pub fn has_content(&self) -> bool {
        !self.text.trim().is_empty()
    }
}

impl std::fmt::Debug for AppendixEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppendixEntry")
            .field("id", &self.id)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("bytes", &self.text.len())
            .finish_non_exhaustive()
    }
}
