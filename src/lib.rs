#![deny(clippy::disallowed_methods)]
#![deny(clippy::disallowed_macros)]

mod background_process;
pub mod capture;
pub mod cli;
mod composition;
pub mod console_log_buffer;
pub mod crash_report;
#[cfg(feature = "ctmp-provider")]
mod ctmp_provider;
pub mod daemon;
pub mod domain;
#[cfg(feature = "dot")]
mod dot_bridge;
#[cfg(feature = "dot")]
mod dot_message;
#[cfg(feature = "dot")]
mod dot_share_request;
mod elapsed_duration;
pub mod gui;
mod history;
pub mod live_microphone;
pub mod logging_init;
pub mod media;
pub mod microphone_chunk_milliseconds;
pub mod native_whisper;
pub mod paths;
pub mod presentation;
mod recording_cleanup;
pub mod recording_control;
mod shared_log_file;
pub mod storage;
pub mod transcript;
pub mod transcript_batcher;
pub mod transcription;
#[cfg(windows)]
pub(crate) mod tray_console;
#[cfg(windows)]
pub use tray_console::detach_standalone_console;
pub mod ui_egui;
pub mod verify;
#[cfg(windows)]
mod windows_startup;
pub mod workflow;

use crate::cli::Cli;
use crate::cli::Command;
use crate::cli::daemon::DaemonCommand;
use crate::cli::microphone::MicrophoneCommand;
use crate::cli::output::OutputFormat;
use crate::cli::playback::PlaybackCommand;
use crate::cli::transcript::TranscriptCommand;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use chrono::DateTime;
use chrono::Local;
use chrono::Utc;
use std::ffi::OsString;
use std::process::ExitCode;
use std::time::Instant;
use teamy_cancellation::CtrlCHandler;

/// Version string combining package version, git repository metadata, and build time.
fn version() -> String {
    let built_at = option_env!("BUILD_TIMESTAMP_UNIX")
        .and_then(|value| value.parse::<i64>().ok())
        .and_then(|timestamp| DateTime::<Utc>::from_timestamp(timestamp, 0))
        .map_or_else(
            || "unknown build time".to_string(),
            |timestamp| {
                timestamp
                    .with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M:%S %Z")
                    .to_string()
            },
        );

    format!(
        "{} (repo {}, branch {}, rev {}, worktree {}, built {})",
        env!("CARGO_PKG_VERSION"),
        env!("GIT_REPOSITORY_URL"),
        env!("GIT_BRANCH"),
        env!("GIT_REVISION"),
        env!("GIT_WORKTREE_STATUS"),
        built_at,
    )
}

/// Binary entrypoint wrapper that writes crash reports and displays the native
/// crash dialog in detached GUI mode when [`main`] returns a fatal error.
pub fn run_cli_entrypoint() -> ExitCode {
    match main() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            crash_report::handle_main_error(&error);
            ExitCode::FAILURE
        }
    }
}

