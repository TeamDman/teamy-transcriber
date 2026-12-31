//! All data, including private-library fixtures, is generated in a fresh temp dir.
use eyre::Result;
use facet::Facet;
use std::fs;
use std::fs::File;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command as Process;
use teamy_transcriber::domain::AppState;
use teamy_transcriber::domain::AssetKind;
use teamy_transcriber::domain::ClipId;
use teamy_transcriber::domain::Command;
use teamy_transcriber::domain::RecordingId;
use teamy_transcriber::domain::SourceAsset;
use teamy_transcriber::domain::TimeRange;
use teamy_transcriber::domain::TranscriptId;
use teamy_transcriber::domain::TranscriptProvenance;
use teamy_transcriber::storage::RecordingStore;
#[cfg(windows)]
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

#[derive(Debug, Facet)]
struct Preview {
    recording_id: String,
    source: String,
    duration_us: u64,
    bytes: u64,
    non_silent: bool,
}

#[derive(Debug, Facet)]
struct Report {
    action: String,
    private: bool,
    below_ms: Option<u32>,
    include_untranscribed: bool,
    inspected: usize,
    protected: usize,
    non_silent: usize,
    eligible: usize,
    eligible_bytes: u64,
    sample: Vec<Preview>,
    preview_id: Option<String>,
    batch_id: Option<String>,
    available_batches: Vec<String>,
    moved: usize,
    skipped: usize,
    cancelled: bool,
}

fn run(home: &Path, extra: &[&str]) -> Result<Report> {
    let mut command = Process::new(env!("CARGO_BIN_EXE_teamy-transcriber"));
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW.0);
    let output = command
        .env("TEAMY_TRANSCRIBER_HOME_DIR", home)
        .env("TEAMY_TRANSCRIBER_CACHE_DIR", home.join("cache"))
        .env("TEAMY_TRANSCRIBER_CUDA_DEVICE", "not-a-device")
        .args(["--output-format", "json", "recording", "prune"])
        .args(extra)
        .output()?;
    eyre::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json = String::from_utf8(output.stdout)?;
    Ok(facet_json::from_str(&json)?)
}

fn capture(store: &RecordingStore, ms: u32, sample: f32, saved: bool) -> Result<RecordingId> {
    let recording_id = RecordingId::new();
    let dir = store.recording_dir(recording_id).join("source");
    fs::create_dir_all(&dir)?;
    let wav = dir.join("microphone.wav");
    let mut state = AppState::new();
    let source = SourceAsset::new(AssetKind::MicrophoneRecording, &wav)?;
    store.apply_command(
        &mut state,
        Command::CreateRecording {
            recording_id,
            source,
        },
    )?;
    store.apply_command(&mut state, Command::StartRecording { recording_id })?;
    let mut writer = hound::WavWriter::create(
        &wav,
        hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )?;
    for frame in 0..ms * 48 {
        writer.write_sample(if frame == 0 { sample } else { 0.0 })?;
    }
    writer.finalize()?;
    if saved {
        store.apply_command(&mut state, Command::CompleteRecording { recording_id })?;
    }
    Ok(recording_id)
}

fn transcribe(store: &RecordingStore, recording_id: RecordingId) -> Result<()> {
    let mut state = store.load_state(recording_id)?;
    let clip_id = ClipId::new();
    for command in [
        Command::AddClip {
            recording_id,
            clip_id,
            source_range: TimeRange::new(0, 1_000)?,
        },
        Command::BeginTranscription {
            recording_id,
            clip_id,
        },
        Command::CommitTranscript {
            recording_id,
            clip_id,
            transcript_id: TranscriptId::new(),
            provenance: TranscriptProvenance::RawAsr,
            text: "Synthetic yes".into(),
        },
    ] {
        store.apply_command(&mut state, command)?;
    }
    Ok(())
}

