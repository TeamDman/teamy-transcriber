//! End-to-end CLI tests verifying `--shape`, `shape list`, and `shape show`
//! print cleanly to stdout, exit 0, and never launch Studio, touch the daemon,
//! or require CUDA/GPU access.

use std::process::Command;
use std::process::Output;
use teamy_transcriber::paths::APP_CACHE_ENV_VAR;
use teamy_transcriber::paths::APP_HOME_ENV_VAR;

fn run_shape_cli(args: &[&str]) -> Output {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teamy-transcriber"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW.0)
    };
    cmd.env(APP_HOME_ENV_VAR, temp.path().join("home"))
        .env(APP_CACHE_ENV_VAR, temp.path().join("cache"))
        .env("TEAMY_TRANSCRIBER_CUDA_DEVICE", "not-a-device")
        .args(args)
        .output()
        .expect("failed to execute teamy-transcriber")
}

#[test]
fn command_shape_flag_prints_output_shape_and_exits_zero_without_gpu_or_daemon() {
    for (args, expected) in [
        (&["status", "--shape"][..], "StatusReport (struct)"),
        (&["transcribe", "--shape"][..], "TranscribeOutput (struct)"),
        (&["doctor", "--shape=1"][..], "DoctorReport (struct)"),
        (&["recording", "list", "--shape"][..], "RecordingListEntry"),
        (&["--shape"][..], "is a command group"),
    ] {
        let output = run_shape_cli(args);
        assert!(
            output.status.success(),
            "{args:?} failed: status={:?}, stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
        let stderr = String::from_utf8(output.stderr).expect("UTF-8 stderr");
        assert!(stdout.contains(expected), "{args:?} stdout:\n{stdout}");
        assert_eq!(stderr, "", "{args:?} unexpected stderr");
    }
}

#[test]
fn shape_list_and_shape_show_print_domain_shapes_and_exit_zero() {
    let list_output = run_shape_cli(&["shape", "list"]);
    assert!(
        list_output.status.success(),
        "shape list failed: status={:?}, stderr={}",
        list_output.status.code(),
        String::from_utf8_lossy(&list_output.stderr)
    );
    let list_stdout = String::from_utf8(list_output.stdout).expect("UTF-8 stdout");
    let list_stderr = String::from_utf8(list_output.stderr).expect("UTF-8 stderr");
    assert!(
        list_stdout.contains("StatusReport (struct)"),
        "{list_stdout}"
    );
    assert!(
        list_stdout.contains("TranscribeOutput (struct)"),
        "{list_stdout}"
    );
    assert!(list_stdout.contains("Recording (struct)"), "{list_stdout}");
    assert_eq!(list_stderr, "", "unexpected stderr");

    let show_output = run_shape_cli(&["shape", "show", "TranscribeOutput", "--depth", "2"]);
    assert!(
        show_output.status.success(),
        "shape show failed: status={:?}, stderr={}",
        show_output.status.code(),
        String::from_utf8_lossy(&show_output.stderr)
    );
    let show_stdout = String::from_utf8(show_output.stdout).expect("UTF-8 stdout");
    let show_stderr = String::from_utf8(show_output.stderr).expect("UTF-8 stderr");
    assert!(
        show_stdout.contains("TranscribeOutput (struct)"),
        "{show_stdout}"
    );
    assert!(
        show_stdout.contains("TranscribeFileOutput (struct)"),
        "{show_stdout}"
    );
    assert!(
        show_stdout.contains("TranscribeSegment (struct)"),
        "{show_stdout}"
    );
    assert_eq!(show_stderr, "", "unexpected stderr");
}

#[test]
fn shape_show_unknown_name_exits_nonzero_with_clean_diagnostic() {
    let output = run_shape_cli(&["shape", "show", "StatusReprot"]);
    assert!(
        !output.status.success(),
        "unknown shape should exit non-zero"
    );
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 stderr");
    assert!(stderr.contains("StatusReport"), "{stderr}");
    assert!(stderr.contains("shape list"), "{stderr}");
}
