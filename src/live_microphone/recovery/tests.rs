//! Scope every simulated failure to the fixture's own recovery owner.
mod checkpoint;
mod diagnostics;
use super::*;
use crate::capture::LiveAudioSource;
use crate::domain::ClipPlanKind;
use crate::domain::TimeRange;
use crate::phone_runtime::PhoneChunk;
use crate::speech::RecognitionInfo;
use crate::speech::SpeechEngine;
use crate::storage::RecordingStore;
use crate::workflow::WindowWords;
use crate::workflow::WordClip;
use chrono::Utc;
use eyre::Result;
use std::fs;
#[cfg(windows)]
use std::os::windows::fs::symlink_dir;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

fn plan(root: &Path) -> CapturePlan {
    CapturePlan {
        queue: Arc::default(),
        store: RecordingStore::new(root),
        keep: true,
        words: true,
        phones: true,
        target: Some((root.join("transcripts"), ["Mic".into(), "PC".into()])),
        sequence: Arc::new(AtomicU64::new(1)),
        session: uuid::Uuid::new_v4(),
    }
}

fn synthetic_result(text: &str) -> Results {
    let mut r = Results::default();
    r.set_words(
        Ok(WindowWords {
            duration_us: 500_000,
            plan: ClipPlanKind::FixedDuration,
            clips: vec![WordClip {
                range: TimeRange::new(0, 500_000).unwrap(),
                text: text.into(),
                recognition: RecognitionInfo::new(SpeechEngine::Whisper, None, &[]),
            }],
        }),
        8000,
    );
    r.set_phones(Ok(vec![PhoneChunk {
        start_ms: 0,
        duration_ms: 480,
        phones: vec![],
        ipa: "tɛst".into(),
    }]));
    assert!(!r.failed());
    r
}

fn accept(plan: &CapturePlan) -> Result<Arc<PendingCapture>> {
    plan.admit(
        LiveAudioSource::Microphone,
        Utc::now(),
        48_000,
        vec![0.25; 24_000],
    )
}

fn check_once(row: &PendingCapture, text: &str) -> Result<()> {
    let dir = row.store.recording_dir(row.id);
    assert!(!dir.join(".capture-pending").exists());
    assert!(row.saved());
    let source = hound::WavReader::open(dir.join("source/microphone.wav"))?;
    assert_eq!(source.duration(), 24_000);
    assert_eq!(source.spec().sample_rate, 48_000);
    let normalized = hound::WavReader::open(dir.join("audio/normalized-16khz-mono.wav"))?;
    assert_eq!(normalized.duration(), 8_000);
    assert_eq!(
        fs::read_to_string(dir.join("phones.json"))?
            .matches("tɛst")
            .count(),
        1
    );
    let events = fs::read_to_string(row.store.events_path(row.id))?;
    assert_eq!(events.lines().count(), 6);
    assert_eq!(events.matches(text).count(), 1);
    let state = row.store.load_state(row.id)?;
    assert_eq!(
        fs::read(row.store.manifest_path(row.id))?,
        RecordingStore::manifest_bytes(state.recording(row.id).unwrap())?
    );
    Ok(())
}

