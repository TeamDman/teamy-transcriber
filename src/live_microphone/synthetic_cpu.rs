//! Opt-in qualification of the actual Studio producer and consumer, with a generated WAV as the only input.
mod disk_full;
mod phones;
mod soak;
use super::*;
use crate::daemon::ModelResidencySummary;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use sha2::Digest;

pub(crate) fn synthetic_utterance() -> Result<Vec<f32>> {
    let wav = PathBuf::from(std::env::var("TEAMY_TEST_SAPI_FIXTURES")?).join("ordinary.wav");
    ensure!(
        format!("{:x}", sha2::Sha256::digest(std::fs::read(&wav)?))
            == "f8530fc4df580da1341a34b2249a5789b682a54600023227bf6a4066ba8e9a54",
        "expected the generated Microsoft David fixture"
    );
    Ok(crate::transcription::read_normalized_wav(&wav)?)
}

#[test]
#[ignore = "pinned English weights and SHA-verified speech fixture required"]
#[expect(
    clippy::too_many_lines,
    reason = "the fixture follows one model lease through setup, streaming, verification and release"
)]
fn studio_uses_one_cpu_model_for_drafts_vad_and_final_output() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = RecordingStore::new(root.path());
    let dir = PathBuf::from(std::env::var("TEAMY_TEST_TINYASR_PACK")?).canonicalize()?;
    let model_dir = WhisperModelDir::from(dir.clone());
    let samples = synthetic_utterance()?;
    let residency = Arc::new(Mutex::new(ModelResidencySummary::default()));
    let scheduler = Arc::new(PriorityInferenceScheduler::start_shared(Arc::clone(
        &residency,
    ))?);
    let previews = Arc::new(AtomicUsize::new(0));
    let finals = Arc::new(Mutex::new(Vec::<String>::new()));
    let notices = Arc::clone(&previews);
    let visible = Arc::new(Mutex::new(None));
    let latest = Arc::clone(&visible);
    let completed = Arc::clone(&finals);
    let options = LiveTranscriptionOptions {
        engine: SpeechEngine::Tinyasr,
        cuda: CudaWhisperOptions::default(),
        chunk_ms: MicrophoneChunkMilliseconds::try_from(10_000).unwrap(),
        keep_recording: false,
        inactivity: None,
        transcript_file: None,
        studio_transcript_dir: None,
        telemetry: Some(Arc::new(move |event| match event {
            LiveTelemetryEvent::WordPreview { text, .. } => {
                if !text.is_empty() {
                    notices.fetch_add(1, Ordering::Relaxed);
                }
                *latest.lock().unwrap() = Some(text);
            }
            LiveTelemetryEvent::WindowTranscribed {
                words, phonemes, ..
            } => {
                assert!(phonemes.is_empty(), "word-only CPU session invented IPA");
                completed
                    .lock()
                    .unwrap()
                    .extend(words.into_iter().map(|(_, text)| text));
            }
            _ => {}
        })),
        flush_signal: None,
        rotate_signal: None,
        recovery: None,
        utterance_sequence: None,
    };
    let try_unload = || -> Result<bool> {
        let (_, reply) = scheduler.submit(
            InferencePriority::Live,
            BacklogJobKind::LiveUtterance,
            "Synthetic ownership check",
            CancellationToken::new(),
            |host, _| Ok(host.unload_models()),
        )?;
        reply.recv()?
    };
    let original = options.word_options(&model_dir);
    let guard = LiveWordLease::acquire(&scheduler, original.clone(), CancellationToken::new())?;
    let second = LiveWordLease::acquire(&scheduler, original.clone(), CancellationToken::new())?;
    assert!(Arc::ptr_eq(
        guard.tiny.as_ref().unwrap(),
        second.tiny.as_ref().unwrap()
    ));
    assert!(Arc::ptr_eq(&guard.options, &second.options));
    let mut competing = original.clone();
    competing.engine = SpeechEngine::Whisper;
    assert!(LiveWordLease::acquire(&scheduler, competing, CancellationToken::new()).is_err());
    assert!(!try_unload()?);
    drop(second);

    let capture = CaptureInput::new(LiveAudioSource::Microphone, move |_, sink| {
        let timestamp = Utc::now();
        let clock = Instant::now();
        for (i, block) in samples.chunks(320).enumerate() {
            let time = Duration::from_millis(u64::try_from(i)? * 20);
            std::thread::sleep(time.saturating_sub(clock.elapsed()));
            sink(
                block,
                16_000,
                packet_sample_time(timestamp, i * 320, 16_000)?,
            )?;
        }
        Ok(())
    });
    let mut output = Vec::new();
    CancellationToken::new().with_scope(|scope| {
        run_live_session_with_shared_scheduler(
            &store,
            &model_dir,
            &Recognition::Words,
            &options,
            &scope,
            vec![capture],
            &mut output,
            &scheduler,
        )
    })?;
    let report = residency.lock().unwrap().clone();
    assert!(
        report.tinyasr_loaded
            && report.vad_loaded
            && !report.whisper_loaded
            && !report.phone_loaded
    );
    assert!(previews.load(Ordering::Relaxed) > 0);
    assert_eq!(
        visible.lock().unwrap().as_deref(),
        Some(""),
        "stopped source still has a draft"
    );
    let finalized = finals.lock().unwrap().join(" ").to_lowercase();
    assert!(
        finalized.contains("station") && finalized.contains("train"),
        "missing synthesized tail: {finalized}"
    );
    assert_eq!(
        String::from_utf8(output)?
            .to_lowercase()
            .matches("train")
            .count(),
        1
    );
    assert_eq!(store.list_recordings()?.len(), 0);
    let previous = Arc::downgrade(guard.tiny.as_ref().unwrap());
    drop(guard);

    // A broken replacement cannot poison or evict the healthy resident model.
    let mut broken = original.clone();
    broken.model_dir = root.path().join("missing");
    assert!(LiveWordLease::acquire(&scheduler, broken, CancellationToken::new()).is_err());
    let reused = LiveWordLease::acquire(&scheduler, original, CancellationToken::new())?;
    assert!(Arc::ptr_eq(
        &previous.upgrade().unwrap(),
        reused.tiny.as_ref().unwrap()
    ));
    drop(reused);
    assert!(try_unload()?);
    assert!(previous.upgrade().is_none());
    scheduler.shutdown();
    Ok(())
}

