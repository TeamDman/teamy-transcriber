//! Explicit user actions emitted by the Live view for `StudioApp` to execute asynchronously.

use std::path::PathBuf;

/// Action requested from the Live view that runs outside the pure UI render pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LiveViewAction {
    /// Browse saved local sessions without modifying Live.
    History,
    /// Reveal or open `path` in the OS file explorer on a background thread.
    OpenPathInExplorer(PathBuf),
    /// Open `path` in VS Code on a background thread.
    OpenPathInVsCode(PathBuf),
    /// Explicitly replay all unsent Dot-tracked microphone utterances to Dot.
    ReplayUnsentToDot,
}