#[test]
fn disk_full_keeps_pcm_and_completed_streams_until_flush_without_redecode() -> Result<()> {
    for stage in [
        "source-create",
        "source-write",
        "source-finalize",
        "source-events",
        "source-manifest",
        "source-marker",
        "source-sync",
        "source-events-sync",
        "source-manifest-sync",
        "source-marker-sync",
        "normalize",
        "normalize-sync",
        "phones.json",
        "phones-sync",
        "lifecycle-append",
        "lifecycle-sync",
        "manifest",
        "manifest-sync",
    ] {
        let root = tempfile::tempdir()?;
        let plan = plan(root.path());
        let queue = Arc::clone(&plan.queue);
        let row = accept(&plan)?;
        queue.fault.once(stage);
        row.save_source();
        let result = synthetic_result("synthetic-words");
        let words = result.words.clone().unwrap();
        let phones = result.phones.clone().unwrap();
        row.complete(result);
        drop(plan);
        let before = queue.snapshot();
        assert!(before.unsaved(), "{stage}");
        assert_eq!(before.pcm_bytes, 96_000);
        let item = &before.pending[0];
        assert_eq!(item.words, StreamState::Ready);
        assert_eq!(item.phonemes, StreamState::Ready);
        assert!(item.can_flush && !item.can_retry);
        assert_eq!(item.source_saved, !stage.starts_with("source-"), "{stage}");
        if stage.starts_with("source-") {
            assert!(!row.store.recording_dir(row.id).try_exists()?, "{stage}");
        } else {
            let dir = row.store.recording_dir(row.id);
            let events = fs::read_to_string(row.store.events_path(row.id))?;
            let manifest = fs::read_to_string(row.store.manifest_path(row.id))?;
            let log_ready = !stage.starts_with("lifecycle");
            assert_eq!(
                events.lines().count(),
                if log_ready { 6 } else { 3 },
                "{stage}"
            );
            assert_eq!(
                manifest.contains("synthetic-words"),
                log_ready && !stage.starts_with("manifest"),
                "{stage}"
            );
            assert_eq!(
                dir.join("audio/normalized-16khz-mono.wav").try_exists()?,
                !stage.starts_with("normalize"),
                "{stage}"
            );
            assert_eq!(
                dir.join("phones.json").try_exists()?,
                !stage.starts_with("phones"),
                "{stage}"
            );
        }
        assert!(row.diagnostic().unwrap().contains("112"), "{stage}");
        assert!(!facet_json::to_string(&before)?.contains("synthetic-words"));
        assert_eq!(row.pcm()?.len(), 8_000);
        let after = queue.flush(Some(row.id))?;
        assert!(!after.unsaved(), "{stage}: {:?}", row.diagnostic());
        assert!(!queue.flush(None)?.unsaved());
        assert!(Arc::ptr_eq(
            &words,
            lock(&row.results).words.as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            &phones,
            lock(&row.results).phones.as_ref().unwrap()
        ));
        check_once(&row, "synthetic-words")?;
        assert_eq!(
            fs::read_to_string(row.store.recording_dir(row.id).join("phones.json"))?,
            facet_json::to_string_pretty(phones.as_ref())?
        );
    }
    Ok(())
}

#[test]
fn partial_projections_resume_in_order_and_finish_once_even_after_rotation() -> Result<()> {
    for stage in [
        "pair",
        "header",
        "detailed",
        "detailed-sync",
        "plain",
        "plain-sync",
        "session-end",
    ] {
        let root = tempfile::tempdir()?;
        let plan = plan(root.path());
        let queue = Arc::clone(&plan.queue);
        let at = Utc::now();
        if matches!(stage, "pair" | "header") {
            queue.fault.once(stage);
        }
        let first = plan.open(at, None)?;
        if !matches!(stage, "pair" | "header") {
            queue.fault.once(stage);
        }
        for text in ["fixture-α", "fixture-β"] {
            let row = accept(&plan)?;
            let result = synthetic_result(text);
            lock(first.as_ref().unwrap()).push(&row, &result, None);
            row.complete(result);
        }
        plan.close(first.as_ref());
        assert!(queue.snapshot().unsaved(), "{stage}");
        let second = plan.open(at, None)?;
        let tail = accept(&plan)?;
        let result = synthetic_result("fixture-γ");
        lock(second.as_ref().unwrap()).push(&tail, &result, None);
        tail.complete(result);
        plan.close(second.as_ref());
        drop(plan);
        assert!(
            !queue.flush(None)?.unsaved(),
            "{stage}: {:?}",
            queue.snapshot()
        );
        assert!(!queue.flush(None)?.unsaved());
        let first = lock(first.as_ref().unwrap()).paths().unwrap();
        let second = lock(second.as_ref().unwrap()).paths().unwrap();
        assert_ne!(first.plain, second.plain);
        for path in [&first.plain, &first.detailed] {
            let content = fs::read_to_string(path)?;
            assert_eq!(content.matches("fixture-α").count(), 1, "{stage}");
            assert_eq!(content.matches("fixture-β").count(), 1);
            assert_eq!(content.matches("tɛst").count(), 2);
            assert!(!content.contains("fixture-γ"));
            assert!(content.find("fixture-α") < content.find("fixture-β"));
        }
        let detailed = fs::read_to_string(&first.detailed)?;
        assert_eq!(detailed.lines().count(), 4, "{stage}");
        for line in detailed.lines() {
            facet_json::from_str::<crate::live_microphone::StudioTranscriptEvent>(line)?;
        }
        let tail = fs::read_to_string(&second.plain)?;
        assert_eq!(tail.matches("fixture-γ").count(), 1);
        assert!(!tail.contains("fixture-α"));
    }
    Ok(())
}

