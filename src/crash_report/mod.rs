//! Minecraft-style crash report generation, global panic hook, and native Windows crash dialog.
//!
//! Captures unhandled Rust panics on any thread as well as fatal errors returning from
//! `main()` in interactive GUI or resident daemon mode. Reports are written as plain UTF-8
//! text under `<AppHome>/crash-reports/` with ANSI escape codes stripped.

pub mod crash_console_mode;
pub mod crash_dialog_action;
pub mod crash_dialog_button;
pub mod crash_dialog_model;
pub mod crash_kind;
pub mod crash_report;
mod process_crash_context;
#[cfg(windows)]
mod win32_crash_dialog;

use crate::console_log_buffer::CONSOLE_LOG_BUFFER;
use crate::logging_init::shared_log_buffer;
use chrono::Local;
use chrono::Utc;
pub use crash_console_mode::CrashConsoleMode;
pub use crash_dialog_action::CrashDialogAction;
pub use crash_dialog_button::CrashDialogButton;
pub use crash_dialog_model::CrashDialogModel;
pub use crash_kind::CrashKind;
pub use crash_report::CrashReport;
use process_crash_context::ProcessCrashContext;
use std::backtrace::Backtrace;
use std::env::consts::ARCH;
use std::env::consts::OS;
use std::io;
use std::io::Write as _;
use std::panic::AssertUnwindSafe;
use std::panic::PanicHookInfo;
use std::panic::catch_unwind;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use teamy_cancellation::CancellationError;

/// Environment variable that suppresses modal crash dialogs (for automated verification).
pub const NO_CRASH_DIALOG_ENV_VAR: &str = "TEAMY_TRANSCRIBER_NO_CRASH_DIALOG";

const MAX_RECENT_LOG_LINES: usize = 250;
const MAX_RECENT_LOG_BYTES: usize = 64 * 1024;

static PROCESS_CONTEXT: OnceLock<Mutex<ProcessCrashContext>> = OnceLock::new();
static PANIC_HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
static IN_CRASH_HANDLER: AtomicBool = AtomicBool::new(false);
static CRASH_DIALOG_SHOWN: AtomicBool = AtomicBool::new(false);

fn context_cell() -> &'static Mutex<ProcessCrashContext> {
    PROCESS_CONTEXT.get_or_init(|| Mutex::new(ProcessCrashContext::fallback()))
}

fn snapshot_context() -> ProcessCrashContext {
    context_cell()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Record initial process metadata at startup before `color_eyre`, CLI parsing, or GUI setup.
pub fn init_process_context(version: String, launched_as_bare_gui: bool) {
    let mut guard = context_cell()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *guard = ProcessCrashContext::new(version, launched_as_bare_gui);
}

/// Record the resolved `<AppHome>/crash-reports` directory without creating it eagerly.
pub fn set_crash_reports_dir(dir: PathBuf) {
    let mut guard = context_cell()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard.crash_reports_dir = Some(dir);
}

/// Record the parsed command name and whether fatal errors should write a crash report
/// and (in detached mode) present the native GUI crash dialog.
pub fn set_command_context(command: &str, interactive_gui: bool, write_main_error_report: bool) {
    let mut guard = context_cell()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    command.clone_into(&mut guard.command);
    guard.interactive_gui = interactive_gui;
    guard.write_main_error_report = write_main_error_report;
}

/// Install the global panic hook wrapping the previously installed hook (such as `color_eyre`).
///
/// Safe to call multiple times; subsequent calls are no-ops.
pub fn install_panic_hook() {
    if PANIC_HOOK_INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if IN_CRASH_HANDLER.swap(true, Ordering::AcqRel) {
            previous(info);
            return;
        }
        handle_panic(info, previous.as_ref());
        IN_CRASH_HANDLER.store(false, Ordering::Release);
    }));
}

