//! Hardware opt-in. This test has no microphone or playback input.
use super::*;
use crate::paths::AppHome;

#[test]
#[ignore = "CUDA, TinyASR and PhoneticXeus packages and pinned synthetic speech required"]
fn tinyasr_and_cuda_phones_share_only_finalized_audio() -> Result<()> {
    let _trace = crate::speech::qualification_trace();
    let samples = synthetic_utterance()?;
    let temp = tempfile::tempdir()?;
    let home = AppHome(temp.path().join("isolated"));
    let store = RecordingStore::new(home.as_ref());
    let model = WhisperModelDir::from(
        PathBuf::from(std::env::var("TEAMY_TEST_TINYASR_PACK")?).canonicalize()?,
    );
    let phones =
        PhoneModelDir::from(PathBuf::from(std::env::var("TEAMY_TEST_PHONE_PACK")?).canonicalize()?);
    let residency = Arc::new(Mutex::new(ModelResidencySummary::default()));
    let scheduler = PriorityInferenceScheduler::start_with_state(SharedModelHost::for_home(
        Arc::clone(&residency),
        &home,
    ))?;
    let scheduler = Arc::new(scheduler);
    let windows = Arc::new(Mutex::new(Vec::new()));
    let completed = Arc::clone(&windows);
    let options = LiveTranscriptionOptions {
        engine: SpeechEngine::Tinyasr,
        cuda: CudaWhisperOptions::default(),
        chunk_ms: MicrophoneChunkMilliseconds::try_from(10_000).unwrap(),
        keep_recording: false,
        inactivity: None,
        transcript_file: None,
        studio_transcript_dir: None,
        telemetry: Some(Arc::new(move |event| {
            if let LiveTelemetryEvent::WindowTranscribed {
                recording_id,
                words,
                phonemes,
                ..
            } = event
            {
                completed
                    .lock()
                    .unwrap()
                    .push((recording_id, words, phonemes));
            }
        })),
        flush_signal: None,
        rotate_signal: None,
        recovery: None,
        utterance_sequence: None,
    };
    let capture = CaptureInput::new(LiveAudioSource::Microphone, move |_, sink| {
        let epoch = Utc::now();
        for (i, block) in samples.chunks(320).enumerate() {
            sink(block, 16_000, packet_sample_time(epoch, i * 320, 16_000)?)?;
        }
        Ok(())
    });
    CancellationToken::new().with_scope(|scope| {
        run_live_session_with_shared_scheduler(
            &store,
            &model,
            &Recognition::WordsAndPhonemes(phones),
            &options,
            &scope,
            vec![capture],
            &mut std::io::sink(),
            &scheduler,
        )
    })?;
    let report = residency.lock().unwrap().clone();
    assert!(report.tinyasr_loaded && report.vad_loaded && report.phone_loaded);
    assert!(!report.whisper_loaded);
    let bytes = report.phone_device_bytes.unwrap();
    assert!(bytes > 0);
    let events = std::mem::take(&mut *windows.lock().unwrap());
    let mut ids = std::collections::BTreeSet::new();
    let mut counts = (0, 0);
    for (id, words, phonemes) in events {
        assert!(ids.insert(id), "duplicate final window");
        assert!(words.iter().any(|(_, text)| !text.trim().is_empty()));
        assert!(phonemes.iter().any(|(_, ipa)| !ipa.trim().is_empty()));
        counts.0 += words.len();
        counts.1 += phonemes.len();
    }
    assert_eq!(ids.len(), 2, "expected both generated sentences");
    tracing::info!(target: "speech_measure",
        "windows={} word_segments={} ipa_segments={} phone_device_bytes={bytes}",
        ids.len(), counts.0, counts.1);
    let (_, result) = scheduler.submit(
        InferencePriority::Live,
        BacklogJobKind::LiveUtterance,
        "Synthetic unload",
        CancellationToken::new(),
        |host, _| Ok(host.unload_models()),
    )?;
    assert!(result.recv()??);
    scheduler.shutdown();
    let unloaded = residency.lock().unwrap();
    assert!(!unloaded.has_words() && !unloaded.phone_loaded);
    assert_eq!(unloaded.phone_device_bytes, None);
    Ok(())
}

