//! Black-box CLI regression using a temporary app home and a synthetic Studio
//! owner. No native window, physical device, external launch or delivery lane.
use eyre::Result;
use std::fs;
use std::io::Write;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use std::sync::Arc;
use teamy_cancellation::CancellationToken;
use teamy_transcriber::daemon::AudioChunkPublisher;
use teamy_transcriber::daemon::ComposerCommand;
use teamy_transcriber::daemon::ComposerStatus;
use teamy_transcriber::daemon::DaemonHost;
use teamy_transcriber::daemon::MicCaptureDriver;
use teamy_transcriber::daemon::MicDeviceKey;
use teamy_transcriber::daemon::StudioWindowCommand;
use teamy_transcriber::daemon::StudioWindowReply;
use teamy_transcriber::paths::APP_CACHE_ENV_VAR;
use teamy_transcriber::paths::APP_HOME_ENV_VAR;
use teamy_transcriber::paths::AppHome;
use teamy_transcriber::paths::CacheHome;
use teamy_transcriber::ui_egui::nav::PageKind;
use teamy_transcriber::ui_egui::session::SessionSettings;
use teamy_transcriber::ui_egui::session::StudioData;
use teamy_transcriber::ui_egui::studio_settings::StudioSettings;
use teamy_transcriber::ui_egui::transcript_directory::TranscriptDirectory;

struct NoCapture;

impl MicCaptureDriver for NoCapture {
    fn start_capture(
        &self,
        _: MicDeviceKey,
        _: CancellationToken,
        _: AudioChunkPublisher,
    ) -> Result<std::thread::JoinHandle<()>> {
        panic!("Composer must never start capture")
    }
}

fn run(home: &AppHome, args: &[&str], stdin: &str) -> Result<Output> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teamy-transcriber"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW.0)
    };
    let mut child = cmd
        .env(APP_HOME_ENV_VAR, home.as_ref())
        .env(APP_CACHE_ENV_VAR, home.join("cache"))
        .env("TEAMY_TRANSCRIBER_CUDA_DEVICE", "not-a-device")
        .args(["--output-format", "json"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(stdin.as_bytes())?;
    Ok(child.wait_with_output()?)
}

fn ok(home: &AppHome, args: &[&str], input: &str) -> Result<String> {
    let output = run(home, args, input)?;
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    if !input.is_empty() {
        assert!(!text.contains(input));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(input));
    }
    Ok(text)
}

#[test]
fn history_cli_inspects_only_the_configured_pairs_and_requires_explicit_text() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = AppHome(temp.path().join("home"));
    let dir = temp.path().join("configured");
    fs::create_dir(&dir)?;
    home.ensure_dir()?;
    let settings = StudioSettings {
        transcript_directory: TranscriptDirectory::Custom(dir.clone()),
        ..Default::default()
    };
    settings.save(&home)?;
    fs::write(dir.join("sample.plain.txt"), "synthetic speech")?;
    fs::write(
        dir.join("sample.detailed.ndjson"),
        "{\"event\":\"session_end\",\"timestamp\":\"2026-12-23T12:00:00Z\"}\n",
    )?;
    fs::write(dir.join("legacy.txt"), "synthetic legacy")?;
    fs::write(temp.path().join("unrelated.txt"), "out of scope")?;
    let list = ok(&home, &["history", "list"], "")?;
    assert!(
        list.contains("sample.plain.txt")
            && list.contains("sample.detailed.ndjson")
            && list.contains("legacy.txt")
    );
    assert!(!list.contains("synthetic") && !list.contains("unrelated.txt"));
    let meta = ok(&home, &["history", "select", "sample"], "")?;
    assert!(!meta.contains("synthetic speech"));
    assert!(
        ok(&home, &["history", "select", "sample", "--text"], "")?.contains("synthetic speech")
    );
    assert!(
        ok(
            &home,
            &["history", "reveal", "sample", "--detailed", "--path-only"],
            ""
        )?
        .contains("sample.detailed.ndjson")
    );
    assert!(
        !run(
            &home,
            &["history", "select", "../unrelated.txt", "--text"],
            ""
        )?
        .status
        .success()
    );
    assert!(!run(&home, &["composer", "status"], "")?.status.success());
    Ok(())
}