#[test]
fn explicit_journal_reconciles_partial_or_unacknowledged_writes() -> Result<()> {
    for stage in ["explicit", "explicit-sync"] {
        let root = tempfile::tempdir()?;
        let mut plan = plan(root.path());
        plan.target = None;
        let path = root.path().join("explicit.jsonl");
        let file = plan.open(Utc::now(), Some(&path))?;
        let row = accept(&plan)?;
        let result = synthetic_result("synthetic-words");
        plan.queue.fault.once(stage);
        lock(file.as_ref().unwrap()).push(&row, &result, None);
        row.complete(result);
        plan.close(file.as_ref());
        assert!(plan.queue.snapshot().unsaved());
        assert!(!plan.queue.flush(None)?.unsaved());
        let lines = fs::read_to_string(&path)?;
        assert_eq!(lines.lines().count(), 2);
        assert_eq!(lines.matches("synthetic-words").count(), 1);
        assert_eq!(lines.matches("tɛst").count(), 1);
        check_once(&row, "synthetic-words")?;
    }
    Ok(())
}

#[test]
fn interrupted_windows_keep_successful_sibling_and_disallow_silent_release() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let queue = Arc::clone(&plan.queue);
    let row = accept(&plan)?;
    let file = plan.open(row.at, None)?;
    row.bind(file.as_ref(), None)?;
    let mut partial = synthetic_result("synthetic-words");
    partial.phones = None;
    row.publish(&partial);
    drop(plan);
    let report = queue.flush(None)?;
    assert_eq!(report.pending.len(), 1);
    assert_eq!(report.pending[0].phonemes, StreamState::Failed);
    assert_eq!(report.pending[0].words, StreamState::Ready);
    assert!(report.pending[0].can_retry);
    assert!(row.source_saved() && !row.saved());
    let paths = lock(file.as_ref().unwrap()).paths().unwrap();
    assert_eq!(
        fs::read_to_string(&paths.plain)?
            .matches("synthetic-words")
            .count(),
        1
    );
    assert_eq!(fs::read_to_string(paths.detailed)?.lines().count(), 3);
    assert_eq!(report.pending_journals, 0);
    assert!(
        row.store
            .recording_dir(row.id)
            .join(".capture-pending")
            .is_file()
    );
    Ok(())
}

#[test]
fn a_busy_journal_is_unsaved_but_does_not_flash_a_false_recovery_warning() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let journal = plan.open(Utc::now(), None)?;
    let writer = lock(journal.as_ref().unwrap());
    let busy = plan.queue.snapshot();
    assert!(busy.unsaved() && !busy.attention());
    assert_eq!(busy.pending_journals, 1);
    drop(writer);
    assert!(!plan.queue.snapshot().unsaved());
    plan.queue.fault.once("session-end");
    plan.close(journal.as_ref());
    let warning = plan.queue.snapshot();
    assert!(warning.unsaved() && warning.attention());
    assert!(!plan.queue.flush(None)?.unsaved());
    Ok(())
}

