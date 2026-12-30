//! Mutable process-wide metadata read by the panic hook and fatal error handler.

use std::path::PathBuf;
use std::thread::ThreadId;
use std::time::Instant;

/// Process lifecycle context recorded during startup so crash reports include accurate
/// version, uptime, command mode, and target directory information.
#[derive(Clone, Debug)]
pub(crate) struct ProcessCrashContext {
    pub(crate) started_at: Instant,
    pub(crate) main_thread_id: ThreadId,
    pub(crate) version: String,
    pub(crate) command: String,
    pub(crate) crash_reports_dir: Option<PathBuf>,
    pub(crate) interactive_gui: bool,
    pub(crate) write_main_error_report: bool,
}

impl ProcessCrashContext {
    /// Initialize fallback process context before `main()` finishes startup.
    #[must_use]
    pub(crate) fn fallback() -> Self {
        Self {
            started_at: Instant::now(),
            main_thread_id: std::thread::current().id(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            command: "unknown".to_owned(),
            crash_reports_dir: None,
            interactive_gui: false,
            write_main_error_report: false,
        }
    }

    /// Initialize context at process entry with resolved build metadata and bare-GUI hint.
    #[must_use]
    pub(crate) fn new(version: String, launched_as_bare_gui: bool) -> Self {
        Self {
            started_at: Instant::now(),
            main_thread_id: std::thread::current().id(),
            version,
            command: if launched_as_bare_gui {
                "gui".to_owned()
            } else {
                "cli".to_owned()
            },
            crash_reports_dir: None,
            interactive_gui: launched_as_bare_gui,
            write_main_error_report: launched_as_bare_gui,
        }
    }
}