#[test]
#[ignore = "exclusive CUDA access, native Whisper and PhoneticXeus packages, pinned synthetic speech required"]
fn native_words_and_ipa_remain_available_when_the_only_writes_fail() -> Result<()> {
    use crate::live_microphone::recovery::RecoveryQueue;
    use crate::live_microphone::recovery::StreamState;
    let samples = synthetic_utterance()?;
    let root = tempfile::tempdir()?;
    let home = AppHome(root.path().join("isolated"));
    let store = RecordingStore::new(home.as_ref());
    let words = PathBuf::from(std::env::var("TEAMY_TEST_WHISPER_PACK")?).canonicalize()?;
    let phones = PathBuf::from(std::env::var("TEAMY_TEST_PHONE_PACK")?).canonicalize()?;
    let queue = Arc::new(RecoveryQueue::default());
    queue.fault.hold(&["source-write", "pair"]);
    let state = Arc::new(Mutex::new(ModelResidencySummary::default()));
    let host = SharedModelHost::for_home(Arc::clone(&state), &home);
    let scheduler = Arc::new(PriorityInferenceScheduler::start_with_state(host)?);
    let capture = CaptureInput::new(LiveAudioSource::Microphone, move |_, sink| {
        let epoch = Utc::now();
        for (i, block) in samples.chunks(320).enumerate() {
            sink(block, 16_000, packet_sample_time(epoch, i * 320, 16_000)?)?;
        }
        Ok(())
    });
    let mut output = Vec::new();
    let opts = LiveTranscriptionOptions {
        engine: SpeechEngine::Whisper,
        cuda: CudaWhisperOptions::default(),
        chunk_ms: MicrophoneChunkMilliseconds::try_from(10_000).unwrap(),
        keep_recording: true,
        inactivity: None,
        transcript_file: None,
        studio_transcript_dir: Some((home.join("transcripts"), ["Mic".into(), "PC".into()])),
        telemetry: None,
        flush_signal: None,
        rotate_signal: None,
        recovery: Some(Arc::clone(&queue)),
        utterance_sequence: None,
    };
    CancellationToken::new().with_scope(|scope| {
        run_live_session_with_shared_scheduler(
            &store,
            &WhisperModelDir::from(words),
            &Recognition::WordsAndPhonemes(PhoneModelDir::from(phones)),
            &opts,
            &scope,
            vec![capture],
            &mut output,
            &scheduler,
        )
    })?;
    let models = state.lock().unwrap().clone();
    assert!(models.whisper_loaded && models.phone_loaded && !models.tinyasr_loaded);
    assert!(String::from_utf8(output)?.to_lowercase().contains("train"));
    let pending = queue.snapshot();
    assert_ne!(pending.pending.len(), 0);
    assert!(pending.pending.iter().all(|r| r.words == StreamState::Ready
        && r.phonemes == StreamState::Ready
        && r.can_flush
        && !r.can_retry
        && !r.source_saved));
    assert!(pending.pending.iter().any(|r| {
        let (results, _) = queue.local_detail(r.recording_id).unwrap();
        let (words, phones) = results.text();
        words.to_lowercase().contains("train") && !phones.trim().is_empty()
    }));
    scheduler.shutdown();
    queue.fault.hold(&[]);
    assert!(!queue.flush(None)?.unsaved());
    assert_eq!(store.list_recordings()?.len(), pending.pending.len());
    for item in pending.pending {
        assert!(
            store
                .recording_dir(item.recording_id)
                .join("phones.json")
                .is_file()
        );
    }
    Ok(())
}