#[test]
fn closing_a_rotation_waits_for_the_last_bound_result() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let row = accept(&plan)?;
    let file = plan.open(row.at, None)?.unwrap();
    row.bind(Some(&file), None)?;
    plan.close(Some(&file));
    assert!(lock(&file).pending());
    assert_eq!(plan.queue.snapshot().pending_journals, 1);
    let late = accept(&plan)?;
    let _rejected = late.bind(Some(&file), None).unwrap_err();
    late.complete(synthetic_result("independent"));
    row.complete(synthetic_result("last-bound"));
    assert!(lock(&file).finished());
    let paths = lock(&file).paths().unwrap();
    assert!(!plan.queue.flush(None)?.unsaved());
    assert_eq!(
        fs::read_to_string(paths.plain)?
            .matches("last-bound")
            .count(),
        1
    );
    let detailed = fs::read_to_string(paths.detailed)?;
    assert_eq!(detailed.lines().count(), 3);
    assert!(detailed.lines().nth(1).unwrap().contains("last-bound"));
    assert!(!detailed.contains("independent"));
    Ok(())
}

#[test]
fn interrupted_during_commit_keeps_the_first_result_and_never_rearms_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let row = accept(&plan)?;
    let file = plan.open(row.at, None)?.unwrap();
    row.bind(Some(&file), None)?;
    plan.queue.fault.once("plain");
    std::thread::scope(|scope| {
        // Pause the original commit after recognition but before the append.
        let guard = lock(&file);
        scope.spawn(|| row.complete(synthetic_result("kept-on-stop")));
        let start = std::time::Instant::now();
        while lock(&row.results).words.is_none() {
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            std::thread::yield_now();
        }
        scope.spawn(|| plan.queue.interrupted(plan.session));
        drop(guard);
    });
    assert!(!row.saved());
    assert!(row.status().can_flush);
    assert!(!row.status().can_retry);
    assert_eq!(lock(&row.results).text().0, "kept-on-stop");
    assert!(!plan.queue.flush(None)?.unsaved());
    assert!(row.saved() && row.local_only());
    assert!(!row.status().can_flush);
    assert_eq!(
        fs::read_to_string(lock(&file).paths().unwrap().plain)?
            .matches("kept-on-stop")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn recovery_never_redirects_a_regular_transcript_into_the_private_library() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut plan = plan(root.path());
    let private = root.path().join("private").join("transcripts");
    fs::create_dir_all(&private)?;
    plan.target = Some((private.clone(), ["Mic".into(), "PC".into()]));
    let row = accept(&plan)?;
    let journal = plan.open(row.at, None)?;
    row.bind(journal.as_ref(), None)?;
    row.complete(synthetic_result("regular-scope"));
    plan.close(journal.as_ref());
    assert!(plan.queue.flush(None)?.unsaved());
    assert_eq!(fs::read_dir(private)?.count(), 0);
    Ok(())
}

#[cfg(any(windows, unix))]
#[test]
fn deferred_private_pair_rechecks_the_directory_before_writing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let private = root.path().join("private");
    let regular = root.path().join("transcripts");
    fs::create_dir_all(&regular)?;
    let plan = plan(&private);
    let row = accept(&plan)?;
    plan.queue.fault.hold(&["pair"]);
    let journal = plan.open(row.at, None)?;
    row.bind(journal.as_ref(), None)?;
    row.complete(synthetic_result("private-scope"));
    plan.close(journal.as_ref());
    let dir = private.join("transcripts");
    fs::remove_dir(&dir)?;
    #[cfg(windows)]
    let link = symlink_dir(&regular, &dir);
    #[cfg(unix)]
    let link = std::os::unix::fs::symlink(&regular, &dir);
    plan.queue.fault.hold(&[]);
    match link {
        Ok(()) => {
            assert!(plan.queue.flush(None)?.unsaved());
            assert_eq!(fs::read_dir(&regular)?.count(), 0);
            #[cfg(windows)]
            fs::remove_dir(&dir)?;
            #[cfg(unix)]
            fs::remove_file(&dir)?;
        }
        Err(error)
            if error.kind() == std::io::ErrorKind::PermissionDenied
                || error.raw_os_error() == Some(1314) =>
        {
            // Hosts without symbolic link privileges still exercise a
            // destination replaced with a file during an outage.
            fs::write(&dir, "unrelated")?;
            assert!(plan.queue.flush(None)?.unsaved());
            assert_eq!(fs::read_to_string(&dir)?, "unrelated");
            fs::remove_file(&dir)?;
        }
        Err(error) => return Err(error.into()),
    }
    assert!(!plan.queue.flush(None)?.unsaved());
    let paths = lock(journal.as_ref().unwrap()).paths().unwrap();
    assert_eq!(
        fs::read_to_string(paths.plain)?
            .matches("private-scope")
            .count(),
        1
    );
    assert_eq!(fs::read_dir(regular)?.count(), 0);
    Ok(())
}