/// Entrypoint for the program.
///
/// # Errors
///
/// This function will return an error if `color_eyre` installation, CLI parsing, logging initialization, command execution, or command output rendering fails.
///
/// # Panics
///
/// Panics if the CLI schema is invalid (should never happen with correct code).
pub fn main() -> eyre::Result<()> {
    #[cfg(feature = "ctmp-provider")]
    if let Some(flag) = std::env::args_os()
        .nth(1)
        .and_then(|value| value.into_string().ok())
        && matches!(
            flag.as_str(),
            "--ctmp-export" | "--ctmp-serve" | "--ctmp-call"
        )
    {
        return crate::ctmp_provider::run(&flag);
    }

    let version = version();
    let launched_as_bare_gui = std::env::args_os().nth(1).is_none();
    crash_report::init_process_context(version.clone(), launched_as_bare_gui);

    // Install color_eyre for better error reports, then wrap its panic hook so
    // panics always write a structured crash report and present the crash dialog
    // when running in detached interactive GUI mode.
    color_eyre::install()?;
    crash_report::install_panic_hook();
    let cancellation_token = CtrlCHandler::default().install()?;

    #[cfg(windows)]
    {
        // Enable ANSI support on Windows
        // This fails in a pipe scenario, so we ignore the error
        let _ = windows_startup::enable_ansi_support();

        // Warn if UTF-8 is not enabled on Windows
        #[cfg(windows)]
        windows_startup::warn_if_utf8_not_enabled();
    };

    // Parse command line arguments using figue
    // unwrap() is figue's intended CLI entry behavior:
    // it exits with proper codes for --help/--version/completions/parse-errors.
    let command_line_arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let app_home = AppHome::resolve()?;
    crash_report::set_crash_reports_dir(app_home.file_path("crash-reports"));
    let cache_home = CacheHome::resolve()?;

    let cli: Cli = figue::Driver::new(
        figue::builder::<Cli>()
            .expect("schema should be valid")
            .cli(move |cli| cli.args_os(command_line_arguments).strict())
            .help(move |help| {
                help.version(version)
                    .include_implementation_source_file(true)
                    .include_implementation_github_url(
                        "TeamDman/teamy-transcriber",
                        env!("GIT_REVISION"),
                    )
            })
            .build(),
    )
    .run()
    .unwrap();

    let command_name = cli.command.as_ref().map_or(Ok("gui"), Command::name)?;
    let is_interactive_gui = match cli.command.as_ref() {
        None => true,
        Some(Command::Gui(gui)) => !gui.headless,
        Some(_) => false,
    };
    let is_daemon_start = matches!(
        cli.command.as_ref(),
        Some(Command::Daemon(daemon)) if matches!(daemon.command, DaemonCommand::Start(_))
    );
    crash_report::set_command_context(
        command_name,
        is_interactive_gui,
        is_interactive_gui || is_daemon_start,
    );

    // For live transcription cancellation stops the producers; the
    // consumer must finish queued audio and return success after draining.
    let drains_capture = matches!(cli.command.as_ref(), Some(Command::Listen(_)))
        || matches!(cli.command.as_ref(), Some(Command::Microphone(args))
    if matches!(&args.command, MicrophoneCommand::Transcribe(_)))
        || matches!(cli.command.as_ref(), Some(Command::Playback(args))
    if matches!(&args.command, PlaybackCommand::Transcribe(_)))
        || matches!(cli.command.as_ref(), Some(Command::Transcript(args))
    if matches!(&args.command, TranscriptCommand::Live(_)));
    if drains_capture
        && cli
            .global_args
            .output_format
            .is_some_and(|format| format != OutputFormat::Text)
    {
        eyre::bail!("live transcription emits plain text; use --output-format text");
    }

    let _stop_after_duration_thread = cli
        .global_args
        .stop_after
        .start_stop_after_duration_thread(cancellation_token.clone())?;

    // Initialize logging
    logging_init::init_logging(&cli.global_args, cancellation_token.clone())?;

    tracing::debug!(command = command_name, "Dispatching command");
    let result = cancellation_token.with_scope(|cancellation| -> eyre::Result<()> {
        let _span = tracing::info_span!("command", command = command_name).entered();
        let requested_output_format = cli.global_args.output_format;
        let started = Instant::now();
        let output = cli.invoke(&app_home, &cache_home, &cancellation)?;
        let threshold = output.elapsed_duration_warn_threshold;
        let emitted = output.emit(requested_output_format, &cancellation);
        elapsed_duration::warn_if_exceeded(command_name, started.elapsed(), threshold);
        emitted?;
        if !drains_capture {
            cancellation.bail_if_cancelled()?;
        }
        Ok(())
    });
    tracing::debug!(
        command = command_name,
        success = result.is_ok(),
        "Command finished"
    );
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::gui::GuiArgs;

    #[test]
    fn no_command_arguments_open_the_gui() {
        let cli: Cli = figue::from_slice(&[]).into_result().unwrap().value;
        assert!(cli.command.is_none());
    }

    #[test]
    fn gui_subcommand_parses_with_capture_disabled() {
        let cli: Cli = figue::from_slice(&["gui", "--no-capture"])
            .into_result()
            .unwrap()
            .value;
        assert!(matches!(
            cli.command,
            Some(Command::Gui(GuiArgs {
                legacy_vulkan: false,
                no_capture: true,
                headless: false,
                screenshots: None,
                preview_theme: None,
            }))
        ));
    }

    #[test]
    fn gui_subcommand_parses_with_and_without_the_legacy_flag() {
        let cli: Cli = figue::from_slice(&["gui"]).into_result().unwrap().value;
        assert_eq!(
            cli.command,
            Some(Command::Gui(GuiArgs {
                legacy_vulkan: false,
                no_capture: false,
                headless: false,
                screenshots: None,
                preview_theme: None,
            }))
        );
        let cli: Cli = figue::from_slice(&["gui", "--legacy-vulkan"])
            .into_result()
            .unwrap()
            .value;
        assert_eq!(
            cli.command,
            Some(Command::Gui(GuiArgs {
                legacy_vulkan: true,
                no_capture: false,
                headless: false,
                screenshots: None,
                preview_theme: None,
            }))
        );
    }

    #[test]
    fn explicit_subcommands_still_parse() {
        let cli: Cli = figue::from_slice(&["doctor"]).into_result().unwrap().value;
        assert!(matches!(cli.command, Some(Command::Doctor(_))));
    }
}
pub(crate) mod phone_runtime;
