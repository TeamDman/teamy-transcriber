//! Minecraft-style structured UTF-8 crash report formatting and collision-safe persistence.

use super::crash_console_mode::CrashConsoleMode;
use super::crash_kind::CrashKind;
use super::format_uptime;
use super::strip_ansi;
use chrono::DateTime;
use chrono::Local;
use chrono::SecondsFormat;
use chrono::Utc;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io;
use std::io::ErrorKind;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

const MAX_COLLISION_ATTEMPTS: u32 = 999;

/// Complete structured snapshot of an unhandled crash ready to render and save to disk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CrashReport {
    pub app_name: String,
    pub version: String,
    pub occurred_at_utc: DateTime<Utc>,
    pub occurred_at_local: DateTime<Local>,
    pub uptime: Duration,
    pub pid: u32,
    pub os: String,
    pub arch: String,
    pub command: String,
    pub console_mode: CrashConsoleMode,
    pub thread_name: String,
    pub thread_id: String,
    pub kind: CrashKind,
    pub backtrace: String,
    pub recent_logs: String,
}

impl CrashReport {
    /// Render the crash report in a plain-text, Minecraft-inspired layout with ANSI stripped.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(4_096);
        let local_human = self.occurred_at_local.format("%Y-%m-%d %H:%M:%S %Z");
        let local_rfc3339 = self
            .occurred_at_local
            .to_rfc3339_opts(SecondsFormat::Secs, false);
        let utc_rfc3339 = self
            .occurred_at_utc
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        let uptime_text = format_uptime(self.uptime);

        let _ = writeln!(out, "---- {} Crash Report ----", self.app_name);
        let _ = writeln!(
            out,
            "// Something unexpected happened and {} had to close.",
            self.app_name
        );
        let _ = writeln!(out);
        let _ = writeln!(out, "App: {}", self.app_name);
        let _ = writeln!(out, "Version: {}", self.version);
        let _ = writeln!(out, "Time (Local): {local_human} ({local_rfc3339})");
        let _ = writeln!(out, "Time (UTC): {utc_rfc3339}");
        let _ = writeln!(out, "Uptime: {uptime_text}");
        let _ = writeln!(out, "Process ID: {}", self.pid);
        let _ = writeln!(out, "OS / Arch: {} / {}", self.os, self.arch);
        let _ = writeln!(out, "Command / Mode: {}", self.command);
        let _ = writeln!(out, "Console Mode: {}", self.console_mode.label());
        let _ = writeln!(
            out,
            "Crashing Thread: {} ({})",
            self.thread_name, self.thread_id
        );
        let _ = writeln!(out, "Crash Kind: {}", self.kind.label());
        let _ = writeln!(out);

        let _ = writeln!(out, "-- Summary --");
        match &self.kind {
            CrashKind::Panic { location, message } => {
                let clean_message = strip_ansi(message);
                if clean_message.trim().is_empty() {
                    let _ = writeln!(out, "(no panic message)");
                } else {
                    let _ = writeln!(out, "{clean_message}");
                }
                if let Some(location) = location {
                    let _ = writeln!(out, "Location: {location}");
                }
            }
            CrashKind::FatalError {
                summary,
                debug_chain,
            } => {
                let clean_summary = strip_ansi(summary);
                let _ = writeln!(out, "{clean_summary}");
                let clean_chain = strip_ansi(debug_chain);
                if !clean_chain.trim().is_empty() {
                    let _ = writeln!(out);
                    let _ = writeln!(out, "-- Error Chain --");
                    let _ = writeln!(out, "{}", clean_chain.trim_end());
                }
            }
        }
        let _ = writeln!(out);

        let _ = writeln!(out, "-- Backtrace --");
        let clean_backtrace = strip_ansi(&self.backtrace);
        if clean_backtrace.trim().is_empty() {
            let _ = writeln!(out, "(backtrace unavailable)");
        } else {
            let _ = writeln!(out, "{}", clean_backtrace.trim_end());
        }
        let _ = writeln!(out);

        let _ = writeln!(out, "-- Recent Logs --");
        let clean_logs = strip_ansi(&self.recent_logs);
        if clean_logs.trim().is_empty() {
            let _ = writeln!(out, "(no log records captured)");
        } else {
            let _ = writeln!(out, "{}", clean_logs.trim_end());
        }