fn exercise_edits(home: &AppHome) -> Result<ComposerStatus> {
    let status: ComposerStatus =
        facet_json::from_str(&ok(home, &["composer", "status", "--hwnd", "777"], "")?)?;
    assert_eq!(status.revision, 0);
    let id = status.document.to_string();
    let append = [
        "composer",
        "append",
        "--document",
        &id,
        "--revision",
        "0",
        "--hwnd",
        "777",
    ];
    let first: ComposerStatus = facet_json::from_str(&ok(home, &append, "synthetic typed note")?)?;
    assert_eq!(first.revision, 1);
    assert!(!run(home, &append, "duplicate")?.status.success());
    let edited: ComposerStatus = facet_json::from_str(&ok(
        home,
        &["composer", "edit", "--document", &id, "--revision", "1"],
        "edited β",
    )?)?;
    assert_eq!(edited.revision, 2);
    let status: ComposerStatus = facet_json::from_str(&ok(
        home,
        &["composer", "append", "--document", &id, "--revision", "2"],
        "https://example.invalid",
    )?)?;
    Ok(status)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_cli_round_trip_is_revision_checked_and_survives_owner_restart() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = AppHome(temp.path().join("home"));
    let host = DaemonHost::start_with_driver(
        home.clone(),
        CacheHome(home.join("cache")),
        15,
        CancellationToken::new(),
        Arc::new(NoCapture),
    )
    .await?;
    let (registration, mut requests) = host
        .window_hub()
        .register_in_process(Some(777), Arc::new(|| {}));
    let fixture_home = home.clone();
    let owner = tokio::spawn(async move {
        let mut studio = StudioData::default();
        let mut edits = 0;
        while let Some(request) = requests.recv().await {
            let response = match request.command {
                StudioWindowCommand::Compose { command } => {
                    if !matches!(command, ComposerCommand::Status) {
                        edits += 1;
                    }
                    match studio.handle_composer(
                        &fixture_home,
                        &SessionSettings::default(),
                        command,
                    ) {
                        Ok(status) => StudioWindowReply::Composer { status },
                        Err(message) => StudioWindowReply::Error { message },
                    }
                }
                StudioWindowCommand::SelectPage {
                    page: page @ (PageKind::History | PageKind::Daemon),
                } => StudioWindowReply::PageSelected {
                    page,
                    hwnd: Some(777),
                },
                StudioWindowCommand::SelectHistory { folder, id } => {
                    assert_eq!(folder, fixture_home.join("transcripts"));
                    assert!(id.starts_with("message:"));
                    StudioWindowReply::PageSelected {
                        page: PageKind::History,
                        hwnd: Some(777),
                    }
                }
                other => panic!("Unexpected request {other:?}"),
            };
            let _ = request.reply.send(response);
        }
        edits
    });
    let status = exercise_edits(&home)?;
    let key = status.history_id.unwrap();
    let mut stored = status.storage;
    for _ in 0..12 {
        if stored == "saved" {
            break;
        }
        let check: ComposerStatus = facet_json::from_str(&ok(&home, &["composer", "status"], "")?)?;
        stored = check.storage;
    }
    assert_eq!(stored, "saved");
    let page = ok(&home, &["window", "page", "history", "--hwnd", "777"], "")?;
    assert!(page.contains("history") && page.contains("777"));
    let daemon_page = ok(&home, &["window", "page", "daemon", "--hwnd", "777"], "")?;
    assert!(daemon_page.contains("daemon") && daemon_page.contains("777"));
    let selection = ok(&home, &["history", "select", &key, "--hwnd", "777"], "")?;
    assert!(!selection.contains("edited"));
    drop(registration);
    assert_eq!(
        owner.await?,
        3,
        "a stale duplicate must never forward its input"
    );
    // A fresh CLI process resolves the completed file without an attached window.
    let output = ok(&home, &["history", "select", &key, "--text"], "")?;
    assert!(
        output.contains("edited β")
            && output.contains("example.invalid")
            && !output.contains("synthetic typed note")
    );
    assert!(!ok(&home, &["history", "list"], "")?.contains("edited"));
    assert!(!host.take_focus_window_request());
    host.request_shutdown("synthetic fixture complete");
    host.wait_for_shutdown().await;
    Ok(())
}
