//! Interactive button actions supported by the native crash dialog.

/// Actions available inside the native Windows crash dialog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CrashDialogAction {
    /// Open the saved crash report `.txt` file in the system default text viewer.
    OpenCrashLog,
    /// Open File Explorer with the crash report file selected.
    OpenCrashFolder,
    /// Copy the crash report filesystem path to the clipboard.
    CopyLogPath,
    /// Dismiss the crash dialog and let the process exit non-zero.
    Close,
}

impl CrashDialogAction {
    /// Win32 button ID for opening the crash log file.
    pub const OPEN_CRASH_LOG_ID: i32 = 1001;
    /// Win32 button ID for revealing the crash log folder.
    pub const OPEN_CRASH_FOLDER_ID: i32 = 1002;
    /// Win32 button ID for copying the crash report path.
    pub const COPY_LOG_PATH_ID: i32 = 1003;
    /// Standard Win32 `IDCLOSE` button identifier.
    pub const CLOSE_ID: i32 = 8;

    /// Map a Win32 `TaskDialog` button ID back to a semantic action.
    #[must_use]
    pub const fn from_button_id(button_id: i32) -> Self {
        match button_id {
            Self::OPEN_CRASH_LOG_ID => Self::OpenCrashLog,
            Self::OPEN_CRASH_FOLDER_ID => Self::OpenCrashFolder,
            Self::COPY_LOG_PATH_ID => Self::CopyLogPath,
            _ => Self::Close,
        }
    }

    /// Win32 button ID corresponding to this action.
    #[must_use]
    pub const fn button_id(self) -> i32 {
        match self {
            Self::OpenCrashLog => Self::OPEN_CRASH_LOG_ID,
            Self::OpenCrashFolder => Self::OPEN_CRASH_FOLDER_ID,
            Self::CopyLogPath => Self::COPY_LOG_PATH_ID,
            Self::Close => Self::CLOSE_ID,
        }
    }

    /// Whether clicking this action should dismiss the dialog.
    ///
    /// Returns `false` for log/folder/copy actions so users can click multiple
    /// actions in one crash session without the dialog closing prematurely.
    #[must_use]
    pub const fn closes_dialog(self) -> bool {
        matches!(self, Self::Close)
    }
}