struct NoDevice;

impl crate::daemon::MicCaptureDriver for NoDevice {
    fn start_capture(
        &self,
        _: crate::daemon::MicDeviceKey,
        _: CancellationToken,
        _: crate::daemon::AudioChunkPublisher,
    ) -> Result<JoinHandle<()>> {
        Err(eyre::eyre!(
            "a prepared window must never start capture on the daemon"
        ))
    }
}

#[tokio::test]
#[ignore = "pinned English weights, SHA-verified fixture and isolated local IPC required"]
#[expect(
    clippy::too_many_lines,
    reason = "the fixture follows one model lease through setup, streaming, verification and release"
)]
async fn playback_and_attached_studio_share_pcm_without_opening_devices() -> Result<()> {
    use crate::daemon::DaemonHost;
    use crate::paths::AppHome;
    use crate::paths::CacheHome;
    let root = tempfile::tempdir()?;
    let home = AppHome(root.path().join("app"));
    let cache = CacheHome(root.path().join("cache"));
    let host = DaemonHost::start_with_driver(
        home.clone(),
        cache,
        15,
        CancellationToken::new(),
        Arc::new(NoDevice),
    )
    .await?;
    let observer = Arc::clone(&host);
    let checked = tokio::task::spawn_blocking(move || {
        CancellationToken::new().with_scope(|primary| -> Result<()> {
            let store = RecordingStore::new(home.as_ref());
            let package = WhisperModelDir::from(
                PathBuf::from(std::env::var("TEAMY_TEST_TINYASR_PACK")?).canonicalize()?,
            );
            let memory = Arc::new(recovery::RecoveryQueue::default());
            let mut options = LiveTranscriptionOptions {
                engine: SpeechEngine::Tinyasr,
                cuda: CudaWhisperOptions::default(),
                chunk_ms: MicrophoneChunkMilliseconds::try_from(10_000).unwrap(),
                keep_recording: true,
                inactivity: None,
                transcript_file: None,
                studio_transcript_dir: None,
                telemetry: None,
                flush_signal: None,
                rotate_signal: None,
                recovery: None,
                utterance_sequence: None,
            };
            let other = WindowClient::connect(
                &home,
                None,
                options.engine,
                &package,
                &Recognition::Words,
                options.cuda,
                &primary,
            )?
            .ok_or_else(|| eyre::eyre!("no window client"))?;
            assert!(observer.has_active_work());
            let _rejection = observer.unload_idle_models().unwrap_err();
            let local = LiveModelCache::for_home(&home);
            for studio in [false, true] {
                if studio {
                    memory.fault.hold(&["source-create"]);
                    options.recovery = Some(Arc::clone(&memory));
                    local.load_for_test();
                    assert!(local.is_loaded());
                }
                let samples = synthetic_utterance()?;
                let checking = Arc::clone(&observer);
                let capture = CaptureInput::new(LiveAudioSource::Playback, move |_, sink| {
                    let status = checking.status_snapshot();
                    assert_eq!(status.window_streams, 2);
                    assert!(
                        status.models.tinyasr_loaded
                            && !status.models.whisper_loaded
                            && !status.models.phone_loaded
                    );
                    assert_eq!(status.active_leases.len(), 0);
                    let stamp = Utc::now();
                    for (i, block) in samples.chunks(320).enumerate() {
                        sink(block, 16_000, packet_sample_time(stamp, i * 320, 16_000)?)?;
                    }
                    Ok(())
                });
                let mut output = Vec::new();
                CancellationToken::new().with_scope(|scope| {
                    if studio {
                        run_live_session_with_cache(
                            &store,
                            &package,
                            &Recognition::Words,
                            &options,
                            &scope,
                            vec![capture],
                            &mut output,
                            Some(&local),
                        )
                    } else {
                        let remote = WindowClient::connect(
                            &home,
                            None,
                            options.engine,
                            &package,
                            &Recognition::Words,
                            options.cuda,
                            &scope,
                        )?;
                        transcribe(
                            &store,
                            &package,
                            &Recognition::Words,
                            &options,
                            &scope,
                            vec![capture],
                            &mut output,
                            remote,
                        )
                    }
                })?;
                assert_eq!(
                    String::from_utf8(output)?
                        .to_lowercase()
                        .matches("train")
                        .count(),
                    1
                );
                if studio {
                    let queued = memory.snapshot();
                    assert!(
                            queued.unsaved()
                                && queued
                                    .pending
                                    .iter()
                                    .all(|r| !r.source_saved
                                        && r.words == recovery::StreamState::Ready)
                        );
                    memory.fault.hold(&[]);
                    assert!(!memory.flush(None)?.unsaved());
                }
                assert!(!local.is_loaded());
                // No polling. The next session must be able to switch immediately.
                assert_eq!(observer.status_snapshot().window_streams, 1);
            }
            let kept = store.list_recordings()?;
            assert_ne!(kept.len(), 0);
            let error = other.words(kept[0].id).unwrap_err();
            assert!(error.to_string().contains("not a pending"), "{error}");
            Ok(())
        })
    })
    .await?;
    let released = !host.has_active_work() && host.unload_idle_models()?;
    host.request_shutdown("fixture complete");
    host.wait_for_shutdown().await;
    checked?;
    assert!(released);
    Ok(())
}
