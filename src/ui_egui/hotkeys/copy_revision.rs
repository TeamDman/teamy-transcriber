use crate::ui_egui::session::TranscriptDocument;
use uuid::Uuid;

/// The numeric document sequence can recur in a new Studio session.
/// Pin the unique draft and the user's typed revision while ASR drains.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CopyRevision {
    document: Uuid,
    typed: u64,
    pub(super) lines: usize,
}

impl From<&TranscriptDocument> for CopyRevision {
    fn from(doc: &TranscriptDocument) -> Self {
        Self {
            document: doc.appendix.id,
            typed: doc.appendix.revision,
            lines: doc.line_count(),
        }
    }
}

impl CopyRevision {
    pub(super) fn same_document(self, doc: &TranscriptDocument) -> bool {
        self.document == doc.appendix.id
    }

    /// Accept speech completed during drain. A typed edit or a different
    /// document must still fail the check under the snapshot lock.
    pub(super) fn after_drain(self, doc: &TranscriptDocument) -> Self {
        Self {
            lines: doc.line_count(),
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_egui::hotkeys::TranscriptCopyOptions;
    use crate::ui_egui::hotkeys::copy_active_transcript_and_start_new_doc;
    use crate::ui_egui::session::StudioData;
    use chrono::Utc;
    use std::sync::Arc;
    use std::sync::Mutex;

    fn append(studio: &mut StudioData, text: &str) {
        let added = studio
            .documents
            .last_mut()
            .unwrap()
            .appendix
            .append_entry(text.into(), Utc::now())
            .unwrap();
        assert!(added.is_some());
    }

    #[test]
    fn delayed_copy_never_reads_a_replaced_or_edited_draft() {
        let studio = Arc::new(Mutex::new(StudioData::default()));
        let expected = {
            let mut initial = studio.lock().unwrap();
            append(&mut initial, "intended");
            CopyRevision::from(initial.active_document())
        };
        let options = TranscriptCopyOptions::default();
        let reject = |revision: CopyRevision| {
            let mut touched = false;
            let error =
                copy_active_transcript_and_start_new_doc(&studio, &options, Some(revision), |_| {
                    touched = true;
                    Ok(())
                })
                .unwrap_err();
            assert!(error.contains("changed"));
            assert!(!touched);
            assert_eq!(studio.lock().unwrap().active_document().sequence, 1);
        };

        // An edit while the model is finishing cannot be silently included.
        append(&mut studio.lock().unwrap(), "later appendix");
        let changed = expected.after_drain(studio.lock().unwrap().active_document());
        reject(changed);

        // The replacement even has the same sequence, revision and line count.
        let mut replacement = StudioData::default();
        append(&mut replacement, "replacement");
        assert!(!expected.same_document(replacement.active_document()));
        *studio.lock().unwrap() = replacement;
        reject(expected);
        let current = CopyRevision::from(studio.lock().unwrap().active_document());
        let mut copied = false;
        let outcome =
            copy_active_transcript_and_start_new_doc(&studio, &options, Some(current), |text| {
                assert!(text.contains("replacement"));
                copied = true;
                Ok(())
            })
            .unwrap();
        assert_eq!(outcome, Some((0, 2)));
        assert!(copied);
    }
}
