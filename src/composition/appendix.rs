use crate::history::TranscriptFolder;
use chrono::DateTime;
use chrono::Utc;
use uuid::Uuid;

/// A fresh opaque identity for each Live document, including across restarts.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct Appendix {
    pub id: Uuid,
    pub revision: u64,
    pub edited_at: DateTime<Utc>,
    pub text: String,
    pub folder: Option<TranscriptFolder>,
}

impl Default for Appendix {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            revision: 0,
            edited_at: DateTime::<Utc>::UNIX_EPOCH,
            text: String::new(),
            folder: None,
        }
    }
}

impl std::fmt::Debug for Appendix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Appendix")
            .field("revision", &self.revision)
            .field("bytes", &self.text.len())
            .finish_non_exhaustive()
    }
}