        out
    }

    /// Preferred filename stem (`crash-YYYY-MM-DD_HH-MM-SS`) in local time.
    #[must_use]
    pub fn filename_stem(&self) -> String {
        format!(
            "crash-{}",
            self.occurred_at_local.format("%Y-%m-%d_%H-%M-%S")
        )
    }

    /// Persist this report atomically inside `dir`, disambiguating filename collisions
    /// with `-pid<PID>` and an incrementing suffix when multiple crashes occur in the same second.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if `dir` cannot be created or the report file cannot be created and written.
    pub fn write_to_dir(&self, dir: &Path) -> io::Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        let stem = self.filename_stem();
        let body = self.render();

        let primary = dir.join(format!("{stem}.txt"));
        match write_new_file(&primary, body.as_bytes()) {
            Ok(()) => return Ok(primary),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }

        let with_pid = dir.join(format!("{stem}-pid{}.txt", self.pid));
        match write_new_file(&with_pid, body.as_bytes()) {
            Ok(()) => return Ok(with_pid),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }

        for suffix in 1..=MAX_COLLISION_ATTEMPTS {
            let candidate = dir.join(format!("{stem}-pid{}-{suffix}.txt", self.pid));
            match write_new_file(&candidate, body.as_bytes()) {
                Ok(()) => return Ok(candidate),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }

        Err(io::Error::new(
            ErrorKind::AlreadyExists,
            format!("exhausted crash report filenames under {}", dir.display()),
        ))
    }
}

fn write_new_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn fixture_report(kind: CrashKind) -> CrashReport {
        let utc = Utc
            .with_ymd_and_hms(2026, 12, 30, 7, 30, 15)
            .single()
            .expect("fixed test UTC timestamp is valid");
        CrashReport {
            app_name: "Teamy Transcriber".to_owned(),
            version:
                "0.1.0 (repo test, branch feature/ctmp, rev deadbee, worktree clean, built now)"
                    .to_owned(),
            occurred_at_utc: utc,
            occurred_at_local: utc.with_timezone(&Local),
            uptime: Duration::from_millis(3_723_450),
            pid: 9001,
            os: "windows".to_owned(),
            arch: "x86_64".to_owned(),
            command: "gui".to_owned(),
            console_mode: CrashConsoleMode::Detached,
            thread_name: "main".to_owned(),
            thread_id: "ThreadId(1)".to_owned(),
            kind,
            backtrace: "\x1b[33m   0: teamy_transcriber::demo\x1b[0m\n   1: main".to_owned(),
            recent_logs: "\x1b[32mINFO\x1b[0m studio initialized\n\x1b[31mERROR\x1b[0m boom"
                .to_owned(),
        }
    }

    #[test]
    fn renders_minecraft_style_panic_report_and_strips_ansi() {
        let report = fixture_report(CrashKind::Panic {
            location: Some("src/ui_egui/app.rs:42:5".to_owned()),
            message: "\x1b[1mexploded\x1b[0m".to_owned(),
        });
        let rendered = report.render();

        assert!(rendered.starts_with("---- Teamy Transcriber Crash Report ----\n"));
        assert!(rendered.contains("App: Teamy Transcriber\n"));
        assert!(rendered.contains("Uptime: 1h 02m 03.4s\n"));
        assert!(rendered.contains("Process ID: 9001\n"));
        assert!(rendered.contains("OS / Arch: windows / x86_64\n"));
        assert!(rendered.contains("Command / Mode: gui\n"));
        assert!(rendered.contains("Console Mode: detached\n"));
        assert!(rendered.contains("Crashing Thread: main (ThreadId(1))\n"));
        assert!(rendered.contains("Crash Kind: Unhandled panic\n"));
        assert!(rendered.contains("-- Summary --\nexploded\nLocation: src/ui_egui/app.rs:42:5\n"));
        assert!(rendered.contains("-- Backtrace --\n   0: teamy_transcriber::demo\n"));
        assert!(rendered.contains("-- Recent Logs --\nINFO studio initialized\nERROR boom\n"));
        assert!(!rendered.contains('\x1b'));
    }

    #[test]
    fn renders_fatal_error_report_with_error_chain() {
        let report = fixture_report(CrashKind::FatalError {
            summary: "eframe failed to initialize".to_owned(),
            debug_chain: "\x1b[31mError:\x1b[0m\n   0: eframe failed\n   1: OpenGL context lost"
                .to_owned(),
        });
        let rendered = report.render();

        assert!(rendered.contains("Crash Kind: Fatal error returned from main\n"));
        assert!(rendered.contains("-- Summary --\neframe failed to initialize\n"));
        assert!(rendered.contains("-- Error Chain --\nError:\n   0: eframe failed"));
        assert!(!rendered.contains('\x1b'));
    }

    #[test]
    fn write_to_dir_disambiguates_same_second_collisions() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("crash-report-test-{}", uuid::Uuid::new_v4()));
        let report = fixture_report(CrashKind::Panic {
            location: None,
            message: "collision test".to_owned(),
        });

        let first = report.write_to_dir(&dir)?;
        let second = report.write_to_dir(&dir)?;
        let third = report.write_to_dir(&dir)?;

        assert_ne!(first, second);
        assert_ne!(second, third);
        assert_ne!(first, third);
        assert!(first.is_file());
        assert!(second.is_file());
        assert!(third.is_file());

        let second_name = second.file_name().unwrap().to_string_lossy();
        assert!(second_name.contains("-pid9001.txt"), "{second_name}");
        let third_name = third.file_name().unwrap().to_string_lossy();
        assert!(third_name.contains("-pid9001-1.txt"), "{third_name}");

        let saved = std::fs::read_to_string(&first)?;
        assert!(saved.contains("collision test"));

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
