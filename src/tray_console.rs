use crate::console_log_buffer::ConsoleLogBuffer;
use eyre::Context;
use std::io;
use std::io::Write;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows::Win32::Storage::FileSystem::CreateFileW;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::Storage::FileSystem::FILE_GENERIC_READ;
use windows::Win32::Storage::FileSystem::FILE_GENERIC_WRITE;
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
use windows::Win32::Storage::FileSystem::OPEN_EXISTING;
use windows::Win32::System::Console::ATTACH_PARENT_PROCESS;
use windows::Win32::System::Console::AllocConsole;
use windows::Win32::System::Console::AttachConsole;
use windows::Win32::System::Console::CONSOLE_MODE;
use windows::Win32::System::Console::ENABLE_VIRTUAL_TERMINAL_PROCESSING;
use windows::Win32::System::Console::FreeConsole;
use windows::Win32::System::Console::GetConsoleMode;
use windows::Win32::System::Console::GetConsoleProcessList;
use windows::Win32::System::Console::GetConsoleWindow;
use windows::Win32::System::Console::GetStdHandle;
use windows::Win32::System::Console::STD_ERROR_HANDLE;
use windows::Win32::System::Console::STD_INPUT_HANDLE;
use windows::Win32::System::Console::STD_OUTPUT_HANDLE;
use windows::Win32::System::Console::SetConsoleMode;
use windows::Win32::System::Console::SetConsoleTitleW;
use windows::Win32::System::Console::SetStdHandle;
use windows::Win32::UI::WindowsAndMessaging::EnableMenuItem;
use windows::Win32::UI::WindowsAndMessaging::GetSystemMenu;
use windows::Win32::UI::WindowsAndMessaging::MF_BYCOMMAND;
use windows::Win32::UI::WindowsAndMessaging::MF_GRAYED;
use windows::Win32::UI::WindowsAndMessaging::SC_CLOSE;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
use windows::Win32::UI::WindowsAndMessaging::ShowWindow;
use windows::core::Owned;
use windows::core::PCWSTR;
use windows::core::w;

/// Current console attachment state for the tray log viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConsoleMode {
    Detached,
    Inherited,
    Owned,
}

pub(crate) fn console_process_count() -> u32 {
    let mut pids = [0_u32; 4];
    // SAFETY: `pids` is a live writable slice for `GetConsoleProcessList`.
    unsafe { GetConsoleProcessList(&mut pids) }
}

/// Returns true when the current process shares its console with a parent process (e.g., terminal).
#[must_use]
pub(crate) fn is_inheriting_console() -> bool {
    console_process_count() > 1
}

/// Detach an Explorer-created standalone console window while unbinding standard
/// handles first so child process spawns do not inherit stale console handles
/// (which causes Win32 `CreateProcessW` to fail with `ERROR_NOT_SUPPORTED` / os error 50).
pub fn detach_standalone_console() {
    let mut processes = [0_u32; 2];
    // SAFETY: The slice is writable for two process IDs. If more processes
    // share the console, Windows returns the required length instead.
    let count = unsafe { GetConsoleProcessList(&mut processes) };
    if count == 1 && processes[0] == std::process::id() {
        unbind_std_handles();
        // SAFETY: This only detaches the current process from a console created solely for it.
        let _ = unsafe { FreeConsole() };
    }
}

/// Allocate a dedicated log console, rebind std streams, and replay buffered diagnostic logs.
pub(crate) fn show_owned_console(
    log_buffer: &ConsoleLogBuffer,
    mode: &mut ConsoleMode,
) -> eyre::Result<()> {
    if *mode == ConsoleMode::Owned {
        focus_console_window();
        return Ok(());
    }
    if *mode == ConsoleMode::Inherited || console_process_count() > 0 {
        unbind_std_handles();
        // SAFETY: Detaches any existing console before allocating a dedicated log console.
        unsafe { FreeConsole() }.wrap_err("failed to detach existing console")?;
    }
    // SAFETY: Allocates a dedicated Win32 console for live log inspection.
    unsafe { AllocConsole() }.wrap_err("failed to allocate log console")?;
    rebind_std_handles_to_console()?;
    configure_owned_console_window();
    let mut stdout = io::stdout();
    log_buffer
        .replay(&mut stdout)
        .wrap_err("failed to replay buffered logs")?;
    let _ = writeln!(
        stdout,
        "Tip: Use the Teamy Transcriber tray icon -> Hide logs to close this window without exiting."
    );
    let _ = stdout.flush();
    *mode = ConsoleMode::Owned;
    tracing::info!("Log console opened");
    Ok(())
}

/// Close the dedicated log console and optionally reattach to an inherited parent terminal.
pub(crate) fn hide_owned_console(
    inherited_available: bool,
    mode: &mut ConsoleMode,
) -> eyre::Result<()> {
    if *mode != ConsoleMode::Owned {
        return Ok(());
    }
    tracing::info!("Log console hidden");
    unbind_std_handles();
    // SAFETY: Closes only this process's dedicated log console.
    unsafe { FreeConsole() }.wrap_err("failed to detach log console")?;
    if inherited_available {
        // SAFETY: Reattaches to the parent terminal console when originally launched from one.
        if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok()
            && rebind_std_handles_to_console().is_ok()
        {
            *mode = ConsoleMode::Inherited;
            return Ok(());
        }
    }
    *mode = ConsoleMode::Detached;
    Ok(())
}

