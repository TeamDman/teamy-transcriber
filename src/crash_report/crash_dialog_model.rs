//! Presentation model for the native Windows crash dialog.
//!
//! Kept separate from Win32 FFI calls so dialog copy, truncation, and
//! multi-click button policies can be verified cleanly in offline tests.

use super::crash_dialog_action::CrashDialogAction;
use super::crash_dialog_button::CrashDialogButton;
use super::crash_kind::CrashKind;
use super::crash_report::CrashReport;
use std::path::PathBuf;

const MAX_HEADLINE_CHARS: usize = 240;
const MAX_EXPANDED_LINES: usize = 22;

/// Platform-agnostic content and button layout for the native crash dialog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CrashDialogModel {
    pub title: String,
    pub main_instruction: String,
    pub content: String,
    pub expanded_details: Option<String>,
    pub footer: String,
    pub report_path: Option<PathBuf>,
    pub buttons: Vec<CrashDialogButton>,
}

impl CrashDialogModel {
    /// Construct a concise, scannable crash dialog model from a rendered crash report.
    #[must_use]
    pub fn from_report(
        report: &CrashReport,
        report_path: Option<PathBuf>,
        write_error: Option<&str>,
    ) -> Self {
        let headline = truncate_single_line(report.kind.headline(), MAX_HEADLINE_CHARS);
        let location_line = match &report.kind {
            CrashKind::Panic {
                location: Some(location),
                ..
            } => format!("\nLocation: {location}"),
            CrashKind::Panic { location: None, .. } | CrashKind::FatalError { .. } => String::new(),
        };

        let path_line = match (&report_path, write_error) {
            (Some(path), _) => format!("Crash report: {}", path.display()),
            (None, Some(error)) => format!("Crash report could not be saved: {error}"),
            (None, None) => "Crash report could not be saved.".to_owned(),
        };

        let content = format!(
            "Summary: {headline}{location_line}\nVersion: {}\n{path_line}",
            report.version
        );

        let expanded_details = build_expanded_details(report);
        let (buttons, footer) = if report_path.is_some() {
            (
                vec![
                    CrashDialogButton {
                        action: CrashDialogAction::OpenCrashLog,
                        label: "Open Crash Log".to_owned(),
                        description: "Open the full crash report, backtrace, and recent logs"
                            .to_owned(),
                    },
                    CrashDialogButton {
                        action: CrashDialogAction::OpenCrashFolder,
                        label: "Open Crash Folder".to_owned(),
                        description: "Reveal the saved crash report file in File Explorer"
                            .to_owned(),
                    },
                    CrashDialogButton {
                        action: CrashDialogAction::CopyLogPath,
                        label: "Copy Log Path".to_owned(),
                        description: "Copy the full crash report path to the clipboard".to_owned(),
                    },
                ],
                "You can open both the crash log and the crash folder before closing this window."
                    .to_owned(),
            )
        } else {
            (
                Vec::new(),
                "Close this dialog to exit Teamy Transcriber.".to_owned(),
            )
        };

        Self {
            title: "Teamy Transcriber Crashed".to_owned(),
            main_instruction: "Oh no — Teamy Transcriber ran into a problem and had to close."
                .to_owned(),
            content,
            expanded_details,
            footer,
            report_path,
            buttons,
        }
    }

    /// Plain-text fallback message used when `TaskDialogIndirect` is unavailable.
    #[must_use]
    pub fn fallback_message_box_text(&self) -> String {
        format!("{}\n\n{}", self.main_instruction, self.content)
    }
}

fn truncate_single_line(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return "(no error message provided)".to_owned();
    }
    let mut chars = collapsed.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn build_expanded_details(report: &CrashReport) -> Option<String> {
    let source = match &report.kind {
        CrashKind::FatalError { debug_chain, .. } if !debug_chain.trim().is_empty() => {
            debug_chain.as_str()
        }
        CrashKind::Panic { .. } | CrashKind::FatalError { .. } => report.backtrace.as_str(),
    };
    let lines: Vec<&str> = source
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .take(MAX_EXPANDED_LINES)
        .collect();
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crash_report::crash_console_mode::CrashConsoleMode;
    use chrono::Local;
    use chrono::Utc;
    use std::time::Duration;

    fn sample_report() -> CrashReport {
        CrashReport {
            app_name: "Teamy Transcriber".to_owned(),
            version: "0.1.0 (rev abc1234)".to_owned(),
            occurred_at_utc: Utc::now(),
            occurred_at_local: Local::now(),
            uptime: Duration::from_secs(75),
            pid: 4242,
            os: "windows".to_owned(),
            arch: "x86_64".to_owned(),
            command: "gui".to_owned(),
            console_mode: CrashConsoleMode::Detached,
            thread_name: "main".to_owned(),
            thread_id: "ThreadId(1)".to_owned(),
            kind: CrashKind::Panic {
                location: Some("src/ui_egui/app.rs:120:9".to_owned()),
                message: "index out of bounds: the len is 0 but the index is 1".to_owned(),
            },
            backtrace: "   0: teamy_transcriber::crash_site\n   1: std::panicking::begin_panic"
                .to_owned(),
            recent_logs: "INFO studio started".to_owned(),
        }
    }

    #[test]
    fn model_builds_expected_copy_and_non_closing_multi_click_actions() {
        let path = PathBuf::from(r"C:\Temp\crash-reports\crash-2026-12-30_02-30-00.txt");
        let model = CrashDialogModel::from_report(&sample_report(), Some(path.clone()), None);

        assert_eq!(model.title, "Teamy Transcriber Crashed");
        assert_eq!(
            model.main_instruction,
            "Oh no — Teamy Transcriber ran into a problem and had to close."
        );
        assert!(model.content.contains("index out of bounds"));
        assert!(model.content.contains("src/ui_egui/app.rs:120:9"));
        assert!(model.content.contains("0.1.0 (rev abc1234)"));
        assert!(model.content.contains(&path.display().to_string()));
        assert_eq!(model.buttons.len(), 3);

        for button in &model.buttons {
            assert!(
                !button.action.closes_dialog(),
                "{:?} must keep the dialog open so users can click multiple actions",
                button.action
            );
            assert_eq!(
                CrashDialogAction::from_button_id(button.action.button_id()),
                button.action
            );
        }
        assert!(CrashDialogAction::Close.closes_dialog());
        assert_eq!(
            CrashDialogAction::from_button_id(CrashDialogAction::CLOSE_ID),
            CrashDialogAction::Close
        );
        assert_eq!(
            CrashDialogAction::from_button_id(2),
            CrashDialogAction::Close
        );
    }

    #[test]
    fn model_omits_file_buttons_when_report_could_not_be_written() {
        let model = CrashDialogModel::from_report(&sample_report(), None, Some("disk full"));
        assert_eq!(model.buttons.len(), 0);
        assert!(model.content.contains("disk full"));
        assert!(model.fallback_message_box_text().contains("Oh no"));
    }
}
