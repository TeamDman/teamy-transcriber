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