#[test]
fn deferred_explicit_destination_is_reserved_exclusively() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut plan = plan(root.path());
    plan.target = None;
    let dir = root.path().join("deferred");
    let file = dir.join("windows.jsonl");
    let first = plan.open(Utc::now(), Some(&file))?;
    assert!(!file.try_exists()?);
    let message = plan.open(Utc::now(), Some(&file)).err().unwrap();
    assert!(message.to_string().contains("owns this path"));
    let row = accept(&plan)?;
    row.bind(first.as_ref(), None)?;
    row.complete(synthetic_result("one-owner"));
    plan.close(first.as_ref());
    fs::create_dir_all(dir)?;
    assert!(!plan.queue.flush(None)?.unsaved());
    assert_eq!(fs::read_to_string(file)?.matches("one-owner").count(), 1);
    Ok(())
}

#[test]
fn retention_off_preserves_external_files_and_resumes_partial_retirement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut plan = plan(root.path());
    plan.keep = false;
    let row = accept(&plan)?;
    let file = plan.open(row.at, None)?;
    row.bind(file.as_ref(), None)?;
    plan.queue.fault.once("plain");
    row.complete(synthetic_result("temporary-output"));
    plan.close(file.as_ref());
    let dir = row.store.recording_dir(row.id);
    let added = dir.join("source").join("leave-me.txt");
    fs::write(&added, "unrelated")?;
    assert!(plan.queue.flush(None)?.unsaved());
    assert_eq!(fs::read_to_string(&added)?, "unrelated");
    assert!(row.source_saved());
    fs::rename(added, root.path().join("preserved.txt"))?;
    plan.queue.fault.once("release");
    assert!(plan.queue.flush(None)?.unsaved());
    assert!(row.status().can_flush);
    assert!(!plan.queue.flush(None)?.unsaved());
    assert!(!dir.try_exists()?);
    assert!(row.saved() && !row.source_saved());
    let paths = lock(file.as_ref().unwrap()).paths().unwrap();
    assert_eq!(
        fs::read_to_string(paths.plain)?
            .matches("temporary-output")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn queue_high_water_leaves_room_for_tail_and_rejects_more_at_hard_limit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    for n in 0..MAX_WINDOWS {
        assert_eq!(plan.queue.high(), n >= HIGH_WINDOWS);
        let row = plan.admit(LiveAudioSource::Playback, Utc::now(), 16_000, vec![0.5; 16])?;
        // No model or disk required to exercise admission.
        row.ready.store(true, Ordering::Release);
    }
    let _rejection = accept(&plan).unwrap_err();
    assert_eq!(plan.queue.snapshot().pending.len(), MAX_WINDOWS);
    let _rejection = plan
        .admit(
            LiveAudioSource::Playback,
            Utc::now(),
            16_000,
            vec![0.; 480_001],
        )
        .unwrap_err();
    Ok(())
}
#[test]
fn only_the_missing_stream_runs_and_original_journal_does_not_change() -> Result<()> {
    for failed_words in [true, false] {
        let root = tempfile::tempdir()?;
        let plan = plan(root.path());
        let journal = plan.open(Utc::now(), None)?;
        let row = accept(&plan)?;
        let complete = synthetic_result("fixture-words");
        let mut partial = complete.clone();
        if failed_words {
            partial.words = None;
            partial.word_error = Some("word model offline".into());
        } else {
            partial.phones = None;
            partial.phone_error = Some("IPA model offline".into());
        }
        lock(journal.as_ref().unwrap()).push(&row, &partial, None);
        row.complete(partial);
        plan.close(journal.as_ref());
        let original = lock(journal.as_ref().unwrap()).paths().unwrap();
        let before = fs::read(&original.detailed)?;
        let status = plan.queue.snapshot();
        assert!(status.pending[0].can_retry && !status.pending[0].can_flush);
        let out = plan.queue.recognize_again(
            &row,
            |pcm| {
                assert!(failed_words);
                assert_eq!(pcm.len(), 8_000);
                Ok((**complete.words.as_ref().unwrap()).clone())
            },
            |pcm| {
                assert!(!failed_words);
                assert_eq!(pcm.len(), 8_000);
                Ok((**complete.phones.as_ref().unwrap()).clone())
            },
        )?;
        assert!(!out.report.unsaved(), "{:?}", out.diagnostic);
        assert_eq!(fs::read(&original.detailed)?, before);
        let all = fs::read_dir(root.path().join("transcripts"))?
            .flatten()
            .map(|item| item.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "txt"))
            .map(fs::read_to_string)
            .collect::<std::io::Result<Vec<_>>>()?
            .join("");
        assert_eq!(all.matches("fixture-words").count(), 1);
        assert_eq!(all.matches("tɛst").count(), 1);
        check_once(&row, "fixture-words")?;
    }
    Ok(())
}

