use std::process::Command;

#[test]
fn built_binary_loads_manifest_cleanly_for_version_and_help_without_crash_reports() {
    let root = std::env::temp_dir().join(format!("crash-manifest-cli-{}", uuid::Uuid::new_v4()));
    let app_dir = root.join("app");
    let cache_dir = root.join("cache");

    for flag in ["--version", "--help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_teamy-transcriber"))
            .arg(flag)
            .env("TEAMY_TRANSCRIBER_HOME_DIR", &app_dir)
            .env("TEAMY_TRANSCRIBER_CACHE_DIR", &cache_dir)
            .env(
                teamy_transcriber::crash_report::NO_CRASH_DIALOG_ENV_VAR,
                "1",
            )
            .output()
            .expect("teamy-transcriber binary should launch cleanly with embedded manifest");
        assert!(
            output.status.success(),
            "flag {flag} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    assert!(!app_dir.join("crash-reports").exists());
}
