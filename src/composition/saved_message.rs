use super::MAX_MESSAGE_BYTES;
use super::MAX_TYPED_BYTES;
use super::MESSAGE_SUFFIX;
use crate::ui_egui::session::TranscriptDocument;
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
    pub sources: Vec<(String, Vec<u64>)>,
    pub unavailable: usize,
}

impl SavedMessage {
    pub fn snapshot(document: &TranscriptDocument, root: &Path) -> Self {
        let mut message = Self {
            document: document.appendix.id,
            revision: document.appendix.revision,
            // Additional speech updates the links, never the typed edit timestamp.
            updated_at: document.appendix.edited_at.to_rfc3339(),
            typed: document.appendix.text.clone(),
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

    pub fn save(&self, root: &Path) -> Result<()> {
        ensure!(
            root.is_absolute(),
            "An absolute transcript folder is required"
        );
        ensure!(self.typed.len() <= MAX_TYPED_BYTES, "Appendix too long");
        let path = root.join(format!("{}{MESSAGE_SUFFIX}", self.document));
        if self.typed.is_empty() {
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