#[test]
fn retry_worker_unwind_preserves_success_and_only_retries_missing_stream() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let row = accept(&plan)?;
    row.interrupt();
    let both = synthetic_result("independent-words");
    let first = plan.queue.recognize_again(
        &row,
        |_| Ok((**both.words.as_ref().unwrap()).clone()),
        |_| panic!("synthetic phone worker failed"),
    )?;
    assert_eq!(first.report.pending[0].words, StreamState::Ready);
    assert_eq!(first.report.pending[0].phonemes, StreamState::Failed);
    let second = plan.queue.recognize_again(
        &row,
        |_| panic!("successful words must never be decoded again"),
        |_| Ok((**both.phones.as_ref().unwrap()).clone()),
    )?;
    assert!(!second.report.unsaved());
    check_once(&row, "independent-words")?;
    Ok(())
}

#[test]
fn saved_source_retry_accepts_torn_lifecycle_preserves_originals_and_resumes_one_sidecar()
-> Result<()> {
    use std::io::Write;
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let first = accept(&plan)?;
    let id = first.id;
    first.complete(synthetic_result("do-not-overwrite"));
    plan.queue.sweep();
    let dir = plan.store.recording_dir(id);
    let events = plan.store.events_path(id);
    fs::OpenOptions::new()
        .append(true)
        .open(&events)?
        .write_all(b"{\"incomplete\"")?;
    let hashes = || {
        [
            &events,
            &dir.join("phones.json"),
            &dir.join("manifest.json"),
            &dir.join("source/microphone.wav"),
        ]
        .map(|p| disk::digest(p).unwrap())
    };
    let before = hashes();
    let queue = RecoveryQueue::default();
    let row = queue.retained(plan.store.clone(), id, true, true)?;
    let _rejection = queue
        .retained(plan.store.clone(), id, true, true)
        .unwrap_err();
    let complete = synthetic_result("separate-result");
    queue.fault.once("retry-phonemes");
    let out = queue.recognize_again(
        &row,
        |_| Ok((**complete.words.as_ref().unwrap()).clone()),
        |_| Ok((**complete.phones.as_ref().unwrap()).clone()),
    )?;
    assert!(out.report.unsaved());
    assert!(out.report.pending[0].can_flush && !out.report.pending[0].can_retry);
    let sidecars = || {
        fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|f| f.file_name().to_string_lossy().starts_with("recovery-"))
            .count()
    };
    assert_eq!(sidecars(), 1);
    assert!(!queue.flush(None)?.unsaved());
    assert!(!queue.flush(None)?.unsaved());
    assert_eq!(sidecars(), 2);
    assert_eq!(before, hashes());
    assert!(!facet_json::to_string(&out.report)?.contains("separate-result"));
    Ok(())
}