fn protected_cases(home: &Path, store: &RecordingStore) -> Result<RecordingId> {
    let quiet_voice = capture(store, 30, 0.000_001, true)?;
    capture(store, 120, 0.0, true)?;
    capture(store, 2000, 0.0, true)?;
    capture(store, 50, 0.0, false)?;
    let pending = capture(store, 10, 0.0, true)?;
    fs::write(store.recording_dir(pending).join(".capture-pending"), "")?;
    transcribe(store, capture(store, 110, 0.0, true)?)?;
    let linked = capture(store, 10, 0.0, true)?;
    fs::hard_link(
        store.recording_dir(linked).join("source/microphone.wav"),
        home.join("linked.wav"),
    )?;
    let extra = capture(store, 10, 0.0, true)?;
    fs::write(store.recording_dir(extra).join("phones.json"), "[]")?;
    let damaged = capture(store, 50, 0.0, true)?;
    fs::write(store.events_path(damaged), "interrupted")?;
    for offset in [4, 32, 40, 64] {
        let malformed = capture(store, 10, 0.0, true)?;
        let file = store.recording_dir(malformed).join("source/microphone.wav");
        let mut bytes = fs::read(&file)?;
        bytes[offset] ^= 1;
        fs::write(file, bytes)?;
    }
    Ok(quiet_voice)
}

#[test]
fn preview_only_quiet_finished_originals_then_quarantine_and_restore() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let store = RecordingStore::new(home);
    let selected = capture(&store, 10, 0.0, true)?;
    let path = store.recording_dir(selected).join("source/microphone.wav");
    assert_eq!(fs::metadata(&path)?.len(), 1_988);
    let original = fs::read(&path)?;
    let quiet_voice = protected_cases(home, &store)?;
    let private = RecordingStore::new(home.join("private"));
    let other = capture(&private, 10, 0.0, true)?;
    let report = run(home, &["--below-ms", "120", "--dry-run"])?;
    assert_eq!(report.action, "preview");
    assert_eq!(
        (
            report.inspected,
            report.eligible,
            report.protected,
            report.non_silent
        ),
        (14, 1, 13, 1)
    );
    assert!(report.eligible_bytes > 1_988);
    assert_eq!(report.sample.len(), 1);
    let item = &report.sample[0];
    assert_eq!(item.recording_id, selected.to_string());
    assert_eq!(item.duration_us, 10_000);
    assert_eq!(item.source, "microphone");
    assert_eq!(item.bytes, report.eligible_bytes);
    assert!(!item.non_silent);
    assert!(path.exists() && !home.join("recording-quarantine").exists());
    let id = report.preview_id.unwrap();
    let confirm = ["--below-ms", "120", "--quarantine", &id];
    let private_preview = run(home, &["--private", "--below-ms", "120"])?;
    assert_eq!(private_preview.eligible, 1);
    assert_eq!(private_preview.sample[0].recording_id, other.to_string());
    assert_ne!(private_preview.preview_id.as_deref(), Some(id.as_str()));
    let _rejection = run(
        home,
        &["--private", "--below-ms", "120", "--quarantine", &id],
    )
    .unwrap_err();
    let _rejection = run(home, &["--below-ms", "121", "--quarantine", &id]).unwrap_err();
    let _rejection = run(
        home,
        &[
            "--below-ms",
            "120",
            "--include-untranscribed",
            "--quarantine",
            &id,
        ],
    )
    .unwrap_err();
    assert_eq!(
        run(home, &["--below-ms", "120", "--include-untranscribed"])?.eligible,
        2
    );
    let lease = File::open(store.events_path(selected))?;
    lease.try_lock_shared()?;
    assert_eq!(run(home, &confirm)?.moved, 0);
    assert!(path.exists());
    drop(lease);
    let result = run(home, &confirm)?;
    assert_eq!((result.moved, result.skipped), (1, 0));
    assert!(
        !path.exists()
            && store.recording_dir(quiet_voice).exists()
            && private.recording_dir(other).exists()
    );
    let batch = result.batch_id.unwrap();
    let _rejection = run(home, &["--private", "--restore", &batch]).unwrap_err();
    let restore = ["--restore", &batch];
    assert_eq!(
        run(home, &["--below-ms", "120"])?.available_batches,
        std::slice::from_ref(&batch)
    );
    fs::create_dir(store.recording_dir(selected))?;
    assert_eq!(run(home, &restore)?.skipped, 1);
    fs::remove_dir(store.recording_dir(selected))?;
    assert_eq!(run(home, &restore)?.moved, 1);
    assert_eq!(fs::read(path)?, original);
    assert_eq!(run(home, &restore)?.moved, 0);
    assert!(
        run(home, &["--below-ms", "120"])?
            .available_batches
            .is_empty()
    );
    Ok(())
}

