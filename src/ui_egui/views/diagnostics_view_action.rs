//! Navigation actions emitted by the Diagnostics view.

/// Action triggered by interactive controls on the Diagnostics page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticsViewAction {
    /// Jump to the dedicated top-level Daemon page.
    OpenDaemon,
}
