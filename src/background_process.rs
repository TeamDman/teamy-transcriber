//! Noninteractive tools whose output Studio consumes, including during hotkey startup.
use std::ffi::OsStr;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::process::Stdio;
#[cfg(windows)]
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

/// Piping stdout/stderr alone still lets Windows open a terminal for a console
/// child of a detached Studio. Keep the flag local to these captured tools so
/// the Transcriber CLI and the tray's explicit log console work as usual.
pub(crate) fn captured_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW.0);
    command
}

#[cfg(all(windows, test))]
#[test]
fn captured_child_has_no_visible_console_and_keeps_both_pipes() -> std::io::Result<()> {
    use std::env;
    use std::io::Write;
    use std::io::stderr;
    use std::io::stdout;
    use windows::Win32::System::Console::GetConsoleProcessList;
    use windows::Win32::System::Console::GetConsoleWindow;
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;

    const ROLE: &str = "TEAMY_TRANSCRIBER_TEST_CONSOLE_CHILD";
    if env::var_os(ROLE).is_some() {
        let mut processes = [0; 2];
        // SAFETY: Queries this child's own console without showing a window.
        let hwnd = unsafe { GetConsoleWindow() };
        // SAFETY: IsWindowVisible only queries the handle returned above.
        assert!(hwnd.is_invalid() || !unsafe { IsWindowVisible(hwnd) }.as_bool());
        // SAFETY: The call receives a writable slice for this console's process IDs.
        let count = unsafe { GetConsoleProcessList(&mut processes) };
        assert!(count <= 1, "unexpectedly shared a console with the caller");
        writeln!(stdout(), "synthetic stdout")?;
        writeln!(stderr(), "synthetic stderr")?;
        return Ok(());
    }

    let child = captured_command(env::current_exe()?)
        .env(ROLE, "1")
        .args([
            "--exact",
            "background_process::captured_child_has_no_visible_console_and_keeps_both_pipes",
            "--nocapture",
        ])
        .output()?;
    let stderr = String::from_utf8_lossy(&child.stderr);
    assert!(child.status.success(), "{stderr}");
    assert!(String::from_utf8_lossy(&child.stdout).contains("synthetic stdout"));
    assert!(stderr.contains("synthetic stderr"));
    Ok(())
}
