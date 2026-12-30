use super::AppendixEntry;
use super::ComposerCommand;
use super::MAX_TYPED_BYTES;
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
    entries: Vec<AppendixEntry>,
    text: String,
    pub folder: Option<TranscriptFolder>,
}

impl Default for Appendix {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            revision: 0,
            edited_at: DateTime::<Utc>::UNIX_EPOCH,
            entries: Vec::new(),
            text: String::new(),
            folder: None,
        }
    }
}

impl Appendix {
    /// Combined plain text of all non-empty timestamped blocks in chronological order.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// All timestamped entries belonging to this appendix.
    #[must_use]
    pub fn entries(&self) -> &[AppendixEntry] {
        &self.entries
    }

    /// Whether there is any non-empty typed content in this appendix.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Count of non-empty timestamped blocks.
    #[must_use]
    pub fn non_empty_entry_count(&self) -> usize {
        self.entries.iter().filter(|e| e.has_content()).count()
    }

    /// Apply one revision-checked [`ComposerCommand`], returning `true` when the appendix mutated.
    pub fn apply_command(
        &mut self,
        command: ComposerCommand,
        now: DateTime<Utc>,
    ) -> Result<bool, String> {
        let stale =
            || "Document or appendix changed. Refresh composer status before editing.".to_owned();
        match command {
            ComposerCommand::Status => Ok(false),
            ComposerCommand::Append {
                document,
                revision,
                text,
            } => {
                if document != self.id || revision != self.revision {
                    return Err(stale());
                }
                let _ = self.append_entry(text, now)?;
                Ok(true)
            }
            ComposerCommand::Edit {
                document,
                revision,
                text,
            } => {
                if document != self.id || revision != self.revision {
                    return Err(stale());
                }
                self.replace_all(text, now)?;
                Ok(true)
            }
            ComposerCommand::EditEntry {
                document,
                revision,
                entry_id,
                text,
            } => {
                if document != self.id || revision != self.revision {
                    return Err(stale());
                }
                self.edit_entry(entry_id, text, now)?;
                Ok(true)
            }
            ComposerCommand::RemoveEntry {
                document,
                revision,
                entry_id,
            } => {
                if document != self.id || revision != self.revision {
                    return Err(stale());
                }
                self.remove_entry(entry_id, now)?;
                Ok(true)
            }
        }
    }

    /// Append a new timestamped block stamped at `now`.
    ///
    /// Returns the created entry's ID when a non-empty block was added.
    pub fn append_entry(
        &mut self,
        text: String,
        now: DateTime<Utc>,
    ) -> Result<Option<Uuid>, String> {
        let mut next_entries = self.entries.clone();
        let created_id = if text.trim().is_empty() {
            None
        } else {
            let entry = AppendixEntry::new(text, now);
            let id = entry.id;
            next_entries.push(entry);
            Some(id)
        };
        let combined = Self::validate_and_join(&next_entries)?;
        self.entries = next_entries;
        self.text = combined;
        self.revision += 1;
        self.edited_at = now;
        Ok(created_id)
    }

    /// Replace the entire appendix text (used by `composer edit`).
    ///
    /// Preserves the earliest existing block's `created_at` when replacing non-empty content,
    /// or clears all blocks when given whitespace-only input.
    pub fn replace_all(&mut self, text: String, now: DateTime<Utc>) -> Result<(), String> {
        let next_entries = if text.trim().is_empty() {
            Vec::new()
        } else if let Some(first) = self.entries.first() {
            vec![AppendixEntry {
                id: first.id,
                created_at: first.created_at,
                updated_at: now,
                text,
            }]
        } else {
            vec![AppendixEntry::new(text, now)]
        };
        let combined = Self::validate_and_join(&next_entries)?;
        self.entries = next_entries;
        self.text = combined;
        self.revision += 1;
        self.edited_at = now;
        Ok(())
    }

    /// Edit one existing timestamped block, preserving its original `created_at` timestamp.
    pub fn edit_entry(
        &mut self,
        entry_id: Uuid,
        text: String,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        let mut next_entries = self.entries.clone();
        let Some(target) = next_entries.iter_mut().find(|entry| entry.id == entry_id) else {
            return Err("Appendix block no longer exists. Refresh before editing.".into());
        };
        target.text = text;
        target.updated_at = now;
        let combined = Self::validate_and_join(&next_entries)?;
        self.entries = next_entries;
        self.text = combined;
        self.revision += 1;
        self.edited_at = now;
        Ok(())
    }

    /// Remove one timestamped block by ID.
    pub fn remove_entry(&mut self, entry_id: Uuid, now: DateTime<Utc>) -> Result<(), String> {
        let mut next_entries = self.entries.clone();
        let before = next_entries.len();
        next_entries.retain(|entry| entry.id != entry_id);
        if next_entries.len() == before {
            return Err("Appendix block no longer exists.".into());
        }
        let combined = Self::validate_and_join(&next_entries)?;
        self.entries = next_entries;
        self.text = combined;
        self.revision += 1;
        self.edited_at = now;
        Ok(())
    }

    /// Populate synthetic fixture text with a deterministic timestamp (used by headless screenshots/tests).
    pub fn set_fixture_text(&mut self, text: impl Into<String>, at: DateTime<Utc>) {
        let text = text.into();
        if text.trim().is_empty() {
            self.entries.clear();
            self.text.clear();
        } else {
            self.entries = vec![AppendixEntry::new(text.clone(), at)];
            self.text = text;
        }
        self.edited_at = at;
    }

    /// Validate all entries against size and NUL constraints and return their joined plain text.
    pub fn validate_and_join(entries: &[AppendixEntry]) -> Result<String, String> {
        let mut total_raw_bytes = 0_usize;
        let mut combined = String::new();
        for entry in entries {
            if entry.text.contains('\0') {
                return Err("Use up to 64 KiB of UTF-8 text without NUL characters.".into());
            }
            total_raw_bytes = total_raw_bytes.saturating_add(entry.text.len());
            if total_raw_bytes > MAX_TYPED_BYTES {
                return Err("Use up to 64 KiB of UTF-8 text without NUL characters.".into());
            }
            if !entry.has_content() {
                continue;
            }
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&entry.text);
        }
        if combined.len() > MAX_TYPED_BYTES {
            return Err("Use up to 64 KiB of UTF-8 text without NUL characters.".into());
        }
        Ok(combined)
    }
}

impl std::fmt::Debug for Appendix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Appendix")
            .field("revision", &self.revision)
            .field("entries", &self.entries.len())
            .field("bytes", &self.text.len())
            .finish_non_exhaustive()
    }
}
