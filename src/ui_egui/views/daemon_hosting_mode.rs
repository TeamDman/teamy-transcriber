//! Connection/hosting topology between Studio and the resident daemon.

/// How Studio is currently connected to the shared-model daemon.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DaemonHostingMode {
    /// Studio owns and hosts the resident daemon in-process.
    Embedded,
    /// Studio is attached over local IPC to an external resident daemon process.
    External,
    /// No resident daemon is currently hosted or reachable.
    #[default]
    Disconnected,
}

impl DaemonHostingMode {
    /// Concise human-readable label shown in the Daemon and Diagnostics views.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Embedded => "Embedded in Studio",
            Self::External => "External resident daemon",
            Self::Disconnected => "Disconnected",
        }
    }

    /// Plain-English explanation of the current hosting topology.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Embedded => {
                "Studio hosts the shared-model daemon in-process and serves local CLI and CTMP clients."
            }
            Self::External => {
                "Studio is attached to an external resident daemon process over local IPC."
            }
            Self::Disconnected => {
                "No resident daemon is hosted or reachable for this AppHome (standalone or disabled)."
            }
        }
    }
}
