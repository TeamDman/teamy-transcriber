use facet::Facet;

/// Policy decision when a Studio window's close (`X`) button is clicked.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Facet)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum WindowCloseDecision {
    /// No other windows, external sessions, or backlog jobs remain; exit cleanly.
    ExitDaemon,
    /// Other sessions or backlog jobs remain active; hide window and stay resident in the tray.
    KeepResidentInTray,
}

impl WindowCloseDecision {
    /// Evaluate whether closing a Studio window should exit the daemon or keep it resident.
    ///
    /// `remaining_studio_windows` is the count of Studio windows that will remain open
    /// after this window closes. `active_external_sessions` excludes this window's own
    /// Studio capture session.
    #[must_use]
    pub const fn evaluate(
        remaining_studio_windows: usize,
        active_external_sessions: usize,
        pending_backlog_jobs: usize,
    ) -> Self {
        if remaining_studio_windows > 0 || active_external_sessions > 0 || pending_backlog_jobs > 0
        {
            Self::KeepResidentInTray
        } else {
            Self::ExitDaemon
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_window_close_exits_and_active_external_work_stays_resident() {
        assert_eq!(
            WindowCloseDecision::evaluate(0, 0, 0),
            WindowCloseDecision::ExitDaemon
        );
        assert_eq!(
            WindowCloseDecision::evaluate(0, 1, 0),
            WindowCloseDecision::KeepResidentInTray
        );
        assert_eq!(
            WindowCloseDecision::evaluate(0, 0, 2),
            WindowCloseDecision::KeepResidentInTray
        );
        assert_eq!(
            WindowCloseDecision::evaluate(1, 0, 0),
            WindowCloseDecision::KeepResidentInTray
        );
    }
}
