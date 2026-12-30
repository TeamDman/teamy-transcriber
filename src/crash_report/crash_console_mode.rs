//! Console attachment classification for crash reporting and dialog policy.

/// Console state observed when a crash occurs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CrashConsoleMode {
    /// No console is attached (for example, Explorer or Start Menu GUI launch).
    Detached,
    /// A console owned solely by this process is attached (for example, tray "Show logs")
    /// and will disappear as soon as the process exits.
    Owned,
    /// A parent terminal console is shared with this process and remains visible after exit.
    Inherited,
}

impl CrashConsoleMode {
    /// Detect the current process's console attachment state.
    #[must_use]
    pub fn detect() -> Self {
        #[cfg(windows)]
        {
            match crate::tray_console::console_process_count() {
                0 => Self::Detached,
                1 => Self::Owned,
                _ => Self::Inherited,
            }
        }
        #[cfg(not(windows))]
        {
            use std::io::IsTerminal;
            if std::io::stderr().is_terminal() {
                Self::Inherited
            } else {
                Self::Detached
            }
        }
    }

    /// Human-readable label included in crash report headers.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Detached => "detached",
            Self::Owned => "owned",
            Self::Inherited => "inherited",
        }
    }

    /// Whether writing diagnostics to `stderr` currently reaches an attached console.
    #[must_use]
    pub const fn has_attached_console(self) -> bool {
        !matches!(self, Self::Detached)
    }

    /// Whether a parent terminal remains open after this process exits.
    #[must_use]
    pub const fn has_persistent_parent_console(self) -> bool {
        matches!(self, Self::Inherited)
    }
}
