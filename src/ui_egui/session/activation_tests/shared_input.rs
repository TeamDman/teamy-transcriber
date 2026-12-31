//! Synthetic shared device can deliberately publish a packet spanning the
//! hotkey, including already-captured samples that belong to another lease.
use super::*;
use crate::daemon::AudioChunkPublisher;
use crate::daemon::CapturedAudioChunk;
use crate::daemon::MicCaptureDriver;
use crate::live_microphone::Activation;
use crate::ui_egui::headless::click_private_setting;
use std::path::Path;
use std::sync::mpsc;

struct ManualMic(mpsc::Sender<AudioChunkPublisher>);

impl MicCaptureDriver for ManualMic {
    fn start_capture(
        &self,
        _key: MicDeviceKey,
        cancellation: CancellationToken,
        publish: AudioChunkPublisher,
    ) -> Result<JoinHandle<()>> {
        self.0
            .send(publish)
            .map_err(|_closed| eyre::eyre!("fixture stopped"))?;
        Ok(std::thread::spawn(move || {
            while !cancellation.is_cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }))
    }
}

fn packet(at: DateTime<Utc>, first_frame: Instant, samples: Vec<f32>) -> CapturedAudioChunk {
    CapturedAudioChunk {
        first_frame,
        captured_at: at,
        samples: Arc::from(samples),
        sample_rate: 16_000,
    }
}

