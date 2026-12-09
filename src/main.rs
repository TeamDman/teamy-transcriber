#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> eyre::Result<()> {
    #[cfg(windows)]
    if std::env::args_os().nth(1).is_some() {
        attach_parent_console();
    }

    teamy_transcriber::main()
}

#[cfg(windows)]
fn attach_parent_console() {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::System::Console::ATTACH_PARENT_PROCESS;
    use windows::Win32::System::Console::AttachConsole;
    use windows::Win32::System::Console::GetStdHandle;
    use windows::Win32::System::Console::STD_ERROR_HANDLE;
    use windows::Win32::System::Console::STD_INPUT_HANDLE;
    use windows::Win32::System::Console::STD_OUTPUT_HANDLE;
    use windows::Win32::System::Console::SetStdHandle;

    let is_valid = |handle: HANDLE| !handle.0.is_null() && handle != INVALID_HANDLE_VALUE;

    let saved_handles = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|kind| {
        // SAFETY: Querying process standard handles is always safe.
        let handle = unsafe { GetStdHandle(kind) }.unwrap_or(INVALID_HANDLE_VALUE);
        (kind, handle)
    });

    if saved_handles.iter().all(|&(_, handle)| is_valid(handle)) {
        return;
    }

    // SAFETY: Attaching to the parent process console when launched from a terminal
    // restores interactive CLI stdio for a GUI-subsystem Windows executable.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok() {
        // Restore any pipes or file redirects that were already inherited.
        for (kind, handle) in saved_handles {
            if is_valid(handle) {
                // SAFETY: `handle` was returned as a valid inherited standard handle above.
                let _ = unsafe { SetStdHandle(kind, handle) };
            }
        }
    }
}