fn handle_panic(
    info: &PanicHookInfo<'_>,
    previous: &(dyn Fn(&PanicHookInfo<'_>) + Send + Sync + 'static),
) {
    let backtrace = Backtrace::force_capture().to_string();
    let context = snapshot_context();
    let console_mode = CrashConsoleMode::detect();
    let report = build_panic_report(info, &context, console_mode, backtrace);
    let save_result = persist_crash_report(&report, context.crash_reports_dir.as_deref());

    if console_mode.has_attached_console() {
        let _ = catch_unwind(AssertUnwindSafe(|| previous(info)));
    }
    report_saved_path_to_stderr(&save_result);

    let is_main_thread = std::thread::current().id() == context.main_thread_id;
    if is_main_thread && should_present_native_dialog(&context, console_mode) {
        present_dialog_once(&report, &save_result);
    }
}

/// Handle a fatal error returned from [`crate::main`].
///
/// - Normal user cancellation (`CancellationError`) never writes a crash report or shows a dialog.
/// - Interactive GUI and resident daemon errors write a crash report to `<AppHome>/crash-reports`.
/// - Inherited terminal sessions print the error and crash report path to `stderr`.
/// - Detached (or owned-only-console) interactive GUI sessions display the native crash dialog.
pub fn handle_main_error(error: &eyre::Report) {
    if IN_CRASH_HANDLER.swap(true, Ordering::AcqRel) {
        write_error_to_stderr(error);
        return;
    }

    let context = snapshot_context();
    let console_mode = CrashConsoleMode::detect();

    if is_user_cancellation(error) {
        write_error_to_stderr(error);
        IN_CRASH_HANDLER.store(false, Ordering::Release);
        return;
    }

    if !context.write_main_error_report {
        write_error_to_stderr(error);
        IN_CRASH_HANDLER.store(false, Ordering::Release);
        return;
    }

    let backtrace = Backtrace::force_capture().to_string();
    let report = build_fatal_error_report(error, &context, console_mode, backtrace);
    let save_result = persist_crash_report(&report, context.crash_reports_dir.as_deref());

    write_error_to_stderr(error);
    report_saved_path_to_stderr(&save_result);

    if should_present_native_dialog(&context, console_mode) {
        present_dialog_once(&report, &save_result);
    }

    IN_CRASH_HANDLER.store(false, Ordering::Release);
}

/// Returns `true` when `error` represents an intentional user cancellation (`Ctrl+C` / `Cancelled`).
#[must_use]
pub fn is_user_cancellation(error: &eyre::Report) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<CancellationError>().is_some())
}

fn should_present_native_dialog(
    context: &ProcessCrashContext,
    console_mode: CrashConsoleMode,
) -> bool {
    if cfg!(test) {
        return false;
    }
    if std::env::var_os(NO_CRASH_DIALOG_ENV_VAR).is_some() {
        return false;
    }
    context.interactive_gui && !console_mode.has_persistent_parent_console()
}