#[test]
fn reject_linked_changed_or_incomplete_sources_without_replacing_data() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let first = accept(&plan)?;
    first.complete(synthetic_result("saved"));
    let file = plan
        .store
        .recording_dir(first.id)
        .join("source/microphone.wav");
    let link = root.path().join("other.wav");
    fs::hard_link(&file, &link)?;
    let queue = RecoveryQueue::default();
    let _rejection = queue
        .retained(plan.store.clone(), first.id, true, false)
        .unwrap_err();
    fs::remove_file(link)?;
    let row = queue.retained(plan.store.clone(), first.id, true, false)?;
    let mut data = fs::read(&file)?;
    data.pop();
    fs::write(&file, &data)?;
    let mut result = synthetic_result("pending");
    result.phones = None;
    row.complete(result);
    assert!(queue.flush(None)?.unsaved());
    assert_eq!(fs::read(&file)?, data);
    let _rejection = RecoveryQueue::default()
        .retained(plan.store.clone(), first.id, true, false)
        .unwrap_err();
    Ok(())
}
#[test]
fn early_checkpoint_is_revalidated_after_the_inference_gap() -> Result<()> {
    for target in ["source/microphone.wav", "events.ndjson", "manifest.json"] {
        let tmp = tempfile::tempdir()?;
        let plan = plan(tmp.path());
        let row = accept(&plan)?;
        row.save_source();
        assert!(row.source_saved());
        let dir = row.store.recording_dir(row.id);
        let path = dir.join(target);
        let original = fs::read(&path)?;
        let mut changed = original.clone();
        *changed.last_mut().unwrap() ^= 1;
        fs::write(&path, &changed)?;
        row.complete(synthetic_result("verify-after-inference"));
        assert!(!row.saved());
        assert!(plan.queue.flush(None)?.unsaved());
        assert_eq!(fs::read(&path)?, changed);
        assert!(!dir.join("phones.json").try_exists()?);
        fs::write(&path, original)?;
        assert!(!plan.queue.flush(None)?.unsaved());
        check_once(&row, "verify-after-inference")?;
    }
    Ok(())
}

