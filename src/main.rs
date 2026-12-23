fn main() -> eyre::Result<()> {
    #[cfg(windows)]
    if std::env::args_os().nth(1).is_none() {
        teamy_transcriber::detach_standalone_console();
    }
    teamy_transcriber::main()
}
