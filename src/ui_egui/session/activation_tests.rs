//! Timed Studio overlay entry with a clocked fake microphone and a local-only app home.
mod probe;
mod shared_input;
use super::*;
use crate::ui_egui::hotkeys::SharedHotkeyState;
use crate::ui_egui::hotkeys::open_dictation_overlay;
use eyre::Result;
use eyre::ensure;
use probe::Probe;

fn retained(session: &SessionController) -> Result<Vec<f32>> {
    let paths: Vec<_> = session
        .lock()
        .timeline
        .iter()
        .filter_map(|event| {
            if let TimelineKind::AudioWindow(window) = &event.kind {
                window.wav_path.clone()
            } else {
                None
            }
        })
        .collect();
    let mut samples = Vec::new();
    for path in paths {
        let file = hound::WavReader::open(path)?;
        assert_eq!(file.spec().sample_rate, 16_000);
        samples.extend(
            file.into_samples::<f32>()
                .collect::<hound::Result<Vec<_>>>()?,
        );
    }
    Ok(samples)
}

fn reset_fixture(session: &mut SessionController) {
    session.poll();
    assert!(!session.is_running());
    let mut data = session.lock();
    data.clear_timeline();
    data.waveform_bins.clear();
    data.levels.clear();
}

fn run_one(
    session: &mut SessionController,
    mic: &Probe,
    settings: &SessionSettings,
    stall_ms: u64,
    scenario: &str,
) -> Result<()> {
    reset_fixture(session);
    let before = mic.starts.load(Ordering::Acquire);
    session.offer_overlay(settings);
    assert_eq!(mic.starts.load(Ordering::Acquire), before);
    let shared = Arc::new(Mutex::new(SharedHotkeyState::default()));
    let clock = Arc::new(crate::live_microphone::Activation::new());
    let start = mic.begin(&clock);
    open_dictation_overlay(
        &shared,
        session.studio(),
        session.rotate_signal(),
        "F23".to_owned(),
        Arc::clone(&clock),
    );
    let dispatch_us = start.elapsed().as_micros();
    assert!(session.is_running(), "the hotkey did not start capture");
    assert!(!shared.lock().unwrap().overlay.request_start_session);
    let mut wave = None;
    let mut draft = None;
    let mut recognized = None;
    let mut ticked = false;
    let mut ending = None;
    let mut stopped = false;
    let mut launch_us = 0;
    while start.elapsed() < Duration::from_secs(65) {
        if !ticked && start.elapsed() >= Duration::from_millis(stall_ms) {
            ticked = true;
            launch_us = start.elapsed().as_micros();
        }
        if ticked {
            session.poll();
        }
        {
            let data = session.lock();
            if !data.waveform_bins.is_empty() {
                wave.get_or_insert_with(|| start.elapsed().as_micros());
            }
            if !data.word_previews[0].is_empty() {
                draft.get_or_insert_with(|| start.elapsed().as_micros());
            }
            if !data.active_document().utterances.is_empty() || data.saving_text.is_some() {
                recognized.get_or_insert_with(|| start.elapsed().as_micros());
            }
        }
        if ticked && !session.is_running() {
            break;
        }
        if mic.done.load(Ordering::Acquire)
            && !stopped
            && ending.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(180)
        {
            clock.finish_input();
            stopped = true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    ensure!(!session.is_running(), "session did not drain");
    let error = session.lock().last_error.clone();
    ensure!(error.is_none(), "synthetic session failed: {error:?}");
    ensure!(!session.unsaved(), "unexpected pending fixture");
    assert_eq!(mic.starts.load(Ordering::Acquire), before + 1);
    let audio = retained(session)?;
    let lost = mic.missed.load(Ordering::Acquire);
    let expected = &mic.samples[lost..];
    let onset = audio.starts_with(&mic.samples[..5]);
    let point = |p: &std::sync::OnceLock<Duration>| p.get().map_or(0, Duration::as_micros);
    tracing::info!(
        target: "speech_measure",
        "activation case={scenario} dot={} ui_delay_ms={stall_ms} \
         dispatch_us={dispatch_us} tick_us={launch_us} subscription_us={} \
         first_frame_us={} wave_us={} draft_us={} recognized_us={} \
         lost_samples={lost} retained={} total={} onset={onset} request_us={} \
         input_us={} config_us={} consumed_us={} bins_us={} partial_us={} \
         local_us={} final_us={} peak_samples={}",
        cfg!(feature = "dot"),
        mic.subscribed_us.load(Ordering::Acquire),
        mic.first_us.load(Ordering::Acquire),
        wave.unwrap_or_default(),
        draft.unwrap_or_default(),
        recognized.unwrap_or_default(),
        audio.len(),
        mic.samples.len(),
        point(&clock.requested),
        point(&clock.first_packet),
        point(&clock.checked),
        point(&clock.consumed),
        point(&clock.waveform),
        point(&clock.partial),
        point(&clock.recognition),
        point(&clock.finalized),
        clock.peak_samples.load(Ordering::Acquire),
    );
    assert_eq!(session.lock().sharing_status(), (false, 0));
    if settings.mode.includes_words() {
        assert_complete_words(session);
    }
    validate_audio(&clock, settings, lost, onset, &audio, expected)
}

// Generated Microsoft David sentence from tools/synthetic-speech.ps1.
// Compare actual recognized speech, including with recording disabled.
fn assert_complete_words(session: &SessionController) {
    let data = session.lock();
    let spoken = data
        .active_document()
        .utterances
        .iter()
        .map(|u| u.words.as_str())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    assert!(
        spoken.contains("sun")
            && spoken.contains("rain")
            && spoken.contains("station")
            && spoken.contains("train")
            && spoken.contains("home"),
        "missing beginning, middle or end of generated sentence"
    );
    assert_eq!(spoken.matches("station").count(), 1);
    assert_eq!(spoken.matches("home").count(), 1);
}

fn validate_audio(
    clock: &crate::live_microphone::Activation,
    settings: &SessionSettings,
    lost: usize,
    onset: bool,
    audio: &[f32],
    expected: &[f32],
) -> Result<()> {
    ensure!(
        lost == 0 && (onset || !settings.keep_recording),
        "lost {lost} onset samples or missed distinctive marker"
    );
    assert!(clock.ended.load(Ordering::Acquire));
    assert!(clock.first_packet.get().is_some() && clock.waveform.get().is_some());
    assert!(!clock.pressure.load(Ordering::Acquire));
    if settings.mode.includes_words() {
        assert!(
            clock.partial.get().is_some()
                && clock.recognition.get().is_some()
                && clock.finalized.get().is_some()
        );
    }
    assert!(!clock.listening());
    assert!(clock.visible.get().is_none());
    if !settings.keep_recording {
        ensure!(audio.is_empty(), "unrequested saved audio");
        return Ok(());
    }
    ensure!(
        audio.len() == expected.len(),
        "retained length {} vs expected {}",
        audio.len(),
        expected.len()
    );
    ensure!(
        audio
            .iter()
            .zip(expected)
            .all(|(a, b)| a.to_bits() == b.to_bits()),
        "PCM content changed"
    );

    Ok(())
}

async fn exercise(
    samples: Vec<f32>,
    mode: StudioMode,
    rounds: usize,
    stall: u64,
    keep: bool,
) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = AppHome(temp.path().join("app"));
    let cache = CacheHome(temp.path().join("cache"));
    if mode.includes_words() {
        let package = std::env::var("TEAMY_TEST_TINYASR_PACK")?;
        crate::speech::configure(
            &home,
            &cache,
            SpeechEngine::Tinyasr,
            Some(&package),
            Some("cpu"),
            None,
            true,
        )?;
    }
    let driver = Arc::new(Probe::new(samples));
    let daemon = DaemonHost::start_with_driver(
        home.clone(),
        cache.clone(),
        15,
        CancellationToken::new(),
        Arc::<Probe>::clone(&driver),
    )
    .await?;
    let mut session = SessionController::with_daemon(
        home,
        cache,
        CudaWhisperOptions::default(),
        Arc::clone(&daemon),
    );
    let settings = SessionSettings {
        mode,
        listen_only_in_overlay: true,
        keep_recording: keep,
        keep_transcripts: keep && mode.includes_words(),
        computer_audio: false,
        chunk_ms: crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds::try_from(
            10_000,
        )
        .unwrap(),
        ..Default::default()
    };
    let outcome = (|| -> Result<()> {
        for i in 0..rounds {
            let name = if !mode.includes_words() {
                "overlay-only"
            } else if i % 2 == 0 {
                if i != 0 {
                    assert!(session.unload_models());
                }
                assert!(!session.models_loaded());
                if keep { "cold-model" } else { "vad-cold" }
            } else {
                assert!(session.models_loaded());
                if keep { "resident" } else { "vad-resident" }
            };
            run_one(&mut session, &driver, &settings, stall, name)?;
        }
        Ok(())
    })();
    session.shutdown(Duration::from_secs(5));
    daemon.request_shutdown("end of synthetic activation test");
    daemon.wait_for_shutdown().await;
    outcome
}

#[tokio::test]
async fn overlay_activation_preserves_the_first_and_last_frames_across_a_late_ui_tick() -> Result<()>
{
    let _guard = fixture_log();
    exercise(vec![0.125; 16_000], StudioMode::MonitorOnly, 1, 700, true).await
}

#[cfg(windows)]
#[tokio::test]
async fn overlay_activation_windows_f23_toggles_capture_without_a_studio_frame() -> Result<()> {
    use crate::ui_egui::hotkeys::OverlayPhase;
    use crate::ui_egui::hotkeys::simulate_f23;
    let temp = tempfile::tempdir()?;
    let home = AppHome(temp.path().join("app"));
    let cache = CacheHome(temp.path().join("cache"));
    let driver = Arc::new(Probe {
        from_subscription: true,
        ..Probe::new(vec![-0.125; 3200])
    });
    let daemon = DaemonHost::start_with_driver(
        home.clone(),
        cache.clone(),
        15,
        CancellationToken::new(),
        Arc::<Probe>::clone(&driver),
    )
    .await?;
    let mut session = SessionController::with_daemon(
        home,
        cache,
        CudaWhisperOptions::default(),
        Arc::clone(&daemon),
    );
    let settings = SessionSettings {
        mode: StudioMode::MonitorOnly,
        listen_only_in_overlay: true,
        keep_recording: true,
        keep_transcripts: false,
        computer_audio: false,
        private: true,
        ..Default::default()
    };
    session.offer_overlay(&settings);
    let shared = Arc::new(Mutex::new(SharedHotkeyState::default()));
    assert_eq!(driver.starts.load(Ordering::Acquire), 0);
    // Do it twice with the same main window deliberately never ticked.
    for turn in 1..=2 {
        driver.done.store(false, Ordering::Release);
        simulate_f23(&shared, &session);
        assert!(session.is_running());
        let clock = shared.lock().unwrap().overlay.activation.clone().unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !driver.done.load(Ordering::Acquire) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(clock.listening());
        assert!(session.lock().is_private());
        assert!(!session.lock().waveform_bins.is_empty());
        simulate_f23(&shared, &session);
        while shared.lock().unwrap().overlay.phase != OverlayPhase::Hidden && Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(shared.lock().is_ok_and(|state| {
            state.overlay.phase == OverlayPhase::Hidden
                && state
                    .last_feedback
                    .as_ref()
                    .is_some_and(|feedback| feedback.ok)
                && !state.overlay.dot_armed
        }));
        assert_eq!(driver.starts.load(Ordering::Acquire), turn);
        assert_eq!(retained(&session)?, driver.samples.repeat(turn));
        assert!(clock.ended.load(Ordering::Acquire));
        assert_eq!(session.lock().sharing_status(), (false, 0));
    }
    session.poll();
    session.shutdown(Duration::from_secs(5));
    daemon.request_shutdown("end of private fixture");
    daemon.wait_for_shutdown().await;
    Ok(())
}

#[test]
fn overlay_activation_retention_commands_withdraw_stale_settings() -> Result<()> {
    let root = tempfile::tempdir()?;
    let session = SessionController::new(
        AppHome(root.path().join("app")),
        CacheHome(root.path().join("cache")),
        CudaWhisperOptions::default(),
    );
    let mut settings = SessionSettings {
        keep_recording: true,
        keep_transcripts: true,
        ..Default::default()
    };
    session.offer_overlay(&settings);
    assert!(session.lock().overlay_offer.is_some());
    session.toggle_retention(&mut settings.keep_recording);
    assert!(session.lock().overlay_offer.is_none());
    assert!(!settings.keep_recording);
    session.offer_overlay(&settings);
    session.toggle_retention(&mut settings.keep_transcripts);
    assert!(session.lock().overlay_offer.is_none());
    assert!(!settings.keep_transcripts);
    session.offer_overlay(&settings);
    assert!(
        session
            .lock()
            .overlay_offer
            .as_ref()
            .is_some_and(|offer| offer.settings == settings)
    );
    assert!(!session.is_running());
    Ok(())
}

#[tokio::test]
async fn overlay_activation_denied_launch_has_no_offer_and_no_worker() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = AppHome(tmp.path().join("app"));
    let cache = CacheHome(tmp.path().join("cache"));
    let driver = Arc::new(Probe::new(vec![0.; 160]));
    let daemon = DaemonHost::start_with_driver(
        home.clone(),
        cache.clone(),
        15,
        CancellationToken::new(),
        Arc::<Probe>::clone(&driver),
    )
    .await?;
    let mut session = SessionController::with_daemon(
        home,
        cache,
        CudaWhisperOptions::default(),
        Arc::clone(&daemon),
    );
    let settings = SessionSettings {
        mode: StudioMode::MonitorOnly,
        computer_audio: false,
        ..Default::default()
    };
    session.offer_overlay(&settings);
    assert!(session.lock().overlay_offer.is_some());
    session.disable_capture();
    session.offer_overlay(&settings);
    assert!(session.lock().overlay_offer.is_none());
    let clock = Arc::new(crate::live_microphone::Activation::new());
    assert!(
        session
            .start_overlay(&settings, Some(Arc::clone(&clock)))
            .is_err()
    );
    assert!(clock.ended.load(Ordering::Acquire));
    assert!(!session.is_running());
    assert!(!clock.listening());
    assert_eq!(session.lock().sharing_status(), (false, 0));
    assert_eq!(driver.starts.load(Ordering::Acquire), 0);
    session.shutdown(Duration::from_secs(3));
    daemon.request_shutdown("disabled fixture stopped");
    daemon.wait_for_shutdown().await;
    Ok(())
}

fn fixture_log() -> tracing::subscriber::DefaultGuard {
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("speech_measure=info")
        .with_writer(std::io::stderr)
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_level(false)
        .finish();
    tracing::subscriber::set_default(subscriber)
}

#[tokio::test]
#[ignore = "paced overlay timing on a synthetic device"]
async fn measure_overlay_activation() -> Result<()> {
    let _guard = fixture_log();
    exercise(vec![0.125; 3_200], StudioMode::MonitorOnly, 10, 0, true).await?;
    exercise(vec![0.125; 16_000], StudioMode::MonitorOnly, 5, 700, true).await
}

#[cfg(feature = "tinyasr-cpu")]
#[tokio::test]
#[ignore = "paced overlay timing with pinned English TinyASR and generated synthetic audio"]
async fn measure_overlay_activation_with_resident_and_cold_cpu_models() -> Result<()> {
    use crate::live_microphone::synthetic_cpu::synthetic_utterance;
    let _guard = fixture_log();
    let mut samples = synthetic_utterance()?;
    samples.resize(samples.len() + 16_000, 0.);
    exercise(samples.clone(), StudioMode::Words, 8, 0, true).await?;
    exercise(samples, StudioMode::Words, 2, 700, false).await
}