fn focus_console_window() {
    // SAFETY: Queries this process's current console window handle, if any.
    let console = unsafe { GetConsoleWindow() };
    if !console.0.is_null() {
        // SAFETY: Ensures our owned console window is visible.
        let _ = unsafe { ShowWindow(console, SW_SHOW) };
        // SAFETY: Brings our owned console window to the foreground.
        let _ = unsafe { SetForegroundWindow(console) };
    }
}

fn configure_owned_console_window() {
    // SAFETY: Static UTF-16 title string stays valid for the synchronous Win32 call.
    let _ = unsafe { SetConsoleTitleW(w!("Teamy Transcriber logs")) };
    // SAFETY: Queries this process's current stdout handle.
    if let Ok(stdout) = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }
        && is_valid_handle(stdout)
    {
        let mut console_mode = CONSOLE_MODE(0);
        // SAFETY: Queries console output mode on a valid console handle.
        if unsafe { GetConsoleMode(stdout, &raw mut console_mode) }.is_ok() {
            // SAFETY: Enables ANSI escape rendering on the newly allocated console.
            let _ = unsafe {
                SetConsoleMode(stdout, console_mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING)
            };
        }
    }
    // SAFETY: Queries our owned console window handle.
    let console = unsafe { GetConsoleWindow() };
    if !console.0.is_null() {
        // SAFETY: Retrieves the system menu of our owned console window.
        let sys_menu = unsafe { GetSystemMenu(console, false) };
        if !sys_menu.0.is_null() {
            // SAFETY: Disables the console close button so closing it cannot terminate active recordings.
            let _ = unsafe { EnableMenuItem(sys_menu, SC_CLOSE, MF_BYCOMMAND | MF_GRAYED) };
        }
        // SAFETY: Shows the newly allocated log console.
        let _ = unsafe { ShowWindow(console, SW_SHOW) };
        // SAFETY: Brings the newly allocated log console to the foreground.
        let _ = unsafe { SetForegroundWindow(console) };
    }
}

fn rebind_std_handles_to_console() -> eyre::Result<()> {
    // SAFETY: Queries current stdout handle before replacement.
    let prev_out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.unwrap_or_default();
    // SAFETY: Queries current stderr handle before replacement.
    let prev_err = unsafe { GetStdHandle(STD_ERROR_HANDLE) }.unwrap_or_default();
    // SAFETY: Queries current stdin handle before replacement.
    let prev_in = unsafe { GetStdHandle(STD_INPUT_HANDLE) }.unwrap_or_default();

    let conout = open_console_device(w!("CONOUT$"))?;
    // SAFETY: Installs live `CONOUT$` handle as stdout.
    if let Err(error) = unsafe { SetStdHandle(STD_OUTPUT_HANDLE, conout) } {
        close_if_valid(conout);
        return Err(error).wrap_err("failed to bind stdout to CONOUT$");
    }
    // SAFETY: Installs live `CONOUT$` handle as stderr.
    unsafe { SetStdHandle(STD_ERROR_HANDLE, conout) }
        .wrap_err("failed to bind stderr to CONOUT$")?;
    close_if_distinct(prev_out, conout);
    if prev_err != prev_out {
        close_if_distinct(prev_err, conout);
    }

    if let Ok(conin) = open_console_device(w!("CONIN$")) {
        // SAFETY: Installs live `CONIN$` handle as stdin.
        if unsafe { SetStdHandle(STD_INPUT_HANDLE, conin) }.is_ok() {
            close_if_distinct(prev_in, conin);
        } else {
            close_if_valid(conin);
        }
    }
    Ok(())
}

fn unbind_std_handles() {
    // SAFETY: Queries current stdout handle before clearing.
    let out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.unwrap_or_default();
    // SAFETY: Queries current stderr handle before clearing.
    let err = unsafe { GetStdHandle(STD_ERROR_HANDLE) }.unwrap_or_default();
    // SAFETY: Queries current stdin handle before clearing.
    let inp = unsafe { GetStdHandle(STD_INPUT_HANDLE) }.unwrap_or_default();

    // SAFETY: Clears stdout standard handle before detaching console.
    let _ = unsafe { SetStdHandle(STD_OUTPUT_HANDLE, HANDLE::default()) };
    // SAFETY: Clears stderr standard handle before detaching console.
    let _ = unsafe { SetStdHandle(STD_ERROR_HANDLE, HANDLE::default()) };
    // SAFETY: Clears stdin standard handle before detaching console.
    let _ = unsafe { SetStdHandle(STD_INPUT_HANDLE, HANDLE::default()) };

    close_if_valid(out);
    if err != out {
        close_if_valid(err);
    }
    if inp != out && inp != err {
        close_if_valid(inp);
    }
}

fn open_console_device(name: PCWSTR) -> eyre::Result<HANDLE> {
    // SAFETY: Static UTF-16 Win32 console device path stays live for synchronous `CreateFileW`.
    let handle = unsafe {
        CreateFileW(
            name,
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .wrap_err("failed to open Windows console device")?;
    eyre::ensure!(
        is_valid_handle(handle),
        "console device returned invalid handle"
    );
    Ok(handle)
}

fn is_valid_handle(handle: HANDLE) -> bool {
    !handle.is_invalid() && handle != INVALID_HANDLE_VALUE && !handle.0.is_null()
}

fn close_if_valid(handle: HANDLE) {
    if is_valid_handle(handle) {
        // SAFETY: Transfers ownership of a valid detached standard handle to `Owned` for immediate close.
        let _closed = unsafe { Owned::new(handle) };
    }
}

fn close_if_distinct(handle: HANDLE, replacement: HANDLE) {
    if handle != replacement {
        close_if_valid(handle);
    }
}
