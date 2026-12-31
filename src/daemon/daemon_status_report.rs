use super::mic_lease_info::MicLeaseInfo;
use super::model_residency_summary::ModelResidencySummary;
use super::session_info::SessionInfo;
use facet::Facet;

/// Snapshot of the resident daemon's status, shared models, leases, sessions, and backlog depth.
#[derive(Clone, Debug, Default, Eq, PartialEq, Facet)]
pub struct DaemonStatusReport {
    pub running: bool,
    pub pid: Option<u32>,
    pub endpoint: Option<String>,
    pub started_at: Option<String>,
    pub idle_timeout_minutes: u32,
    pub idle_remaining_secs: Option<u64>,
    pub studio_windows: usize,
    /// Regular local captures using this host for finalized inference.
    #[facet(default)]
    pub window_streams: usize,
    pub models: ModelResidencySummary,
    pub active_leases: Vec<MicLeaseInfo>,
    pub active_sessions: Vec<SessionInfo>,
    pub backlog_queued: usize,
    pub backlog_running: usize,
}

impl DaemonStatusReport {
    /// Report representing the absence of a running resident daemon.
    #[must_use]
    pub fn not_running(idle_timeout_minutes: u32) -> Self {
        Self {
            idle_timeout_minutes,
            ..Self::default()
        }
    }
}
