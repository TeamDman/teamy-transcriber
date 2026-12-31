//! Exercise public commands using isolated, synthetic settings. No capture or auto-start.
use eyre::Result;
use eyre::ensure;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
#[cfg(feature = "tinyasr-cpu")]
use teamy_transcriber::cli::recording::transcribe::RecordingTranscribeReport;
use teamy_transcriber::speech::Inventory;
use teamy_transcriber::speech::SpeechEngine;
#[cfg(windows)]
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

fn run(home: &Path, args: &[&str], success: bool) -> Result<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_teamy-transcriber"));
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW.0);
    let output = command
        .env("TEAMY_TRANSCRIBER_HOME_DIR", home)
        .env("TEAMY_TRANSCRIBER_CACHE_DIR", home.join("cache"))
        .env("TEAMY_TRANSCRIBER_NO_DAEMON", "1")
        .env_remove("TEAMY_TRANSCRIBER_MODEL_DIR")
        .env("TEAMY_TRANSCRIBER_CUDA_DEVICE", "bad-device")
        .env("CUDA_VISIBLE_DEVICES", "-1")
        .args(["--output-format", "json"])
        .args(args)
        .output()?;
    let err = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.success() == success,
        "unexpected status {} {err}",
        output.status
    );
    if success {
        Ok(String::from_utf8(output.stdout)?)
    } else {
        Ok(err.into_owned())
    }
}

fn inventory(home: &Path) -> Result<Inventory> {
    Ok(facet_json::from_str(&run(
        home,
        &["model", "speech"],
        true,
    )?)?)
}

#[test]
fn legacy_defaults_are_read_only_and_invalid_candidates_never_replace_them() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let file = home.join("speech-model.json");
    let listing = inventory(home)?;
    assert_eq!(listing.selected, SpeechEngine::Whisper);
    assert_eq!(listing.schema_version, 1);
    assert_eq!(listing.packages.len(), 2);
    let cpu = listing
        .packages
        .iter()
        .find(|p| p.engine == SpeechEngine::Tinyasr)
        .unwrap();
    assert_eq!(cpu.device, "cpu");
    assert_eq!(cpu.built_in, cfg!(feature = "tinyasr-cpu"));
    assert!(!cpu.available && cpu.error.is_some());
    assert!(!listing.saved && !file.exists());
    let dir = home.join("not-a-package");
    std::fs::create_dir(&dir)?;
    std::fs::write(
        dir.join("en-ru-uk.tzf.gz"),
        b"version https://git-lfs.github.com/spec/v1\n",
    )?;
    let path = dir.to_str().unwrap();
    for args in [
        &["model", "speech", "--save"][..],
        &[
            "model",
            "speech",
            "--engine",
            "tinyasr",
            "--model-dir",
            path,
            "--device",
            "cuda:1",
            "--save",
        ],
        &[
            "model",
            "speech",
            "--engine",
            "tinyasr",
            "--model-dir",
            path,
            "--language",
            "es",
            "--save",
        ],
        &[
            "model",
            "speech",
            "--engine",
            "tinyasr",
            "--model-dir",
            path,
            "--revision",
            "wrong",
            "--save",
        ],
        &[
            "model",
            "speech",
            "--engine",
            "tinyasr",
            "--model-dir",
            path,
            "--save",
        ],
        &[
            "model",
            "speech",
            "--engine",
            "whisper",
            "--model-dir",
            path,
            "--save",
        ],
    ] {
        assert!(run(home, args, false)?.split_whitespace().next().is_some());
        assert!(!file.exists());
    }
    assert_eq!(inventory(home)?.selected, SpeechEngine::Whisper);
    assert!(!home.join("daemon-endpoint.json").exists());
    Ok(())
}

#[test]
fn unknown_schema_fails_closed() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let file = temp.path().join("speech-model.json");
    let data = br#"{"schema_version":70,"engine":"tinyasr","language":"en"}"#;
    std::fs::write(&file, data)?;
    run(temp.path(), &["model", "speech"], false)?;
    assert_eq!(std::fs::read(file)?, data);
    Ok(())
}