#[test]
fn partial_private_batch_is_recoverable_but_modified_audio_stays_quarantined() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let regular = RecordingStore::new(home);
    let untouched = capture(&regular, 10, 0.0, true)?;
    let private_root = home.join("private");
    let private = RecordingStore::new(&private_root);
    let busy = capture(&private, 10, 0.0, true)?;
    let voice = capture(&private, 30, 0.000_001, true)?;
    let quiet = capture(&private, 50, 0.0, true)?;
    let original = fs::read(private.recording_dir(voice).join("source/microphone.wav"))?;
    let options = ["--private", "--below-ms", "120", "--include-untranscribed"];
    let preview = run(home, &options)?;
    assert_eq!((preview.eligible, preview.non_silent), (3, 1));
    let preview_id = preview.preview_id.unwrap();
    let mut quarantine = options.to_vec();
    quarantine.extend(["--quarantine", &preview_id]);

    // Playback began after preview, so this capture must be skipped at move time.
    let lease = File::open(private.events_path(busy))?;
    lease.try_lock_shared()?;
    let moved = run(home, &quarantine)?;
    assert_eq!((moved.moved, moved.skipped), (2, 1));
    assert!(private.recording_dir(busy).exists());
    drop(lease);
    let batch = moved.batch_id.unwrap();
    assert!(
        run(home, &["--below-ms", "120"])?
            .available_batches
            .is_empty()
    );
    assert_eq!(
        run(home, &options)?.available_batches,
        std::slice::from_ref(&batch)
    );

    // A newly linked or edited file must never be silently put back as the original.
    let changed = private_root
        .join("recording-quarantine")
        .join(&batch)
        .join(quiet.to_string())
        .join("source/microphone.wav");
    let mut data = fs::read(&changed)?;
    data[68..72].copy_from_slice(&0.25_f32.to_le_bytes());
    fs::write(&changed, &data)?;
    let restored = run(home, &["--private", "--restore", &batch])?;
    assert_eq!((restored.moved, restored.protected), (1, 1));
    assert_eq!(
        fs::read(private.recording_dir(voice).join("source/microphone.wav"))?,
        original
    );
    assert!(regular.recording_dir(untouched).exists());
    assert!(!private.recording_dir(quiet).exists());
    assert_eq!(fs::read(changed)?, data);
    assert_eq!(run(home, &options)?.available_batches, [batch]);
    Ok(())
}

#[test]
fn preview_metadata_is_bounded_even_when_the_whole_library_matches() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = RecordingStore::new(temp.path());
    for _ in 0..40 {
        capture(&store, 10, 0.0, true)?;
    }
    let report = run(temp.path(), &["--below-ms", "15"])?;
    assert_eq!(report.eligible, 40);
    assert_eq!(report.sample.len(), 32);
    assert!(
        report
            .sample
            .windows(2)
            .all(|pair| pair[0].recording_id < pair[1].recording_id)
    );
    Ok(())
}

#[test]
fn stale_selection_and_malformed_actions_are_rejected_before_moving_anything() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let store = RecordingStore::new(home);
    let a = capture(&store, 10, 0.0, true)?;
    let b = capture(&store, 50, 0.0, true)?;
    let args = ["--below-ms", "60"];
    let id = run(home, &args)?.preview_id.unwrap();
    transcribe(&store, b)?;
    let stale = ["--below-ms", "60", "--quarantine", &id];
    let _rejection = run(home, &stale).unwrap_err();
    assert!(store.recording_dir(a).exists() && store.recording_dir(b).exists());
    assert!(!home.join("recording-quarantine").exists());
    for invalid in [
        &[][..],
        &["--below-ms", "0"],
        &["--below-ms", "60001"],
        &["--restore", ".."],
        &["--below-ms", "60", "--dry-run", "--quarantine", &id],
    ] {
        let _rejection = run(home, invalid).unwrap_err();
    }
    Ok(())
}
