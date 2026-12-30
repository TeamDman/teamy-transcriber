//! One custom command-link button displayed by the native crash dialog.

use super::crash_dialog_action::CrashDialogAction;

/// Definition of a command-link button in [`super::crash_dialog_model::CrashDialogModel`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CrashDialogButton {
    pub action: CrashDialogAction,
    pub label: String,
    pub description: String,
}

impl CrashDialogButton {
    /// Format the button caption using Win32 `TaskDialog` command-link syntax (`"Title\nSubtitle"`).
    #[must_use]
    pub fn command_link_text(&self) -> String {
        format!("{}\n{}", self.label, self.description)
    }
}
