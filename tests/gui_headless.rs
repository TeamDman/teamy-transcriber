use facet::Facet;
use std::process::Command;
use std::process::Output;

fn check(extra: &[&str]) -> Output {
    let exe = env!("CARGO_BIN_EXE_teamy-transcriber");
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW.0)
    };
    // An executable is not a directory. Opening settings, a cache or a
    // Studio lock beneath these roots would fail rather than touch real data.
    cmd.env("TEAMY_TRANSCRIBER_HOME_DIR", exe)
        .env("TEAMY_TRANSCRIBER_CACHE_DIR", exe)
        // Fail closed before either native launcher if flag routing regresses.
        .env("TEAMY_TRANSCRIBER_CUDA_DEVICE", "not-a-device")
        .args(["--output-format", "json", "gui", "--headless"])
        .args(extra)
        .output()
        .expect("run virtual Studio")
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "deserializes headless check report containing independent boolean invariants"
)]
#[derive(Facet)]
struct Report {
    display: String,
    view: String,
    frames: u32,
    words_visible: bool,
    ipa_before_toggle: bool,
    ipa_after_toggle: bool,
    documents: usize,
    original_preserved: bool,
    sharing_armed: bool,
    pending_batches: usize,
}

#[test]
fn virtual_studio_exercises_live_and_keeps_sharing_disabled() {
    let first = check(&[]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let report: Report = facet_json::from_slice(&first.stdout).expect("semantic Studio result");
    assert_eq!(report.display, "headless");
    assert_eq!(report.view, "live");
    assert!((1..=24).contains(&report.frames));
    assert!(report.words_visible && report.ipa_before_toggle && !report.ipa_after_toggle);
    assert_eq!(report.documents, 2);
    assert!(report.original_preserved);
    assert!(!report.sharing_armed);
    assert_eq!(report.pending_batches, 0);
    let second = check(&["--no-capture"]);
    assert!(second.status.success());
    assert_eq!(first.stdout, second.stdout);
}

#[test]
fn headless_rejects_the_native_vulkan_backend() {
    let invalid = check(&["--legacy-vulkan"]);
    assert!(!invalid.status.success());
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("--headless requires the egui Studio")
    );
}
