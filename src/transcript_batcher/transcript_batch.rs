use std::fmt;

/// Sequence, covered utterance IDs, and text for one immutable batch within the current session.
#[derive(Clone, PartialEq, Eq)]
pub struct TranscriptBatch {
    pub sequence: u32,
    pub utterance_seqs: Vec<u64>,
    pub text: String,
}

impl fmt::Debug for TranscriptBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TranscriptBatch")
            .field("sequence", &self.sequence)
            .field("utterance_seqs", &self.utterance_seqs)
            .field("text_bytes", &self.text.len())
            .finish()
    }
}
