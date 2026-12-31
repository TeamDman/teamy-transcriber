use super::StreamState;
use crate::domain::RecordingId;
use facet::Facet;

/// Diagnostics and control responses must not contain transcript or PCM.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent receipt and action flags in the wire format"
)]
pub struct RecoveryItem {
    pub recording_id: RecordingId,
    /// For a separate retained-source result. Never contains a file name or text.
    pub retry_id: Option<String>,
    pub words: StreamState,
    pub phonemes: StreamState,
    pub duration_ms: u64,
    pub source_saved: bool,
    pub metadata_saved: bool,
    pub journal_pending: bool,
    pub can_retry: bool,
    pub can_flush: bool,
    pub issue: Option<String>,
}
