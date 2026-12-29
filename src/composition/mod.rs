//! Document-local text. No transport, clipboard, microphone or replay API.
mod appendix;
mod composer_command;
mod composer_status;
mod draft_writer;
mod saved_message;

pub(crate) use appendix::Appendix;
pub use composer_command::ComposerCommand;
pub use composer_status::ComposerStatus;
pub(crate) use draft_writer::DraftWriter;
pub(crate) use saved_message::SavedMessage;

pub(crate) const MAX_TYPED_BYTES: usize = 64 * 1024;
pub(crate) const MAX_MESSAGE_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const MESSAGE_SUFFIX: &str = ".appendix.json";

/// Keep a long note from displacing the rolling voice preview. This bounded
/// summary is used only by the translucent overlay, never for copy or storage.
pub(crate) fn overlay_preview(mut speech: String, typed: &str) -> String {
    let trimmed = typed.trim();
    if !trimmed.is_empty() {
        let first = trimmed.lines().next().unwrap_or_default();
        let mut chars = first.chars();
        let prefix: String = chars.by_ref().take(41).collect();
        if !speech.is_empty() {
            speech.push('\n');
        }
        speech.push_str("Typed · ");
        speech.push_str(&prefix);
        if chars.next().is_some() || first.len() < trimmed.len() {
            speech.push('…');
        }
    }
    speech
}

/// Keep authored text distinct from timestamped dictation in every local output.
pub(crate) fn compose(mut speech: String, typed: &str) -> String {
    if !typed.trim().is_empty() {
        if !speech.is_empty() {
            if !speech.ends_with('\n') {
                speech.push('\n');
            }
            speech.push('\n');
        }
        speech.push_str("Appendix (typed)\n");
        speech.push_str(typed);
    }
    speech
}