#[test]
fn flush_one_respects_order_and_does_not_publish_later_rows() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let journal = plan.open(Utc::now(), None)?;
    plan.queue.fault.hold(&["plain"]);
    let mut rows = Vec::new();
    for text in ["first", "middle", "last"] {
        let row = accept(&plan)?;
        let result = synthetic_result(text);
        lock(journal.as_ref().unwrap()).push(&row, &result, None);
        row.complete(result);
        rows.push(row);
    }
    plan.close(journal.as_ref());
    assert_eq!(plan.queue.flush(None)?.pending.len(), 3);
    plan.queue.fault.hold(&[]);
    let report = plan.queue.flush(Some(rows[1].id))?;
    assert_eq!(report.pending.len(), 1);
    assert_eq!(report.pending[0].recording_id, rows[2].id);
    let path = lock(journal.as_ref().unwrap()).paths().unwrap().plain;
    assert!(!fs::read_to_string(&path)?.contains("last"));
    assert!(!plan.queue.flush(None)?.unsaved());
    let all = fs::read_to_string(path)?;
    for word in ["first", "middle", "last"] {
        assert_eq!(all.matches(word).count(), 1);
    }
    Ok(())
}
#[test]
fn failed_retry_leaves_no_empty_output_and_explicit_retry_is_supplemental() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut plan = plan(root.path());
    plan.target = None;
    let path = root.path().join("accepted.txt");
    let original = plan.open(Utc::now(), Some(&path))?;
    let row = accept(&plan)?;
    row.bind(original.as_ref(), None)?;
    let mut partial = synthetic_result("already-saved");
    let recovered = partial.phones.take().unwrap();
    partial.phone_error = Some("missing model".into());
    row.complete(partial);
    plan.close(original.as_ref());
    let bytes = fs::read(&path)?;
    assert!(plan.open(Utc::now(), Some(&path)).is_err());
    let supplements = || -> Vec<_> {
        fs::read_dir(root.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".recovered-"))
            .collect()
    };
    for _ in 0..3 {
        let out = plan.queue.recognize_again(
            &row,
            |_| unreachable!(),
            |_| Err(eyre::eyre!("fixture")),
        )?;
        assert!(out.report.pending[0].can_retry);
        assert!(supplements().is_empty());
    }
    let out = plan
        .queue
        .recognize_again(&row, |_| unreachable!(), |_| Ok((*recovered).clone()))?;
    assert!(!out.report.unsaved());
    assert_eq!(fs::read(&path)?, bytes);
    let files = supplements();
    assert_eq!(files.len(), 1);
    let text = fs::read_to_string(files[0].path())?;
    assert!(text.contains("tɛst") && !text.contains("already-saved"));
    Ok(())
}
#[test]
fn flush_rechecks_completed_siblings_and_rebuilds_only_missing_derivatives() -> Result<()> {
    for (stage, relative) in [
        ("normalize", "phones.json"),
        ("phones.json", "audio/normalized-16khz-mono.wav"),
        ("phones.json", "manifest.json"),
        ("manifest", "manifest.json"),
        ("manifest", "events.ndjson"),
    ] {
        let root = tempfile::tempdir()?;
        let plan = plan(root.path());
        let row = accept(&plan)?;
        plan.queue.fault.once(stage);
        row.complete(synthetic_result("owned"));
        let dest = row.store.recording_dir(row.id).join(relative);
        let original = fs::read(&dest)?;
        fs::write(&dest, b"external")?;
        let report = plan.queue.flush(None)?;
        assert!(report.unsaved(), "{stage} {relative}");
        assert!(!report.pending[0].metadata_saved);
        assert_eq!(fs::read(&dest)?, b"external");
        if matches!(relative, "phones.json" | "audio/normalized-16khz-mono.wav") {
            fs::remove_file(&dest)?;
        } else {
            fs::write(&dest, original)?;
        }
        assert!(
            !plan.queue.flush(None)?.unsaved(),
            "{stage} {relative} {:?}",
            row.diagnostic()
        );
        check_once(&row, "owned")?;
    }
    Ok(())
}

#[test]
fn changed_pending_text_never_acknowledges_an_invisible_write() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let row = accept(&plan)?;
    let file = plan.open(row.at, None)?;
    row.bind(file.as_ref(), None)?;
    plan.queue.fault.once("plain");
    row.complete(synthetic_result("synthetic-original"));
    plan.close(file.as_ref());
    let paths = lock(file.as_ref().unwrap()).paths().unwrap();
    let original = fs::read(&paths.plain)?;
    assert_ne!(original.len(), 0);
    #[cfg(windows)]
    assert!(fs::rename(&paths.plain, root.path().join("new-name.txt")).is_err());
    fs::write(&paths.plain, b"external")?;
    assert!(plan.queue.flush(None)?.unsaved());
    assert_eq!(fs::read(&paths.plain)?, b"external");
    fs::write(&paths.plain, original)?;
    assert!(!plan.queue.flush(None)?.unsaved());
    for path in [paths.plain, paths.detailed] {
        assert_eq!(
            fs::read_to_string(path)?
                .matches("synthetic-original")
                .count(),
            1
        );
    }
    Ok(())
}
#[test]
fn linked_pending_text_does_not_receive_any_further_bytes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let row = accept(&plan)?;
    let file = plan.open(row.at, None)?;
    row.bind(file.as_ref(), None)?;
    let paths = lock(file.as_ref().unwrap()).paths().unwrap();
    fs::hard_link(&paths.plain, root.path().join("second.txt"))?;
    row.complete(synthetic_result("synthetic-original"));
    plan.close(file.as_ref());
    assert!(plan.queue.flush(None)?.unsaved());
    assert_eq!(fs::read(&paths.plain)?.len(), 0);
    Ok(())
}
