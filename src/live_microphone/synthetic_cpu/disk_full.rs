//! Real CPU inference, synthetic input only. All injected errors belong to
//! this fixture's owner, never the application directory or a global hook.
use super::*;
use crate::live_microphone::recovery::RecoveryQueue;

fn recognize_fixture(
    standalone: bool,
    store: &RecordingStore,
    model: &WhisperModelDir,
    opts: &LiveTranscriptionOptions,
) -> Result<Vec<u8>> {
    let speech = synthetic_utterance()?;
    let input = CaptureInput::new(LiveAudioSource::Microphone, move |_, sink| {
        let stamp = Utc::now();
        for (i, chunk) in speech.chunks(320).enumerate() {
            sink(chunk, 16_000, packet_sample_time(stamp, i * 320, 16_000)?)?;
        }
        Ok(())
    });
    let mut output = Vec::new();
    CancellationToken::new().with_scope(|scope| -> Result<()> {
        if standalone {
            run_live_session_with_cache(
                store,
                model,
                &Recognition::Words,
                opts,
                &scope,
                vec![input],
                &mut output,
                None,
            )?;
        } else {
            let stats = Arc::new(Mutex::new(ModelResidencySummary::default()));
            let host = Arc::new(PriorityInferenceScheduler::start_shared(Arc::clone(
                &stats,
            ))?);
            run_live_session_with_shared_scheduler(
                store,
                model,
                &Recognition::Words,
                opts,
                &scope,
                vec![input],
                &mut output,
                &host,
            )?;
            assert!(stats.lock().unwrap().tinyasr_loaded);
            host.shutdown();
        }
        Ok(())
    })?;
    Ok(output)
}

#[test]
#[ignore = "pinned English INT4 and SHA-verified synthetic fixture required"]
fn real_speech_under_disk_full_is_visible_then_flushes_without_another_model_or_output()
-> Result<()> {
    let dir = PathBuf::from(std::env::var("TEAMY_TEST_TINYASR_PACK")?).canonicalize()?;
    let model = WhisperModelDir::from(dir);
    for standalone in [true, false] {
        let home = tempfile::tempdir()?;
        let store = RecordingStore::new(home.path());
        let memory = Arc::new(RecoveryQueue::default());
        memory.fault.hold(&["source-create", "pair"]);
        let observed = Arc::new(Mutex::new(Vec::new()));
        let trace = Arc::clone(&observed);
        let opts = LiveTranscriptionOptions {
            engine: SpeechEngine::Tinyasr,
            cuda: CudaWhisperOptions::default(),
            chunk_ms: MicrophoneChunkMilliseconds::try_from(10_000).unwrap(),
            keep_recording: true,
            inactivity: None,
            transcript_file: None,
            studio_transcript_dir: Some((
                home.path().join("transcripts"),
                ["Mic".into(), "PC".into()],
            )),
            telemetry: Some(Arc::new(move |event| match event {
                LiveTelemetryEvent::WindowRecognized {
                    recording_id, text, ..
                } if !text.is_empty() => {
                    trace.lock().unwrap().push((recording_id, false, text));
                }
                LiveTelemetryEvent::WindowTranscribed {
                    recording_id,
                    local_only,
                    words,
                    retained,
                    ..
                } => {
                    assert!(local_only && !retained);
                    for (_, text) in words {
                        trace.lock().unwrap().push((recording_id, true, text));
                    }
                }
                _ => {}
            })),
            flush_signal: None,
            rotate_signal: None,
            recovery: Some(Arc::clone(&memory)),
            utterance_sequence: None,
        };
        let output = recognize_fixture(standalone, &store, &model, &opts)?;
        let events = observed.lock().unwrap().clone();
        assert!(
            events
                .iter()
                .any(|(_, done, s)| !*done && s.to_lowercase().contains("train"))
        );
        assert_eq!(
            events
                .iter()
                .filter(|(_, done, s)| *done && s.to_lowercase().contains("train"))
                .count(),
            1
        );
        assert_eq!(
            String::from_utf8(output)?
                .to_lowercase()
                .matches("train")
                .count(),
            1
        );
        assert_eq!(store.list_recordings()?.len(), 0);
        let pending = memory.snapshot();
        assert!(pending.unsaved() && pending.pcm_bytes > 0);
        assert_eq!(pending.pending_journals, 1);
        assert!(
            pending
                .pending
                .iter()
                .all(|item| item.can_flush && !item.can_retry && !item.source_saved)
        );
        assert!(memory.flush(None)?.unsaved());
        memory.fault.hold(&[]);
        assert!(!memory.flush(None)?.unsaved());
        assert!(!memory.flush(None)?.unsaved());
        assert_eq!(&*observed.lock().unwrap(), &events);
        assert_eq!(store.list_recordings()?.len(), pending.pending.len());
        let paths = std::fs::read_dir(home.path().join("transcripts"))?
            .collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(paths.len(), 2);
        for path in paths {
            assert_eq!(
                std::fs::read_to_string(path.path())?
                    .to_lowercase()
                    .matches("train")
                    .count(),
                1
            );
        }
    }
    Ok(())
}
