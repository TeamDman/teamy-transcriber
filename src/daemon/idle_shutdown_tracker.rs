use super::idle_shutdown_state::IdleShutdownState;
use std::time::Duration;
use std::time::Instant;

/// Default Ollama-style idle auto-shutdown timeout (15 minutes) when zero windows,
/// zero sessions, and zero pending backlog jobs remain active.
pub const DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES: u32 = 15;

/// Tracks idle duration across Studio windows, live sessions, and backlog jobs.
///
/// Setting `timeout_minutes` to `0` disables automatic idle shutdown.
#[derive(Clone, Debug)]
pub struct IdleShutdownTracker {
    timeout_minutes: u32,
    idle_since: Option<Instant>,
}

impl Default for IdleShutdownTracker {
    fn default() -> Self {
        Self::new(DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES)
    }
}

impl IdleShutdownTracker {
    /// Create a tracker with `timeout_minutes` (`0` disables auto-exit).
    #[must_use]
    pub const fn new(timeout_minutes: u32) -> Self {
        Self {
            timeout_minutes,
            idle_since: None,
        }
    }

    /// Configured idle shutdown timeout in minutes (`0` means disabled).
    #[must_use]
    pub const fn timeout_minutes(&self) -> u32 {
        self.timeout_minutes
    }

    /// Update the configured idle shutdown timeout in minutes (`0` disables auto-exit).
    pub const fn set_timeout_minutes(&mut self, minutes: u32) {
        self.timeout_minutes = minutes;
    }

    /// Configured timeout duration, or `None` when auto-exit is disabled.
    #[must_use]
    pub fn timeout(&self) -> Option<Duration> {
        (self.timeout_minutes > 0)
            .then(|| Duration::from_secs(u64::from(self.timeout_minutes) * 60))
    }

    /// Observe current activity counts at monotonic instant `now`.
    pub fn observe(
        &mut self,
        now: Instant,
        active_windows: usize,
        active_sessions: usize,
        pending_backlog_jobs: usize,
    ) -> IdleShutdownState {
        if active_windows > 0 || active_sessions > 0 || pending_backlog_jobs > 0 {
            self.idle_since = None;
            return IdleShutdownState::Active;
        }
        let Some(timeout) = self.timeout() else {
            self.idle_since.get_or_insert(now);
            return IdleShutdownState::IdleDisabled;
        };
        let since = *self.idle_since.get_or_insert(now);
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= timeout {
            IdleShutdownState::ShouldShutdown
        } else {
            IdleShutdownState::CountingDown {
                remaining: timeout.saturating_sub(elapsed),
            }
        }
    }

    /// Remaining idle seconds before shutdown at `now`, if currently counting down.
    #[must_use]
    pub fn remaining_secs(&self, now: Instant) -> Option<u64> {
        let timeout = self.timeout()?;
        let since = self.idle_since?;
        let elapsed = now.saturating_duration_since(since);
        Some(timeout.saturating_sub(elapsed).as_secs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_timeout_counts_down_resets_on_activity_and_respects_zero_disable() {
        let start = Instant::now();
        let mut tracker = IdleShutdownTracker::new(10);

        // Active Studio window prevents countdown.
        assert_eq!(tracker.observe(start, 1, 0, 0), IdleShutdownState::Active);
        assert_eq!(tracker.remaining_secs(start), None);

        // Window closes with zero sessions/backlog -> countdown begins at 10m.
        assert_eq!(
            tracker.observe(start, 0, 0, 0),
            IdleShutdownState::CountingDown {
                remaining: Duration::from_mins(10),
            }
        );
        let at_6m = start + Duration::from_mins(6);
        assert_eq!(
            tracker.observe(at_6m, 0, 0, 0),
            IdleShutdownState::CountingDown {
                remaining: Duration::from_mins(4),
            }
        );

        // External Notebook session starts at 6m -> resets idle timer completely.
        assert_eq!(tracker.observe(at_6m, 0, 1, 0), IdleShutdownState::Active);
        assert_eq!(tracker.remaining_secs(at_6m), None);

        // Session ends at 8m -> fresh 10m countdown from 8m.
        let session_end = start + Duration::from_mins(8);
        assert_eq!(
            tracker.observe(session_end, 0, 0, 0),
            IdleShutdownState::CountingDown {
                remaining: Duration::from_mins(10),
            }
        );

        // At 18m (10m after 8m) -> ShouldShutdown!
        let timeout_elapsed = start + Duration::from_mins(18);
        assert_eq!(
            tracker.observe(timeout_elapsed, 0, 0, 0),
            IdleShutdownState::ShouldShutdown
        );

        // Setting timeout to 0 disables auto-exit even after long idle.
        tracker.set_timeout_minutes(0);
        assert_eq!(
            tracker.observe(timeout_elapsed + Duration::from_hours(2), 0, 0, 0),
            IdleShutdownState::IdleDisabled
        );
    }
}
