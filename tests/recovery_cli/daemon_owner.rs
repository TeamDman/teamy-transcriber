//! Synthetic daemon microphone lease and real public recovery commands.
//! No command here can start normal capture, even if discovery fails.
use super::invoke;
use chrono::Utc;
use eyre::Result;
use sha2::Digest;
use sha2::Sha256;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;
use teamy_cancellation::CancellationToken;
use teamy_transcriber::cli::live_transcribe_mode::LiveTranscribeMode;
use teamy_transcriber::daemon::AudioChunkPublisher;
use teamy_transcriber::daemon::CapturedAudioChunk;
use teamy_transcriber::daemon::DaemonClient;
use teamy_transcriber::daemon::DaemonHost;
use teamy_transcriber::daemon::DaemonRequest;
use teamy_transcriber::daemon::MicCaptureDriver;
use teamy_transcriber::daemon::MicDeviceKey;
use teamy_transcriber::daemon::MicSessionKind;
use teamy_transcriber::daemon::SessionEvent;
use teamy_transcriber::live_microphone::RecoveryReport;
use teamy_transcriber::live_microphone::StreamState;
use teamy_transcriber::paths::AppHome;
use teamy_transcriber::paths::CacheHome;
use teamy_transcriber::speech::SpeechEngine;

struct SyntheticDriver(Arc<[f32]>);

impl SyntheticDriver {
    fn verified() -> Result<Self> {
        let path = PathBuf::from(std::env::var("TEAMY_TEST_SAPI_FIXTURES")?).join("ordinary.wav");
        let bytes = fs::read(path)?;
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            "f8530fc4df580da1341a34b2249a5789b682a54600023227bf6a4066ba8e9a54"
        );
        let mut wav = hound::WavReader::new(bytes.as_slice())?;
        assert_eq!((wav.spec().channels, wav.spec().sample_rate), (1, 16_000));
        let samples = wav
            .samples::<i16>()
            .map(|s| f32::from(s.unwrap()) / 32768.)
            .collect::<Vec<_>>();
        Ok(Self(samples.into()))
    }
}

impl MicCaptureDriver for SyntheticDriver {
    fn start_capture(
        &self,
        _key: MicDeviceKey,
        _cancel: CancellationToken,
        publish: AudioChunkPublisher,
    ) -> Result<JoinHandle<()>> {
        let samples = Arc::clone(&self.0);
        Ok(std::thread::spawn(move || {
            publish(CapturedAudioChunk {
                samples,
                sample_rate: 16_000,
                captured_at: Utc::now(),
                first_frame: Instant::now(),
            });
        }))
    }
}

fn recovery(home: &Path, flags: &[&str]) -> Result<RecoveryReport> {
    let mut args = vec!["recording", "recovery"];
    args.extend_from_slice(flags);
    let reply = invoke(home, &args, true, true)?;
    assert!(!reply.to_lowercase().contains("station") && !reply.to_lowercase().contains("train"));
    Ok(facet_json::from_str(&reply)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "pinned TinyASR pack and synthetic English fixture required"]
async fn public_cli_flushes_daemon_owned_capture_after_destination_is_restored() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let home = fixture.path();
    let app = AppHome(home.to_path_buf());
    let host = DaemonHost::start_with_driver(
        app.clone(),
        CacheHome(home.join("cache")),
        15,
        CancellationToken::new(),
        Arc::new(SyntheticDriver::verified()?),
    )
    .await?;
    let mut client = DaemonClient::connect_if_running(&app).await?.unwrap();
    assert_eq!(client.status().await?.pid, Some(std::process::id()));
    // Both requested directories are unavailable. Use only disposable sentinels.
    let recordings = home.join("recordings");
    let transcripts = home.join("transcripts");
    fs::write(&recordings, b"fixture-blocked")?;
    fs::write(&transcripts, b"fixture-blocked")?;
    let request = DaemonRequest::StartListen {
        device_id: Some("synthetic-only".into()),
        mode: LiveTranscribeMode::Words,
        duration_ms: Some(500),
        chunk_duration_ms: 10_000,
        engine: Some(SpeechEngine::Tinyasr),
        model_dir: Some(std::env::var("TEAMY_TEST_TINYASR_PACK")?),
        phone_model_dir: None,
        inactivity_ms: None,
        keep_recording: true,
        transcript_file: None,
        save: true,
        label: "Fixture".into(),
        kind: MicSessionKind::CliListen,
    };
    let mut utterances = Vec::new();
    let error = client
        .stream_listen(request, &CancellationToken::new(), |event| {
            if let SessionEvent::Utterance { text, .. } = event {
                utterances.push(text);
            }
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("pending recognition"),
        "{error:#}"
    );
    assert_eq!(utterances.len(), 1);
    assert!(utterances[0].to_lowercase().contains("train"));
    let report = recovery(home, &[])?;
    assert_eq!(report.pending.len(), 1);
    let item = &report.pending[0];
    assert_eq!(item.words, StreamState::Ready);
    assert!(item.can_flush && !item.can_retry && !item.source_saved);
    assert!(recovery(home, &["--daemon", "--flush"])?.unsaved());
    assert!(host.unload_idle_models()?);
    for path in [&recordings, &transcripts] {
        assert_eq!(fs::read(path)?, b"fixture-blocked");
        fs::remove_file(path)?;
    }
    let id = item.recording_id.to_string();
    assert!(!recovery(home, &["--flush", "--id", &id])?.unsaved());
    assert!(!recovery(home, &["--daemon", "--flush"])?.unsaved());
    assert!(!host.status_snapshot().models.tinyasr_loaded);
    assert!(recordings.join(&id).join("source/microphone.wav").is_file());
    let files = fs::read_dir(transcripts)?.collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(files.len(), 2);
    for file in files {
        assert_eq!(
            fs::read_to_string(file.path())?
                .to_lowercase()
                .matches("train")
                .count(),
            1
        );
    }
    host.request_shutdown("synthetic test complete");
    host.wait_for_shutdown().await;
    Ok(())
}
