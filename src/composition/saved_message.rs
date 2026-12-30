use super::AppendixEntry;
use super::MAX_MESSAGE_BYTES;
use super::MAX_TYPED_BYTES;
use super::MESSAGE_SUFFIX;
use super::SavedAppendixEntry;
use super::saved_appendix_entry::parse_utc;
use crate::ui_egui::session::TranscriptDocument;
use chrono::DateTime;
use chrono::Utc;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use tempfile::NamedTempFile;
use uuid::Uuid;

/// Speech remains in the original journals. A document can start midway through a
/// journal and later span a rotation. Resolve by (sibling filename, sequence) only.
#[derive(Facet)]
pub(crate) struct SavedMessage {
    pub document: Uuid,
    pub revision: u64,
    pub updated_at: String,
    pub typed: String,
    #[facet(default)]
    pub entries: Vec<SavedAppendixEntry>,
    pub sources: Vec<(String, Vec<u64>)>,
    pub unavailable: usize,
}

impl SavedMessage {
    pub fn snapshot(document: &TranscriptDocument, root: &Path) -> Self {
        let entries: Vec<SavedAppendixEntry> = document
            .appendix
            .entries()
            .iter()
            .filter(|entry| entry.has_content())
            .map(SavedAppendixEntry::from_entry)
            .collect();
        let mut message = Self {
            document: document.appendix.id,
            revision: document.appendix.revision,
            // Additional speech updates the links, never the typed edit timestamp.
            updated_at: document.appendix.edited_at.to_rfc3339(),
            typed: document.appendix.text().to_owned(),
            entries,
            sources: Vec::new(),
            unavailable: 0,
        };
        for part in &document.utterances {
            let Some(name) = part
                .detailed_transcript_path
                .as_deref()
                .filter(|path| path.parent() == Some(root))
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .filter(|s| s.ends_with(".detailed.ndjson"))
            else {
                message.unavailable += 1;
                continue;
            };
            if let Some((last, seqs)) = message.sources.last_mut()
                && last == name
            {
                seqs.push(part.utterance_seq);
            } else {
                message
                    .sources
                    .push((name.to_owned(), vec![part.utterance_seq]));
            }
        }
        message
    }

    /// Resolve timestamped appendix entries with 100% backward compatibility for legacy JSON files.
    ///
    /// When an older `.appendix.json` file only contains `typed` and `updated_at` (with empty
    /// `entries`), synthesizes a single entry whose `created_at` and `updated_at` equal the
    /// file's `updated_at` timestamp so zero existing drafts or history records are lost.
    #[must_use]
    pub fn resolved_entries(&self) -> Vec<AppendixEntry> {
        let fallback_at = parse_utc(&self.updated_at).unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
        if !self.entries.is_empty() {
            return self
                .entries
                .iter()
                .cloned()
                .map(|saved| saved.into_entry(fallback_at))
                .filter(AppendixEntry::has_content)
                .collect();
        }
        if self.typed.trim().is_empty() {
            return Vec::new();
        }
        vec![AppendixEntry {
            id: self.document,
            created_at: fallback_at,
            updated_at: fallback_at,
            text: self.typed.clone(),
        }]
    }

    /// Combined plain typed text across resolved entries (falling back to legacy `typed`).
    #[must_use]
    pub fn combined_typed_text(&self) -> String {
        let entries = self.resolved_entries();
        if entries.is_empty() {
            return String::new();
        }
        let mut combined = String::new();
        for entry in entries {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&entry.text);
        }
        combined
    }

    /// Whether this snapshot carries any non-empty typed content.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.typed.trim().is_empty() && self.entries.iter().all(|e| e.text.trim().is_empty())
    }

    /// Total byte length across typed payload and entries for bounded validation.
    pub fn validated_typed_bytes(&self) -> Result<usize> {
        ensure!(
            self.typed.len() <= MAX_TYPED_BYTES && !self.typed.contains('\0'),
            "Appendix too long"
        );
        let mut entry_bytes = 0_usize;
        for entry in &self.entries {
            ensure!(!entry.text.contains('\0'), "Appendix contains NUL byte");
            entry_bytes = entry_bytes.saturating_add(entry.text.len());
            ensure!(entry_bytes <= MAX_TYPED_BYTES, "Appendix too long");
        }
        Ok(self.typed.len().max(entry_bytes))
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        ensure!(
            root.is_absolute(),
            "An absolute transcript folder is required"
        );
        let _ = self.validated_typed_bytes()?;
        let path = root.join(format!("{}{MESSAGE_SUFFIX}", self.document));
        if self.is_empty() {
            match fs::remove_file(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                result => result?,
            }
            return Ok(());
        }
        let bytes = facet_json::to_string(self)?;
        ensure!(
            bytes.len() as u64 <= MAX_MESSAGE_BYTES,
            "Too many references to save"
        );
        let mut file = NamedTempFile::new_in(root)?;
        file.write_all(bytes.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&path)?;
        Ok(())
    }
}
