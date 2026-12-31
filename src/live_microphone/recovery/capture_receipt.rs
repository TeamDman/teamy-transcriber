/// One writer per accepted UUID. These checkpoints are only advanced after
/// the corresponding file was synced and published. Never infer "saved" from
/// a WAV path or from successful recognition.
#[derive(Default)]
pub(super) struct CaptureReceipt {
    pub(super) source: bool,
    pub(super) source_hash: Option<[u8; 32]>,
    pub(super) events_hash: Option<[u8; 32]>,
    pub(super) initial_manifest: Option<[u8; 32]>,
    pub(super) normalized: Option<[u8; 32]>,
    pub(super) word_events: bool,
    pub(super) manifest: Option<[u8; 32]>,
    pub(super) phones: Option<[u8; 32]>,
    pub(super) issue: Option<String>,
    pub(super) phase: super::SavePhase,
}
