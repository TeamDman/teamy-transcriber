//! Stdio Vox + daemon IPC with an isolated home, synthetic inputs and no capture interface.
use super::invoke_single_item;
use cloud_terrastodon_ctmp_vox::CtmpClient;
use cloud_terrastodon_ctmp_vox::StreamLink;
use cloud_terrastodon_ctmp_vox::initiator_on;
use eyre::Result;
use eyre::eyre;
use sha2::Digest;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use teamy_cancellation::CancellationToken;
use teamy_transcriber::cli::recording::transcribe::RecordingTranscribeReport;
use teamy_transcriber::cli::transcribe::TranscribeOutput;
use teamy_transcriber::daemon::AudioChunkPublisher;
use teamy_transcriber::daemon::DaemonHost;
use teamy_transcriber::daemon::MicCaptureDriver;
use teamy_transcriber::daemon::MicDeviceKey;
use teamy_transcriber::paths::AppHome;
use teamy_transcriber::paths::CacheHome;
use teamy_transcriber::speech::Comparison;
use teamy_transcriber::speech::Inventory;
use teamy_transcriber::speech::SpeechEngine;
use tokio::process::Command;
#[cfg(windows)]
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

struct ForbiddenCapture;

impl MicCaptureDriver for ForbiddenCapture {
    fn start_capture(
        &self,
        _key: MicDeviceKey,
        _cancellation: CancellationToken,
        _publish: AudioChunkPublisher,
    ) -> Result<std::thread::JoinHandle<()>> {
        Err(eyre!("model tests must not request audio capture"))
    }
}

fn isolated(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_teamy-transcriber"));
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW.0);
    command
        .current_dir(root)
        .env("TEAMY_TRANSCRIBER_HOME_DIR", root.join("app"))
        .env("TEAMY_TRANSCRIBER_CACHE_DIR", root.join("cache"))
        .env("TEAMY_TRANSCRIBER_CUDA_DEVICE", "bad-device")
        .env("CUDA_VISIBLE_DEVICES", "-1")
        .env_remove("TEAMY_TRANSCRIBER_NO_DAEMON")
        .env_remove("TEAMY_TRANSCRIBER_AUTOSTART_DAEMON")
        .env_remove("TEAMY_TRANSCRIBER_MODEL_DIR")
        .env_remove("TEAMY_DOT_BRIDGE_ADDRESS")
        .env_remove("TEAMY_DOT_BRIDGE_PAIRING")
        .kill_on_drop(true);
    command
}

#[tokio::test]
#[ignore = "requires pinned TinyASR data and the synthetic SAPI fixture"]
async fn ctmp_and_prepared_recording_share_one_resident_cpu_model() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let wav = Path::new(&std::env::var("TEAMY_TEST_SAPI_FIXTURES")?).join("ordinary.wav");
    let data = std::fs::read(wav)?;
    assert_eq!(
        format!("{:x}", sha2::Sha256::digest(&data)),
        "f8530fc4df580da1341a34b2249a5789b682a54600023227bf6a4066ba8e9a54"
    );
    std::fs::write(root.join("ordinary.wav"), data)?;
    let host = DaemonHost::start_with_driver(
        AppHome(root.join("app")),
        CacheHome(root.join("cache")),
        15,
        CancellationToken::new(),
        Arc::new(ForbiddenCapture),
    )
    .await?;
    let result = tokio::time::timeout(Duration::from_secs(90), exercise(root, &host)).await;
    host.request_shutdown("synthetic CPU IPC test finished");
    host.wait_for_shutdown().await;
    result?
}

async fn exercise(root: &Path, host: &DaemonHost) -> Result<()> {
    let mut child = isolated(root)
        .arg("--ctmp-serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let link = StreamLink::new(child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let client = initiator_on(link)
        .establish::<CtmpClient>()
        .await
        .map_err(|e| eyre!("Vox: {e:?}"))?;

    let package = facet_json::to_string(&std::env::var("TEAMY_TEST_TINYASR_PACK")?)?;
    let selected=invoke_single_item(&client,&["teamy-transcriber","model","speech"],
        format!(r#"{{"engine":"tinyasr","model_dir":{package},"device":"cpu","language":"en","save":true}}"#)
    ).await?;
    let inventory: Inventory = facet_json::from_str(&selected)?;
    assert_eq!(inventory.selected, SpeechEngine::Tinyasr);
    assert!(inventory.saved && !host.has_loaded_models());
    let compare = invoke_single_item(
        &client,
        &["teamy-transcriber", "model", "compare"],
        r#"{"audio":"ordinary.wav"}"#.into(),
    )
    .await?;
    let report: Comparison = facet_json::from_str(&compare)?;
    assert!(report.partial_updates > 0 && report.final_text.to_lowercase().contains("train"));
    let models = host.status_snapshot().models;
    assert!(
        models.tinyasr_loaded
            && models.vad_loaded
            && !models.whisper_loaded
            && !models.phone_loaded
    );
    let output = invoke_single_item(
        &client,
        &["teamy-transcriber", "transcribe"],
        r#"{"sources":["ordinary.wav"],"keep_recording":true}"#.into(),
    )
    .await?;
    let batch: TranscribeOutput = facet_json::from_str(&output)?;
    assert_eq!(batch.files.len(), 1);
    let file = &batch.files[0];
    assert!(file.chunk_count > 0 && file.chunk_count < file.segments.len());
    assert!(file.text.to_lowercase().contains("train"));
    assert!(!root.join("ordinary.wav.transcript.txt").exists());
    // An explicit in-process fallback must not race an external resident
    // model. Use a second OS process with exactly the same app home.
    let busy = isolated(root)
        .env("TEAMY_TRANSCRIBER_NO_DAEMON", "1")
        .args(["model", "compare", "--audio", "ordinary.wav"])
        .output()
        .await?;
    assert!(!busy.status.success());
    assert!(String::from_utf8_lossy(&busy.stderr).contains("owns the word model"));
    assert!(host.unload_idle_models()?);
    let released = isolated(root)
        .env("TEAMY_TRANSCRIBER_NO_DAEMON", "1")
        .args([
            "--output-format",
            "json",
            "model",
            "compare",
            "--audio",
            "ordinary.wav",
        ])
        .output()
        .await?;
    eyre::ensure!(
        released.status.success(),
        "direct after unload: {}",
        String::from_utf8_lossy(&released.stderr)
    );
    let direct: Comparison = facet_json::from_slice(&released.stdout)?;
    assert_eq!(direct.final_text, report.final_text);
    assert!(!host.has_loaded_models());
    let output = isolated(root)
        .args([
            "--output-format",
            "json",
            "recording",
            "transcribe",
            &file.recording_id,
        ])
        .output()
        .await?;
    eyre::ensure!(
        output.status.success(),
        "recording transcribe: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let prepared: RecordingTranscribeReport = facet_json::from_slice(&output.stdout)?;
    assert_eq!(prepared.chunk_count, file.chunk_count);
    assert_eq!(
        prepared.chunks.iter().map(|c| c.words.len()).sum::<usize>(),
        file.segments.len()
    );
    let end = host.status_snapshot();
    assert_eq!(models, end.models);
    assert!(end.active_leases.is_empty() && end.active_sessions.is_empty());
    drop(client);
    Ok(())
}
