use facet::Facet;

/// Inspectable state of one active OS microphone capture lease.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct MicLeaseInfo {
    pub device_key: String,
    pub active_sessions: usize,
    pub started_at: String,
}
