use arbitrary::Arbitrary;
use facet::Facet;

/// Role classification for a live `teamy-transcriber` OS process.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Facet, Arbitrary)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum ProcessRole {
    /// Background resident daemon matching the active daemon IPC endpoint PID.
    Daemon,
    /// Non-daemon process owning one or more open Teamy Transcriber Studio windows.
    StudioWindow,
    /// Non-daemon process without open Studio windows (for example a CLI or headless process).
    Standalone,
}

impl ProcessRole {
    /// Classifies a live `teamy-transcriber` process from the active daemon PID and its
    /// correlated open Studio window count.
    #[must_use]
    pub const fn classify(pid: u32, daemon_pid: Option<u32>, window_count: usize) -> Self {
        if matches!(daemon_pid, Some(active_daemon_pid) if active_daemon_pid == pid) {
            Self::Daemon
        } else if window_count > 0 {
            Self::StudioWindow
        } else {
            Self::Standalone
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ProcessRole;

    #[test]
    fn daemon_pid_takes_precedence_even_if_windows_exist() {
        assert_eq!(
            ProcessRole::classify(100, Some(100), 0),
            ProcessRole::Daemon
        );
        assert_eq!(
            ProcessRole::classify(100, Some(100), 2),
            ProcessRole::Daemon
        );
    }

    #[test]
    fn non_daemon_with_windows_is_studio_window() {
        assert_eq!(
            ProcessRole::classify(200, Some(100), 1),
            ProcessRole::StudioWindow
        );
        assert_eq!(
            ProcessRole::classify(200, None, 3),
            ProcessRole::StudioWindow
        );
    }

    #[test]
    fn non_daemon_without_windows_is_standalone() {
        assert_eq!(
            ProcessRole::classify(300, Some(100), 0),
            ProcessRole::Standalone
        );
        assert_eq!(ProcessRole::classify(300, None, 0), ProcessRole::Standalone);
    }
}