fn wait_for(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(6);
    while !predicate() {
        assert!(
            Instant::now() < deadline,
            "synthetic microphone did not advance"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn private_handoff(
    session: &mut SessionController,
    settings: &SessionSettings,
    shared: &Mutex<SharedHotkeyState>,
    clock: &Arc<Activation>,
) -> Result<()> {
    // The shortcut arrived between the real checkbox click and publication
    // of the new settings. No regular capture may have started in that span.
    assert!(shared.lock().unwrap().overlay.request_start_session);
    assert!(!session.is_running());
    assert!(settings.private);
    session
        .start_overlay(settings, Some(Arc::clone(clock)))
        .map_err(eyre::Error::msg)?;
    assert!(session.lock().is_private());
    Ok(())
}

fn publish_before_subscription(publish: &AudioChunkPublisher) {
    // No subscriber should see this previous packet, even if Studio attaches later.
    publish(packet(
        Utc::now() - TimeDelta::milliseconds(20),
        Instant::now()
            .checked_sub(Duration::from_millis(20))
            .unwrap(),
        vec![0.75; 160],
    ));
}

fn publish_onset(publish: &AudioChunkPublisher, at: DateTime<Utc>, key: Instant, continuous: bool) {
    if continuous {
        publish(packet(at, key, vec![-0.125; 80]));
    } else {
        publish(packet(
            at - TimeDelta::milliseconds(15),
            key.checked_sub(Duration::from_millis(15)).unwrap(),
            vec![0.875; 160],
        ));
        // The initial 80 frames predate key-down. Never persist or meter these.
        publish(packet(
            at - TimeDelta::milliseconds(5),
            key.checked_sub(Duration::from_millis(5)).unwrap(),
            [vec![0.75; 80], vec![-0.125; 80]].concat(),
        ));
    }
    publish(packet(
        at + TimeDelta::milliseconds(5),
        key + Duration::from_millis(5),
        vec![0.125; 3200],
    ));
}

fn assert_retained(session: &SessionController, root: &Path, continuous: bool) -> Result<()> {
    assert!(session.lock().last_error.is_none());
    if !continuous {
        let app = root.join("app");
        assert!(
            !app.join("recordings").try_exists()?
                || RecordingStore::new(&app).list_recordings()?.is_empty()
        );
        assert_eq!(
            RecordingStore::new(app.join("private"))
                .list_recordings()?
                .len(),
            1
        );
    }
    assert_eq!(
        retained(session)?,
        [vec![-0.125; 80], vec![0.125; 3200], vec![-0.5; 1]].concat()
    );
    Ok(())
}

fn assert_authorized_meter(session: &SessionController) {
    // Only the authorized 0.125 onset may reach the meter. The louder
    // 0.875 and 0.75 pre-key samples would raise its peak and RMS.
    let meter = session.lock().levels.front().unwrap().clone();
    let expected_dbfs = 20.0 * 0.125_f32.log10();
    assert!((meter.peak_dbfs - expected_dbfs).abs() < 0.01);
    assert!((meter.rms_dbfs - expected_dbfs).abs() < 0.01);
}

async fn shared_input(continuous: bool, utc_skew: TimeDelta) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = AppHome(temp.path().join("app"));
    let cache = CacheHome(temp.path().join("cache"));
    let (tx, opened) = mpsc::channel();
    let daemon = DaemonHost::start_with_driver(
        home.clone(),
        cache.clone(),
        15,
        CancellationToken::new(),
        Arc::new(ManualMic(tx)),
    )
    .await?;
    let mux = daemon.multiplexer();
    let notebook = mux.acquire_session(
        MicDeviceKey::new(None),
        MicSessionKind::CtmpListen,
        "fixture",
        "monitor",
    )?;
    let publish = opened.recv_timeout(Duration::from_secs(2))?;
    let mut session = SessionController::with_daemon(
        home,
        cache,
        CudaWhisperOptions::default(),
        Arc::clone(&daemon),
    );
    let mut settings = SessionSettings {
        mode: StudioMode::MonitorOnly,
        listen_only_in_overlay: !continuous,
        keep_recording: true,
        keep_transcripts: false,
        computer_audio: false,
        ..Default::default()
    };
    publish_before_subscription(&publish);
    if continuous {
        session.start(&settings).map_err(eyre::Error::msg)?;
        session.toggle_retention(&mut settings.keep_recording);
        assert!(settings.keep_recording);
        wait_for(|| mux.active_session_count() == 2);
    } else {
        session.offer_overlay(&settings);
        assert!(session.lock().overlay_offer.is_some());
        click_private_setting(&session, &mut settings)?;
        assert!(session.lock().overlay_offer.is_none());
        assert_eq!(mux.active_session_count(), 1);
    }
    let shared = Arc::new(Mutex::new(SharedHotkeyState::default()));
    let clock = Arc::new(Activation::new());
    open_dictation_overlay(
        &shared,
        session.studio(),
        session.rotate_signal(),
        "F23".into(),
        Arc::clone(&clock),
    );
    if !continuous {
        private_handoff(&mut session, &settings, &shared, &clock)?;
    }
    wait_for(|| mux.active_session_count() == 2);
    let at = clock.opened_utc + utc_skew;
    publish_onset(&publish, at, clock.start, continuous);
    wait_for(|| clock.listening() && !session.lock().levels.is_empty());
    assert_authorized_meter(&session);
    publish(packet(
        at + TimeDelta::milliseconds(205),
        clock.start + Duration::from_millis(205),
        vec![-0.5; 1],
    ));
    shared.lock().unwrap().overlay.close();
    if continuous {
        assert!(session.is_running());
        assert_eq!(mux.active_session_count(), 2);
        assert!(!clock.input_stop.is_cancelled());
        session.stop();
    }
    wait_for(|| {
        session.poll();
        !session.is_running()
    });
    assert_retained(&session, temp.path(), continuous)?;
    assert!(
        opened.try_recv().is_err(),
        "second physical listener started"
    );
    assert_eq!(mux.active_session_count(), 1);
    assert!(!notebook.cancellation_token().is_cancelled());
    assert_eq!(session.lock().sharing_status(), (false, 0));
    notebook.release("synthetic input complete");
    session.shutdown(Duration::from_secs(2));
    daemon.request_shutdown("shared fixture stopped");
    daemon.wait_for_shutdown().await;
    Ok(())
}

#[tokio::test]
async fn overlay_activation_shared_master_trims_part_of_a_packet_and_drains_its_exact_tail()
-> Result<()> {
    for seconds in [-3, 0, 3] {
        shared_input(false, TimeDelta::seconds(seconds)).await?;
    }
    Ok(())
}

#[tokio::test]
async fn overlay_activation_existing_studio_input_is_neither_duplicated_nor_cancelled() -> Result<()>
{
    shared_input(true, TimeDelta::zero()).await
}
