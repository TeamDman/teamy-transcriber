use super::mic_session_kind::MicSessionKind;
use facet::Facet;

/// Inspectable metadata for one active live session managed by the daemon.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct SessionInfo {
    pub session_id: String,
    pub kind: MicSessionKind,
    pub device_key: String,
    pub label: String,
    pub mode: String,
    pub started_at: String,
    pub attuned_subscribers: usize,
}
