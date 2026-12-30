use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(windows)]
    if std::env::args_os().nth(1).is_none() {
        teamy_transcriber::detach_standalone_console();
    }
    teamy_transcriber::run_cli_entrypoint()
}
