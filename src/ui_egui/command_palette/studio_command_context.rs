//! Read-only Studio state snapshot used to evaluate command palette items.

/// Live Studio state read once per frame to compute command labels and availability.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "snapshot projects independent boolean UI and session availability flags"
)]
pub struct StudioCommandContext {
    pub is_running: bool,
    pub is_draining: bool,
    pub has_active_plain_transcript: bool,
    pub has_active_detailed_transcript: bool,
    pub has_active_utterances: bool,
    pub settings_open: bool,
    pub keep_recording: bool,
    pub keep_transcripts: bool,
    pub log_console_available: bool,
}
