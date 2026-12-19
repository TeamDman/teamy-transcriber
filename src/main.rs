fn main() -> eyre::Result<()> {
    #[cfg(windows)]
    if std::env::args_os().nth(1).is_none() {
        detach_standalone_studio_console();
    }
    teamy_transcriber::main()
}

#[cfg(windows)]
fn detach_standalone_studio_console() {
    use windows::Win32::System::Console::FreeConsole;
    use windows::Win32::System::Console::GetConsoleProcessList;

    let mut processes = [0; 2];
    // SAFETY: The slice is writable for two process IDs. If more processes
    // share the console, Windows returns the required length instead.
    let count = unsafe { GetConsoleProcessList(&mut processes) };
    if count == 1 && processes[0] == std::process::id() {
        // SAFETY: This only detaches the current process. Studio does not
        // need an Explorer-created console, but keeps a shared terminal.
        let _ = unsafe { FreeConsole() };
    }
}