fn present_dialog_once(report: &CrashReport, save_result: &io::Result<PathBuf>) {
    if CRASH_DIALOG_SHOWN.swap(true, Ordering::AcqRel) {
        return;
    }
    #[cfg(windows)]
    {
        let (path, write_error) = match save_result {
            Ok(path) => (Some(path.clone()), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let model = CrashDialogModel::from_report(report, path, write_error.as_deref());
        win32_crash_dialog::show_native_crash_dialog(&model);
    }
    #[cfg(not(windows))]
    {
        let _ = (report, save_result);
    }
}

fn persist_crash_report(
    report: &CrashReport,
    preferred_dir: Option<&std::path::Path>,
) -> io::Result<PathBuf> {
    let mut last_error = None;
    if let Some(dir) = preferred_dir {
        match report.write_to_dir(dir) {
            Ok(path) => return Ok(path),
            Err(error) => last_error = Some(error),
        }
    }
    let fallback_dir = std::env::temp_dir()
        .join("teamy-transcriber")
        .join("crash-reports");
    match report.write_to_dir(&fallback_dir) {
        Ok(path) => Ok(path),
        Err(fallback_error) => Err(last_error.unwrap_or(fallback_error)),
    }
}

fn build_panic_report(
    info: &PanicHookInfo<'_>,
    context: &ProcessCrashContext,
    console_mode: CrashConsoleMode,
    backtrace: String,
) -> CrashReport {
    let location = info
        .location()
        .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
    let message = panic_payload_message(info);
    build_report(
        context,
        console_mode,
        CrashKind::Panic { location, message },
        backtrace,
    )
}

fn build_fatal_error_report(
    error: &eyre::Report,
    context: &ProcessCrashContext,
    console_mode: CrashConsoleMode,
    backtrace: String,
) -> CrashReport {
    let summary = strip_ansi(&format!("{error:#}"));
    let debug_chain = strip_ansi(&format!("{error:?}"));
    build_report(
        context,
        console_mode,
        CrashKind::FatalError {
            summary,
            debug_chain,
        },
        backtrace,
    )
}

fn build_report(
    context: &ProcessCrashContext,
    console_mode: CrashConsoleMode,
    kind: CrashKind,
    backtrace: String,
) -> CrashReport {
    let current_thread = std::thread::current();
    let thread_name = current_thread.name().unwrap_or("<unnamed>").to_owned();
    let thread_id = format!("{:?}", current_thread.id());
    CrashReport {
        app_name: "Teamy Transcriber".to_owned(),
        version: context.version.clone(),
        occurred_at_utc: Utc::now(),
        occurred_at_local: Local::now(),
        uptime: context.started_at.elapsed(),
        pid: std::process::id(),
        os: OS.to_owned(),
        arch: ARCH.to_owned(),
        command: context.command.clone(),
        console_mode,
        thread_name,
        thread_id,
        kind,
        backtrace,
        recent_logs: capture_recent_logs(),
    }
}

fn panic_payload_message(info: &PanicHookInfo<'_>) -> String {
    if let Some(text) = info.payload().downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = info.payload().downcast_ref::<String>() {
        text.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Capture an ANSI-stripped tail snapshot of recent runtime logs.
///
/// Uses [`CONSOLE_LOG_BUFFER`] first and falls back to [`shared_log_buffer`] when
/// the console log buffer is empty.
#[must_use]
pub fn capture_recent_logs() -> String {
    capture_recent_logs_from(&CONSOLE_LOG_BUFFER, &shared_log_buffer())
}

fn capture_recent_logs_from(
    console_buffer: &crate::console_log_buffer::ConsoleLogBuffer,
    structured_buffer: &teamy_tracing::capture::LogBuffer,
) -> String {
    let console_snapshot = console_buffer.snapshot_lossy();
    let cleaned_console = strip_ansi(&console_snapshot);
    if !cleaned_console.trim().is_empty() {
        return tail_lines(&cleaned_console, MAX_RECENT_LOG_LINES, MAX_RECENT_LOG_BYTES);
    }

    let mut cursor = 0;
    let formatted = structured_buffer.formatted_records_since(&mut cursor);
    if formatted.is_empty() {
        return String::new();
    }
    let joined = strip_ansi(&formatted.join("\n"));
    tail_lines(&joined, MAX_RECENT_LOG_LINES, MAX_RECENT_LOG_BYTES)
}

fn tail_lines(text: &str, max_lines: usize, max_bytes: usize) -> String {
    let all_lines: Vec<&str> = text.lines().collect();
    let start = all_lines.len().saturating_sub(max_lines);
    let mut selected = all_lines[start..].join("\n");
    if selected.len() > max_bytes {
        let mut cut = selected.len() - max_bytes;
        while cut < selected.len() && !selected.is_char_boundary(cut) {
            cut += 1;
        }
        if let Some(newline) = selected[cut..].find('\n') {
            selected = selected[cut + newline + 1..].to_owned();
        } else {
            selected = selected[cut..].to_owned();
        }
    }
    selected
}

fn write_error_to_stderr(error: &eyre::Report) {
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "Error: {error:?}");
    let _ = stderr.flush();
}

fn report_saved_path_to_stderr(save_result: &io::Result<PathBuf>) {
    let mut stderr = io::stderr().lock();
    match save_result {
        Ok(path) => {
            let _ = writeln!(stderr, "\nCrash report saved to: {}", path.display());
        }
        Err(error) => {
            let _ = writeln!(stderr, "\nFailed to save crash report: {error}");
        }
    }
    let _ = stderr.flush();
}

/// Remove ANSI CSI/OSC escape sequences so crash reports remain readable plain UTF-8 text.
#[must_use]
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                let _ = chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                let _ = chars.next();
                while let Some(next) = chars.next() {
                    if next == '\x07' {
                        break;
                    }
                    if next == '\x1b' && chars.peek() == Some(&'\\') {
                        let _ = chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                let _ = chars.next();
            }
            None => {}
        }
    }
    out
}

/// Format process uptime into a concise human-readable duration string.
#[must_use]
pub fn format_uptime(duration: Duration) -> String {
    let total_secs = duration.as_secs();
    let hours = total_secs / 3_600;
    let minutes = (total_secs % 3_600) / 60;
    let seconds = total_secs % 60;
    let tenths = duration.subsec_millis() / 100;
    if hours > 0 {
        format!("{hours}h {minutes:02}m {seconds:02}.{tenths}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}.{tenths}s")
    } else {
        format!("{seconds}.{tenths}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_ansi_removes_csi_and_osc_sequences_while_preserving_unicode() {
        let raw = "\x1b[1;31mERROR\x1b[0m \x1b]8;;https://example.com\x07link\x1b]8;;\x1b\\ /fəʊn/";
        assert_eq!(strip_ansi(raw), "ERROR link /fəʊn/");
    }

    #[test]
    fn format_uptime_covers_seconds_minutes_and_hours() {
        assert_eq!(format_uptime(Duration::from_millis(950)), "0.9s");
        assert_eq!(format_uptime(Duration::from_millis(65_400)), "1m 05.4s");
        assert_eq!(
            format_uptime(Duration::from_millis(7_325_200)),
            "2h 02m 05.2s"
        );
    }

    #[test]
    fn detects_cancellation_errors_anywhere_in_eyre_chain() {
        let cancelled =
            eyre::Report::new(CancellationError::new("Ctrl+C")).wrap_err("studio loop exited");
        assert!(is_user_cancellation(&cancelled));

        let regular = eyre::eyre!("graphics device lost");
        assert!(!is_user_cancellation(&regular));
    }

    #[test]
    fn tail_lines_enforces_line_and_byte_limits_on_utf8_boundaries() {
        let text = "line-1\nline-2\nline-3\nline-4\nline-5";
        assert_eq!(tail_lines(text, 2, 1024), "line-4\nline-5");
        assert_eq!(tail_lines("αβγ\nδεζ\nηθι", 10, 12), "ηθι");
    }

    #[test]
    fn dialog_policy_never_opens_during_unit_tests() {
        let context = ProcessCrashContext::new("0.1.0".to_owned(), true);
        assert!(!should_present_native_dialog(
            &context,
            CrashConsoleMode::Detached
        ));
    }

    #[test]
    fn recent_logs_prefers_console_buffer_and_falls_back_to_shared_log_buffer() {
        use crate::console_log_buffer::ConsoleLogBuffer;
        use std::time::SystemTime;
        use teamy_tracing::capture::LogBuffer;
        use teamy_tracing::capture::LogLevel;
        use teamy_tracing::capture::LogRecord;

        let mut console = ConsoleLogBuffer::with_capacity_limit(1024);
        let shared = LogBuffer::new();
        shared.push(LogRecord {
            timestamp: SystemTime::now(),
            level: LogLevel::Warn,
            target: "teamy_transcriber::test".into(),
            message: "fallback record".into(),
            fields: Vec::new(),
            file: None,
            line: None,
            spans: Vec::new(),
        });

        let fallback = capture_recent_logs_from(&console, &shared);
        assert!(fallback.contains("fallback record"), "{fallback}");

        writeln!(console, "\x1b[32mINFO\x1b[0m primary console log").unwrap();
        let primary = capture_recent_logs_from(&console, &shared);
        assert!(primary.contains("INFO primary console log"), "{primary}");
        assert!(!primary.contains('\x1b'));
    }
}