#[cfg(feature = "tinyasr-cpu")]
fn check_finalized_speech_and_silence(home: &Path, fixtures: &Path, wav: &str) -> Result<()> {
    use facet::Facet;
    use teamy_transcriber::cli::transcribe::TranscribeSegment;
    use teamy_transcriber::speech::Comparison;
    #[derive(Facet)]
    struct FileReport {
        recording_id: String,
        text: String,
        segments: Vec<TranscribeSegment>,
        no_speech: bool,
        chunk_count: usize,
        cleanup_requested: bool,
        output_path: Option<String>,
    }

    let report: Comparison =
        facet_json::from_str(&run(home, &["model", "compare", "--audio", wav], true)?)?;
    assert!(report.partial_updates > 0);
    assert!(report.final_text.to_lowercase().contains("train"));
    assert!(report.streaming_text.to_lowercase().contains("train"));
    let utterance: FileReport =
        facet_json::from_str(&run(home, &["transcribe", wav, "--keep-recording"], true)?)?;
    assert!(!utterance.no_speech && !utterance.cleanup_requested);
    assert!(utterance.chunk_count > 0 && utterance.output_path.is_none());
    assert!(utterance.segments.len() >= 10);
    assert!(
        utterance
            .segments
            .iter()
            .all(|w| w.start_ms <= w.end_ms && w.end_ms <= report.audio_ms + 1)
    );
    assert!(utterance.text.to_lowercase().contains("train"));
    let resumed: FileReport = facet_json::from_str(&run(
        home,
        &[
            "transcribe",
            "--resume",
            &utterance.recording_id,
            "--engine",
            "tinyasr",
            "--keep-recording",
        ],
        true,
    )?)?;
    assert_eq!(utterance.segments, resumed.segments);
    assert_eq!(utterance.text, resumed.text);
    let noise = fixtures.join("noise.wav");
    let silent: FileReport = facet_json::from_str(&run(
        home,
        &["transcribe", noise.to_str().unwrap(), "--no-daemon"],
        true,
    )?)?;
    assert!(silent.no_speech && silent.segments.is_empty() && silent.text.is_empty());
    // Deliberately force a no-speech waveform through the decoder, as if
    // a false-positive detector had submitted this window.
    let store = teamy_transcriber::storage::RecordingStore::new(home);
    let id = teamy_transcriber::workflow::create_recording(
        &store,
        teamy_transcriber::domain::AssetKind::AudioFile,
        &noise,
    )?;
    teamy_transcriber::workflow::prepare_recording(&store, id)?;
    let report: RecordingTranscribeReport = facet_json::from_str(&run(
        home,
        &[
            "recording",
            "transcribe",
            &id.to_string(),
            "--chunk-duration-ms",
            "30000",
        ],
        true,
    )?)?;
    assert!(report.no_speech && report.chunks.is_empty() && !report.cancelled);
    let empty: FileReport = facet_json::from_str(&run(
        home,
        &[
            "transcribe",
            "--resume",
            &id.to_string(),
            "--keep-recording",
        ],
        true,
    )?)?;
    assert!(empty.no_speech && empty.segments.is_empty());
    let recording = store.load_recording(id)?;
    assert!(recording.transcripts.is_empty() && recording.clips.len() == 1);
    assert_eq!(
        recording.clips[0].status,
        teamy_transcriber::domain::ClipStatus::NoSpeech
    );
    Ok(())
}

#[cfg(feature = "tinyasr-cpu")]
#[test]
#[ignore = "requires the pinned data-only model and synthetic SAPI fixture directory"]
fn real_int4_package_uses_cpu_preserves_times_and_rejects_invalid_replacement() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let file = home.join("speech-model.json");
    let dir = std::env::var("TEAMY_TEST_TINYASR_PACK")?;
    let fixtures = std::path::PathBuf::from(std::env::var("TEAMY_TEST_SAPI_FIXTURES")?);
    let ordinary = fixtures.join("ordinary.wav");
    for (name, digest) in [
        (
            "ordinary.wav",
            "f8530fc4df580da1341a34b2249a5789b682a54600023227bf6a4066ba8e9a54",
        ),
        (
            "noise.wav",
            "b3808edf7f2f53b8ce810dbb42b3d76d6fa3ee54ad21f6beb921da90aa54c5af",
        ),
    ] {
        use sha2::Digest;
        assert_eq!(
            format!(
                "{:x}",
                sha2::Sha256::digest(std::fs::read(fixtures.join(name))?)
            ),
            digest
        );
    }
    let wav = ordinary.to_str().unwrap();
    let check = [
        "model",
        "speech",
        "--engine",
        "tinyasr",
        "--model-dir",
        &dir,
        "--language",
        "en",
        "--device",
        "cpu",
    ];
    let result: Inventory = facet_json::from_str(&run(home, &check, true)?)?;
    assert_eq!(result.selected, SpeechEngine::Whisper);
    assert!(!result.saved && !file.exists());
    let mut select = check.to_vec();
    select.push("--save");
    run(home, &select, true)?;
    let saved = std::fs::read(&file)?;
    let listing = inventory(home)?;
    assert_eq!(listing.selected, SpeechEngine::Tinyasr);
    let tiny = listing
        .packages
        .iter()
        .find(|p| p.engine == SpeechEngine::Tinyasr)
        .unwrap();
    assert!(tiny.available && tiny.vad_present && tiny.revision.is_some());
    let show = run(home, &["model", "show"], true)?;
    assert!(show.contains("en-ru-uk") && show.contains("No automatic download"));
    assert!(run(home, &["doctor"], true)?.contains("tinyasr-int4-cpu-en"));
    // The unrelated legacy selector cannot strand an otherwise usable CPU engine.
    std::fs::write(
        home.join("model-selection.json"),
        b"invalid legacy selection",
    )?;
    assert!(
        inventory(home)?
            .packages
            .iter()
            .any(|p| p.available && p.engine == SpeechEngine::Tinyasr)
    );
    run(home, &select, true)?;
    check_finalized_speech_and_silence(home, &fixtures, wav)?;
    run(
        home,
        &[
            "model",
            "speech",
            "--engine",
            "whisper",
            "--model-dir",
            home.to_str().unwrap(),
            "--save",
        ],
        false,
    )?;
    assert_eq!(std::fs::read(file)?, saved);
    assert!(!home.join("daemon-endpoint.json").exists());
    Ok(())
}
