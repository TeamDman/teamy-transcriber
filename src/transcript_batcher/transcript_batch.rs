use std::fmt;

/// Sequence and text for one immutable batch within the current session.
#[derive(Clone, PartialEq, Eq)]
pub struct TranscriptBatch {
    pub sequence: u32,
    pub text: String,
}

impl fmt::Debug for TranscriptBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TranscriptBatch")
            .field("sequence", &self.sequence)
            .field("text_bytes", &self.text.len())
            .finish()
    }
}
