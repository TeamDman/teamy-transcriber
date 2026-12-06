use std::path::Path;
use std::process::Command;
use std::process::Output;
use teamy_transcriber::domain::AppState;
use teamy_transcriber::domain::AssetKind;
use teamy_transcriber::domain::Command as DomainCommand;
use teamy_transcriber::domain::RecordingId;
use teamy_transcriber::domain::SourceAsset;
use teamy_transcriber::storage::RecordingStore;

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_teamy-transcriber"))
        .args(args)
        .env("TEAMY_TRANSCRIBER_HOME_DIR", root.join("app"))
        .env("TEAMY_TRANSCRIBER_CACHE_DIR", root.join("cache"))
        .env("TEAMY_TRANSCRIBER_MODEL_DIR", root.join("missing-model"))
        .output()
        .expect("CLI should start")
}

#[test]
fn missing_model_retains_one_recording_and_resume_reuses_it() {
    let root = std::env::temp_dir().join(format!("transcribe-cli-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("speaker's [example].WEBM");
    std::fs::write(&source, b"source is not decoded before model validation").unwrap();
    let result = run(&root, &["transcribe", source.to_str().unwrap()]);
    assert!(!result.status.success());
    let store = RecordingStore::new(root.join("app"));
    let recordings = store.list_recordings().unwrap();
    assert_eq!(recordings.len(), 1);
    assert_eq!(recordings[0].source.kind, AssetKind::VideoFile);
    let id = recordings[0].id.to_string();
    let receipt_path = store.events_path(recordings[0].id);
    let saved_receipt = std::fs::read(&receipt_path).unwrap();
    for format in ["text", "json", "csv"] {
        let listed = run(&root, &["--output-format", format, "recording", "list"]);
        assert!(
            listed.status.success(),
            "{}",
            String::from_utf8_lossy(&listed.stderr)
        );
        let listing = String::from_utf8_lossy(&listed.stdout);
        assert!(listing.contains(&id), "{listing}");
        assert!(listing.contains("speaker's [example].WEBM"), "{listing}");
        assert!(listing.contains("clip_count"), "{listing}");
        assert!(listing.contains("transcript_count"), "{listing}");
    }
    assert_eq!(std::fs::read(receipt_path).unwrap(), saved_receipt);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("NOT cleaned up"), "{error}");
    assert!(
        error.contains(&format!("transcribe --resume {id}")),
        "{error}"
    );
    let retry = run(&root, &["transcribe", "--resume", &id]);
    assert!(!retry.status.success());
    assert_eq!(store.list_recordings().unwrap().len(), 1);
    assert!(source.is_file());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn recording_list_on_a_fresh_home_is_empty_and_does_not_create_storage() {
    let root = std::env::temp_dir().join(format!("recording-list-{}", uuid::Uuid::new_v4()));
    let listed = run(&root, &["--output-format", "json", "recording", "list"]);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&listed.stdout).trim(), "[]");
    assert!(!root.exists());
}

