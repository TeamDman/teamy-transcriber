//! One non-blocking poll batch drained from a [`super::daemon_session_stream::DaemonSessionStream`].

use crate::daemon::SessionEvent;

/// Result of one non-blocking poll tick against an observed daemon session stream.
#[derive(Debug, Default)]
pub struct SessionStreamDrain {
    pub events: Vec<SessionEvent>,
    pub lagged: u64,
    pub closed: bool,
}
