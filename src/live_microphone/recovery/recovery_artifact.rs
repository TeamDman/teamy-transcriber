use crate::domain::RecordingId;
use crate::phone_runtime::PhoneChunk;
use crate::workflow::WindowWords;
use facet::Facet;

/// A retained source retry never rewrites events, edited text, normalized
/// audio, phones.json or the original session journal. Each stream commits
/// once under the same attempt ID even if its sibling needs another try.
#[derive(Facet)]
pub(super) struct RecoveryArtifact {
    pub(super) schema_version: u32,
    pub(super) recording_id: RecordingId,
    pub(super) attempt_id: String,
    pub(super) requested_at: String,
    pub(super) source_sha256: String,
    pub(super) words: Option<WindowWords>,
    pub(super) phonemes: Option<Vec<PhoneChunk>>,
}