#[test]
fn recording_clean_previews_and_removes_only_completed_microphone_windows() {
    let root = std::env::temp_dir().join(format!("recording-clean-{}", uuid::Uuid::new_v4()));
    let store = RecordingStore::new(root.join("app"));
    let mut ids = Vec::new();
    for (kind, saved, completed) in [
        (AssetKind::MicrophoneRecording, true, true),
        (AssetKind::MicrophoneRecording, true, false),
        (AssetKind::MicrophoneRecording, false, false),
        (AssetKind::AudioFile, true, false),
    ] {
        let id = RecordingId::new();
        let source = store.recording_dir(id).join("source/sample.wav");
        let mut state = AppState::new();
        store
            .apply_command(
                &mut state,
                DomainCommand::CreateRecording {
                    recording_id: id,
                    source: SourceAsset::new(kind, &source).unwrap(),
                },
            )
            .unwrap();
        if saved {
            store
                .apply_command(
                    &mut state,
                    DomainCommand::StartRecording { recording_id: id },
                )
                .unwrap();
            store
                .apply_command(
                    &mut state,
                    DomainCommand::CompleteRecording { recording_id: id },
                )
                .unwrap();
        }
        if completed {
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            std::fs::write(source, b"audio").unwrap();
            std::fs::write(store.recording_dir(id).join("phones.json"), "[]").unwrap();
        }
        ids.push(id);
    }

    let preview = run(
        &root,
        &["--output-format", "json", "recording", "clean", "--dry-run"],
    );
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_text = String::from_utf8_lossy(&preview.stdout);
    assert!(preview_text.contains("\"eligible\": 1"), "{preview_text}");
    assert_eq!(store.list_recordings().unwrap().len(), 4);

    let cleaned = run(&root, &["--output-format", "json", "recording", "clean"]);
    assert!(
        cleaned.status.success(),
        "{}",
        String::from_utf8_lossy(&cleaned.stderr)
    );
    let cleaned_text = String::from_utf8_lossy(&cleaned.stdout);
    assert!(cleaned_text.contains("\"removed\": 1"), "{cleaned_text}");
    assert!(!store.recording_dir(ids[0]).exists());
    for id in &ids[1..] {
        assert!(store.recording_dir(*id).exists());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn recording_create_infers_video_and_accepts_an_override() {
    let root = std::env::temp_dir().join(format!("recording-kind-{}", uuid::Uuid::new_v4()));
    let source = root.join("sample.WEBM");
    assert!(
        run(&root, &["recording", "create", source.to_str().unwrap()])
            .status
            .success()
    );
    let store = RecordingStore::new(root.join("app"));
    assert_eq!(
        store.list_recordings().unwrap()[0].source.kind,
        AssetKind::VideoFile
    );
    assert!(
        run(
            &root,
            &[
                "recording",
                "create",
                source.to_str().unwrap(),
                "--kind",
                "audio"
            ]
        )
        .status
        .success()
    );
    assert!(
        store
            .list_recordings()
            .unwrap()
            .iter()
            .any(|r| r.source.kind == AssetKind::AudioFile)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn live_microphone_rejects_invalid_options_before_capture() {
    let root = std::env::temp_dir().join(format!("microphone-cli-{}", uuid::Uuid::new_v4()));
    for (args, expected) in [
        (
            vec!["microphone", "transcribe", "--duration-ms", "0"],
            "--duration-ms 0",
        ),
        (
            vec!["microphone", "transcribe", "--chunk-duration-ms", "499"],
            "--chunk-duration-ms 499",
        ),
        (
            vec![
                "microphone",
                "transcribe",
                "words-and-phonemes",
                "--inactivity-ms",
                "0",
            ],
            "--inactivity-ms 0",
        ),
        (
            vec!["--output-format", "json", "microphone", "transcribe"],
            "emits plain text",
        ),
    ] {
        let output = run(&root, &args);
        assert!(!output.status.success());
        assert_eq!(output.stdout.len(), 0);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(expected), "{error}");
    }
    assert!(!root.exists());
}

#[test]
fn inactivity_option_is_accepted_by_single_stream_modes() {
    let root = std::env::temp_dir().join(format!("microphone-cli-{}", uuid::Uuid::new_v4()));
    for (mode, expected) in [
        ("words", "model"),
        ("phonemes", "reading PhoneticXeus config"),
    ] {
        let model = root.join("missing-model");
        let path = model.to_str().unwrap();
        let mut args = vec![
            "microphone",
            "transcribe",
            mode,
            "--inactivity-ms",
            "5000",
            "--model-dir",
            path,
            "--device-id",
            "missing microphone",
        ];
        if mode == "phonemes" {
            args.extend(["--phone-model-dir", path]);
        }
        let output = run(&root, &args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert_eq!(output.stdout.len(), 0);
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("--inactivity-ms"), "{error}");
    }
    assert!(!root.exists());
}

#[test]
fn rejects_invalid_recording_and_decode_inputs_during_parsing() {
    let root = std::env::temp_dir().join(format!("recording-cli-{}", uuid::Uuid::new_v4()));
    let id = "00000000-0000-0000-0000-000000000000";
    for (args, expected) in [
        (
            vec!["recording", "show", "bad-uuid"],
            "recording show bad-uuid",
        ),
        (
            vec![
                "recording",
                "transcribe",
                id,
                "--chunk-duration-ms",
                "30001",
            ],
            "--chunk-duration-ms 30001",
        ),
        (
            vec!["recording", "transcribe", id, "--max-decode-tokens", "0"],
            "--max-decode-tokens 0",
        ),
        (
            vec!["microphone", "record", "--duration-ms", "0"],
            "--duration-ms 0",
        ),
    ] {
        let output = run(&root, &args);
        assert!(!output.status.success());
        assert_eq!(output.stdout.len(), 0);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("<cli>") && error.contains(expected),
            "{error}"
        );
    }
    assert!(!root.exists());
}

#[test]
fn phone_model_option_requires_phone_mode_without_opening_microphone() {
    let root = std::env::temp_dir().join(format!("phone-options-{}", uuid::Uuid::new_v4()));
    let output = run(
        &root,
        &["microphone", "transcribe", "--phone-model-dir", "missing"],
    );
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("requires phonemes or words-and-phonemes")
    );
    assert_eq!(output.stdout.len(), 0);
    assert!(!root.exists());
}

#[test]
fn file_transcribe_phone_flags_select_phone_model_and_preserve_retry_mode() {
    let root = std::env::temp_dir().join(format!("file-phones-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("sample.wav");
    std::fs::write(&source, b"RIFF\x00\x00\x00\x00WAVE").unwrap();
    for flag in ["--phonemes", "--phones"] {
        let result = run(
            &root,
            &[
                "transcribe",
                source.to_str().unwrap(),
                flag,
                "--phone-model-dir",
                root.join("missing-phone-model").to_str().unwrap(),
            ],
        );
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("phone model validation"), "{error}");
        assert!(
            error.contains("--resume") && error.contains("--phonemes"),
            "{error}"
        );
    }
    assert_eq!(
        RecordingStore::new(root.join("app"))
            .list_recordings()
            .unwrap()
            .len(),
        2
    );
    std::fs::remove_dir_all(root).unwrap();
}
