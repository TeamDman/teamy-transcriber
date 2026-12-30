//! Navigation and safe lifecycle actions emitted by the Daemon view.

use std::path::PathBuf;

/// Action triggered by interactive controls on the top-level Daemon page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DaemonViewAction {
    /// Jump directly to the Backlog page to inspect queued and running jobs.
    OpenBacklog,
    /// Safely unload Studio's idle in-process live model cache when capture is stopped.
    UnloadStudioModels,
    /// Reveal a session's saved transcript file in the OS file manager.
    OpenPathInExplorer(PathBuf),
    /// Open a session's saved transcript file in VS Code.
    OpenPathInVsCode(PathBuf),
}
