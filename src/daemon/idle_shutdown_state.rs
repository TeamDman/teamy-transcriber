use std::time::Duration;

/// Instantaneous evaluation of the daemon's idle auto-shutdown timer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdleShutdownState {
    /// At least one Studio window, live session, or pending backlog job is active.
    Active,
    /// Zero activity, and idle auto-shutdown is disabled (`timeout == 0`).
    IdleDisabled,
    /// Zero activity; daemon will shut down once `remaining` elapses.
    CountingDown { remaining: Duration },
    /// Idle shutdown timeout has elapsed; daemon should exit cleanly.
    ShouldShutdown,
}
