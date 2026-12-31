//! Public CLI. All homes, endpoints, audio and metadata are disposable fixtures.
use eyre::Result;
use eyre::ensure;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
#[cfg(windows)]
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
#[cfg(feature = "tinyasr-cpu")]
#[path = "recovery_cli/daemon_owner.rs"]
mod daemon_owner;
use teamy_transcriber::domain::AppState;
use teamy_transcriber::domain::AssetKind;
use teamy_transcriber::domain::Command as RecordingCommand;
use teamy_transcriber::domain::RecordingId;
use teamy_transcriber::domain::SourceAsset;
use teamy_transcriber::storage::RecordingStore;

fn candidate(home: &Path, args: &[&str], success: bool) -> Result<String> {
    invoke(home, args, success, false)
}

fn invoke(home: &Path, args: &[&str], success: bool, connected: bool) -> Result<String> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teamy-transcriber"));
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW.0);
    if connected {
        cmd.env_remove("TEAMY_TRANSCRIBER_NO_DAEMON");
    } else {
        cmd.env("TEAMY_TRANSCRIBER_NO_DAEMON", "1");
    }
    let response = cmd
        .env("TEAMY_TRANSCRIBER_HOME_DIR", home)
        .env("TEAMY_TRANSCRIBER_CACHE_DIR", home.join("cache"))
        .env_remove("TEAMY_TRANSCRIBER_AUTOSTART_DAEMON")
        .env(
            "TEAMY_TRANSCRIBER_PHONE_MODEL_DIR",
            home.join("missing-phones"),
        )
        .env("TEAMY_TRANSCRIBER_CUDA_DEVICE", "invalid")
        .env("CUDA_VISIBLE_DEVICES", "-1")
        .env_remove("TEAMY_TRANSCRIBER_MODEL_DIR")
        .args(["--output-format", "json"])
        .args(args)
        .output()?;
    let error = String::from_utf8_lossy(&response.stderr);
    ensure!(
        response.status.success() == success,
        "unexpected exit {} {error}",
        response.status
    );
    if success {
        Ok(String::from_utf8(response.stdout)?)
    } else {
        Ok(error.into_owned())
    }
}

#[test]
fn cli_does_not_start_an_owner_or_guess_a_scope_or_retry_mode() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let id = RecordingId::new().to_string();
    for (args, message) in [
        (vec!["recording", "recovery"], "no connected owner"),
        (
            vec!["recording", "recovery", "--id", &id],
            "--id requires --flush",
        ),
        (
            vec!["recording", "recovery", "--flush", "--retry", &id],
            "choose --flush or --retry",
        ),
        (
            vec!["recording", "recovery", "--daemon", "--private"],
            "only regular recordings",
        ),
        (vec!["recording", "retry", &id], "choose --words"),
    ] {
        let error = candidate(home, &args, false)?;
        assert!(error.contains(message), "{message} not in {error}");
    }
    assert!(!home.join("recordings").exists());
    Ok(())
}

fn fixture(store: &RecordingStore, samples: impl IntoIterator<Item = f32>) -> Result<RecordingId> {
    let id = RecordingId::new();
    let path = store.recording_dir(id).join("source/microphone.wav");
    std::fs::create_dir_all(path.parent().unwrap())?;
    let mut writer = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )?;
    for sample in samples {
        writer.write_sample(sample)?;
    }
    writer.finalize()?;
    let source = SourceAsset::new(AssetKind::MicrophoneRecording, &path)?;
    let mut state = AppState::new();
    for command in [
        RecordingCommand::CreateRecording {
            recording_id: id,
            source,
        },
        RecordingCommand::StartRecording { recording_id: id },
        RecordingCommand::CompleteRecording { recording_id: id },
    ] {
        store.apply_command(&mut state, command)?;
    }
    Ok(id)
}

#[test]
fn private_id_never_falls_back_to_regular_and_unavailable_ipa_is_explicit() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let store = RecordingStore::new(home.join("private"));
    let id = fixture(&store, [0.25; 1600])?;
    let before = std::fs::read(store.events_path(id))?;
    let key = id.to_string();
    let _ = candidate(home, &["recording", "retry", &key, "--phonemes"], false)?;
    let reply = candidate(
        home,
        &["recording", "retry", &key, "--phonemes", "--private"],
        true,
    )?;
    assert!(
        reply.contains("failed") && reply.contains("one-shot") && reply.contains(&key),
        "{reply}"
    );
    let compact = reply.replace(' ', "");
    assert!(compact.contains("\"can_retry\":false"));
    assert!(compact.contains("\"can_flush\":false"));
    assert!(compact.contains("\"pcm_bytes\":0"));
    assert_eq!(before, std::fs::read(store.events_path(id))?);
    assert!(!home.join("recordings").exists());
    Ok(())
}

#[test]
#[ignore = "pinned TinyASR and SHA-verified synthetic English WAV required"]
fn real_cli_retries_words_with_a_missing_phone_model_and_never_echoes_content() -> Result<()> {
    use sha2::Digest;
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let package = std::env::var("TEAMY_TEST_TINYASR_PACK")?;
    let sample =
        std::path::PathBuf::from(std::env::var("TEAMY_TEST_SAPI_FIXTURES")?).join("ordinary.wav");
    assert_eq!(
        format!("{:x}", sha2::Sha256::digest(std::fs::read(&sample)?)),
        "f8530fc4df580da1341a34b2249a5789b682a54600023227bf6a4066ba8e9a54"
    );
    let mut wav = hound::WavReader::open(&sample)?;
    let store = RecordingStore::new(home);
    let id = fixture(
        &store,
        wav.samples::<i16>().map(|s| f32::from(s.unwrap()) / 32768.),
    )?;
    let dir = store.recording_dir(id);
    let before = std::fs::read(store.events_path(id))?;
    let _ = candidate(
        home,
        &[
            "model",
            "speech",
            "--engine",
            "tinyasr",
            "--model-dir",
            &package,
            "--language",
            "en",
            "--device",
            "cpu",
            "--save",
        ],
        true,
    )?;
    let report = candidate(
        home,
        &[
            "recording",
            "retry",
            &id.to_string(),
            "--words",
            "--phonemes",
        ],
        true,
    )?;
    assert!(
        report.contains("ready") && report.contains("failed"),
        "{report}"
    );
    assert!(!report.to_lowercase().contains("station") && !report.to_lowercase().contains("train"));
    assert_eq!(before, std::fs::read(store.events_path(id))?);
    let files = std::fs::read_dir(dir)?
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().ends_with("-words.json"))
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 1);
    let content = std::fs::read_to_string(files[0].path())?.to_lowercase();
    assert!(content.contains("station") && content.contains("train"));
    Ok(())
}
