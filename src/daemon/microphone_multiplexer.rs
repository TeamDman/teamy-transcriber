use super::captured_audio_chunk::CapturedAudioChunk;
use super::mic_capture_driver::LiveMicCaptureDriver;
use super::mic_capture_driver::MicCaptureDriver;
use super::mic_device_key::MicDeviceKey;
use super::mic_lease_info::MicLeaseInfo;
use super::mic_session_kind::MicSessionKind;
use super::mic_session_lease::MicSessionLease;
use super::session_event::SessionEvent;
use super::session_id::SessionId;
use super::session_info::SessionInfo;
use chrono::SecondsFormat;
use chrono::Utc;
use eyre::Result;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread::JoinHandle;
use teamy_cancellation::CancellationToken;
use tokio::sync::broadcast;

/// Broadcast channel depth for shared PCM packets (~5 seconds at 10 ms packets).
const AUDIO_BROADCAST_CAPACITY: usize = 512;
/// Broadcast channel depth for attuned session event observers.
const EVENT_BROADCAST_CAPACITY: usize = 256;

struct ActiveMicEntry {
    master_token: CancellationToken,
    capture_thread: Option<JoinHandle<()>>,
    audio_tx: broadcast::Sender<CapturedAudioChunk>,
    lease_count: usize,
    started_at: String,
}

struct ActiveSessionEntry {
    info: SessionInfo,
    session_token: CancellationToken,
    event_tx: broadcast::Sender<SessionEvent>,
}

#[derive(Default)]
struct MultiplexerState {
    mics: HashMap<MicDeviceKey, ActiveMicEntry>,
    sessions: HashMap<SessionId, ActiveSessionEntry>,
}

/// Coordinates at most one OS capture listener per microphone device across independent sessions.
///
/// Sessions attach via [`Self::acquire_session`], each receiving an independent [`SessionId`],
/// cancellation token, PCM broadcast receiver, and attunable event stream. Stopping one session
/// never interrupts sibling sessions on the same microphone; the OS capture listener stops
/// cleanly only when the final lease on that device drops.
pub struct MicrophoneMultiplexer {
    driver: Arc<dyn MicCaptureDriver>,
    state: Mutex<MultiplexerState>,
}

impl std::fmt::Debug for MicrophoneMultiplexer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MicrophoneMultiplexer")
            .field("active_leases", &self.list_leases().len())
            .field("active_sessions", &self.active_session_count())
            .finish_non_exhaustive()
    }
}

impl MicrophoneMultiplexer {
    /// Construct a multiplexer backed by the production OS microphone driver.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Self::with_driver(Arc::new(LiveMicCaptureDriver))
    }

    /// Construct a multiplexer backed by an explicit capture driver (for testing).
    #[must_use]
    pub fn with_driver(driver: Arc<dyn MicCaptureDriver>) -> Arc<Self> {
        Arc::new(Self {
            driver,
            state: Mutex::new(MultiplexerState::default()),
        })
    }

    /// Attach a new independent session to `device_key`, starting the device's master
    /// capture listener only when transitioning from 0 to 1 active leases.
    ///
    /// # Errors
    ///
    /// Returns an error if the OS capture listener cannot be started.
    pub fn acquire_session(
        self: &Arc<Self>,
        device_key: MicDeviceKey,
        kind: MicSessionKind,
        label: impl Into<String>,
        mode: impl Into<String>,
    ) -> Result<MicSessionLease> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_poisoned| eyre::eyre!("microphone multiplexer lock poisoned"))?;

        let (audio_rx, joined_existing) = if let Some(existing) = guard.mics.get_mut(&device_key) {
            existing.lease_count = existing.lease_count.saturating_add(1);
            (existing.audio_tx.subscribe(), true)
        } else {
            let (audio_tx, audio_rx) = broadcast::channel(AUDIO_BROADCAST_CAPACITY);
            let master_token = CancellationToken::new();
            let publish_tx = audio_tx.clone();
            let handle = self.driver.start_capture(
                device_key.clone(),
                master_token.clone(),
                Arc::new(move |chunk| {
                    let _ = publish_tx.send(chunk);
                }),
            )?;
            guard.mics.insert(
                device_key.clone(),
                ActiveMicEntry {
                    master_token,
                    capture_thread: Some(handle),
                    audio_tx,
                    lease_count: 1,
                    started_at: now_rfc3339(),
                },
            );
            (audio_rx, false)
        };

        let session_id = SessionId::new();
        let session_token = CancellationToken::new();
        let (event_tx, _) = broadcast::channel(EVENT_BROADCAST_CAPACITY);
        let info = SessionInfo {
            session_id: session_id.to_string(),
            kind,
            device_key: device_key.display_label().to_owned(),
            label: label.into(),
            mode: mode.into(),
            started_at: now_rfc3339(),
            attuned_subscribers: 0,
            plain_transcript_path: None,
            detailed_transcript_path: None,
        };
        guard.sessions.insert(
            session_id,
            ActiveSessionEntry {
                info,
                session_token: session_token.clone(),
                event_tx: event_tx.clone(),
            },
        );
        drop(guard);

        Ok(MicSessionLease::new(
            session_id,
            device_key,
            audio_rx,
            joined_existing,
            event_tx,
            session_token,
            Arc::clone(self),
        ))
    }

    /// Update the persisted transcript paths advertised for one active session.
    pub fn set_session_transcript_paths(
        &self,
        session_id: SessionId,
        plain_transcript_path: Option<String>,
        detailed_transcript_path: Option<String>,
    ) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(entry) = guard.sessions.get_mut(&session_id)
        {
            entry.info.plain_transcript_path = plain_transcript_path;
            entry.info.detailed_transcript_path = detailed_transcript_path;
        }
    }

    /// Subscribe ("attune") to an active session's live event stream without disturbing it.
    ///
    /// # Errors
    ///
    /// Returns an error if `session_id` does not match an active session.
    pub fn attune(&self, session_id: SessionId) -> Result<broadcast::Receiver<SessionEvent>> {
        let guard = self
            .state
            .lock()
            .map_err(|_poisoned| eyre::eyre!("microphone multiplexer lock poisoned"))?;
        let entry = guard
            .sessions
            .get(&session_id)
            .ok_or_else(|| eyre::eyre!("no active daemon session with id {session_id}"))?;
        Ok(entry.event_tx.subscribe())
    }

    /// Request cooperative cancellation of one specific session without affecting siblings.
    #[must_use]
    pub fn stop_session(&self, session_id: SessionId) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.sessions.get(&session_id) {
            entry
                .session_token
                .request_cancel("session stop requested via daemon");
            true
        } else {
            false
        }
    }

    /// Cancel all active sessions and stop all master capture listeners.
    pub fn shutdown_all(&self) {
        let threads: Vec<JoinHandle<()>> = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for session in guard.sessions.values() {
                session.session_token.request_cancel("daemon shutting down");
            }
            guard
                .mics
                .drain()
                .filter_map(|(_, mut entry)| {
                    entry.master_token.request_cancel("daemon shutting down");
                    entry.capture_thread.take()
                })
                .collect()
        };
        for handle in threads {
            let _ = handle.join();
        }
    }

    /// Snapshot metadata for all currently active sessions.
    #[must_use]
    pub fn list_sessions(&self) -> Vec<SessionInfo> {
        let Ok(guard) = self.state.lock() else {
            return Vec::new();
        };
        let mut list: Vec<SessionInfo> = guard
            .sessions
            .values()
            .map(|entry| {
                let mut info = entry.info.clone();
                info.attuned_subscribers = entry.event_tx.receiver_count();
                info
            })
            .collect();
        list.sort_by(|left, right| left.started_at.cmp(&right.started_at));
        list
    }

    /// Snapshot metadata for all active OS microphone capture leases.
    #[must_use]
    pub fn list_leases(&self) -> Vec<MicLeaseInfo> {
        let Ok(guard) = self.state.lock() else {
            return Vec::new();
        };
        let mut list: Vec<MicLeaseInfo> = guard
            .mics
            .iter()
            .map(|(key, entry)| MicLeaseInfo {
                device_key: key.display_label().to_owned(),
                active_sessions: entry.lease_count,
                started_at: entry.started_at.clone(),
            })
            .collect();
        list.sort_by(|left, right| left.device_key.cmp(&right.device_key));
        list
    }

    /// Total number of active sessions across all kinds.
    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.state.lock().map_or(0, |guard| guard.sessions.len())
    }

    /// Number of active non-Studio sessions (e.g. CLI or CTMP `listen` sessions).
    #[must_use]
    pub fn external_session_count(&self) -> usize {
        self.state.lock().map_or(0, |guard| {
            guard
                .sessions
                .values()
                .filter(|entry| entry.info.kind != MicSessionKind::Studio)
                .count()
        })
    }

    pub(super) fn device_stopped(&self, key: &MicDeviceKey) -> Result<bool> {
        let guard = self
            .state
            .lock()
            .map_err(|_poisoned| eyre::eyre!("microphone multiplexer lock poisoned"))?;
        let Some(entry) = guard.mics.get(key) else {
            return Ok(true);
        };
        if entry
            .capture_thread
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
        {
            return Ok(false);
        }
        // Normal cancellation removes the entry first. A reason on a
        // finished, still-leased device came from its capture driver.
        if let Some(reason) = entry.master_token.cancellation_reason() {
            eyre::bail!("Microphone capture failed: {reason}");
        }
        Ok(true)
    }

    pub(super) fn release_session(&self, session_id: SessionId, device_key: &MicDeviceKey) {
        let handle_to_join = {
            // Even a poisoned state must release the last physical listener.
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.sessions.remove(&session_id);
            let mut stopped_handle = None;
            if let Some(entry) = guard.mics.get_mut(device_key) {
                entry.lease_count = entry.lease_count.saturating_sub(1);
                if entry.lease_count == 0
                    && let Some(mut removed) = guard.mics.remove(device_key)
                {
                    removed
                        .master_token
                        .request_cancel("last microphone lease released");
                    stopped_handle = removed.capture_thread.take();
                }
            }
            stopped_handle
        };
        if let Some(handle) = handle_to_join {
            let _ = handle.join();
        }
    }
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::mic_capture_driver::AudioChunkPublisher;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use std::time::Instant;

    struct CountingDriver {
        starts: Arc<AtomicUsize>,
        stops: Arc<AtomicUsize>,
    }

    impl MicCaptureDriver for CountingDriver {
        fn start_capture(
            &self,
            _device_key: MicDeviceKey,
            cancellation: CancellationToken,
            publish: AudioChunkPublisher,
        ) -> Result<JoinHandle<()>> {
            self.starts.fetch_add(1, Ordering::AcqRel);
            let stops = Arc::clone(&self.stops);
            Ok(std::thread::spawn(move || {
                let mut seq = 0_u32;
                while !cancellation.is_cancelled() {
                    seq = seq.saturating_add(1);
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "small synthetic test counter fits in f32"
                    )]
                    let sample = seq as f32;
                    publish(CapturedAudioChunk {
                        samples: Arc::from([sample; 4]),
                        sample_rate: 16_000,
                        captured_at: Utc::now(),
                        first_frame: Instant::now(),
                    });
                    std::thread::sleep(Duration::from_millis(5));
                }
                stops.fetch_add(1, Ordering::AcqRel);
            }))
        }
    }

    #[test]
    fn poisoned_multiplexer_reports_the_fault_and_releases_the_device() -> Result<()> {
        use std::panic::AssertUnwindSafe;
        use std::panic::catch_unwind;
        use std::panic::resume_unwind;

        let stops = Arc::new(AtomicUsize::new(0));
        let mux = MicrophoneMultiplexer::with_driver(Arc::new(CountingDriver {
            starts: Arc::default(),
            stops: Arc::clone(&stops),
        }));
        let key = MicDeviceKey::new(None);
        let lease =
            mux.acquire_session(key.clone(), MicSessionKind::Studio, "fixture", "monitor")?;
        let _interruption = catch_unwind(AssertUnwindSafe(|| {
            let _held = mux.state.lock().unwrap();
            resume_unwind(Box::new(()));
        }));
        let cause = mux.device_stopped(&key).unwrap_err();
        assert!(cause.to_string().contains("lock poisoned"));
        drop(lease);
        assert_eq!(stops.load(Ordering::Acquire), 1);
        Ok(())
    }

    #[test]
    fn two_sessions_share_one_mic_lease_and_release_only_on_final_drop() -> Result<()> {
        let starts = Arc::new(AtomicUsize::new(0));
        let stops = Arc::new(AtomicUsize::new(0));
        let mux = MicrophoneMultiplexer::with_driver(Arc::new(CountingDriver {
            starts: Arc::clone(&starts),
            stops: Arc::clone(&stops),
        }));

        let default_mic = MicDeviceKey::new(None);
        let mut studio_lease = mux.acquire_session(
            default_mic.clone(),
            MicSessionKind::Studio,
            "Studio live",
            "words-and-phonemes",
        )?;
        let mut notebook_lease = mux.acquire_session(
            default_mic.clone(),
            MicSessionKind::CtmpListen,
            "Notebook 5s listen",
            "words",
        )?;

        assert!(!studio_lease.joined_existing());
        assert!(notebook_lease.joined_existing());
        assert_ne!(studio_lease.session_id(), notebook_lease.session_id());
        assert_eq!(starts.load(Ordering::Acquire), 1);
        assert_eq!(stops.load(Ordering::Acquire), 0);
        assert_eq!(mux.list_leases().len(), 1);
        assert_eq!(mux.list_leases()[0].active_sessions, 2);
        assert_eq!(mux.active_session_count(), 2);
        assert_eq!(mux.external_session_count(), 1);

        // Both independent sessions receive audio from the single master listener.
        let chunk_a = studio_lease.audio_receiver_mut().blocking_recv()?;
        let chunk_b = notebook_lease.audio_receiver_mut().blocking_recv()?;
        assert_eq!(chunk_a.sample_rate, 16_000);
        assert_eq!(chunk_b.sample_rate, 16_000);

        // Attune to the Notebook session and verify live events flow cleanly.
        let mut attuned_rx = mux.attune(notebook_lease.session_id())?;
        notebook_lease.emit_event(SessionEvent::Utterance {
            session_id: notebook_lease.session_id().to_string(),
            timestamp: now_rfc3339(),
            text: "hello notebook".into(),
            phonemes: None,
            is_playback: false,
        });
        let observed = attuned_rx.blocking_recv()?;
        assert!(matches!(
            observed,
            SessionEvent::Utterance { text, .. } if text == "hello notebook"
        ));

        // Stopping the Notebook session MUST keep the Studio session and OS capture alive!
        notebook_lease.release("duration elapsed");
        assert_eq!(starts.load(Ordering::Acquire), 1);
        assert_eq!(stops.load(Ordering::Acquire), 0);
        assert_eq!(mux.list_leases().len(), 1);
        assert_eq!(mux.list_leases()[0].active_sessions, 1);
        assert_eq!(mux.external_session_count(), 0);
        let still_live = studio_lease.audio_receiver_mut().blocking_recv()?;
        assert_eq!(still_live.sample_rate, 16_000);

        // Dropping the final (Studio) lease stops the OS capture listener cleanly.
        drop(studio_lease);
        assert_eq!(stops.load(Ordering::Acquire), 1);
        assert_eq!(mux.list_leases(), Vec::new());
        assert_eq!(mux.active_session_count(), 0);

        // Distinct microphone keys get independent capture listeners.
        let _mic_a = mux.acquire_session(
            MicDeviceKey::new(Some("mic-a".into())),
            MicSessionKind::CliListen,
            "CLI A",
            "words",
        )?;
        let _mic_b = mux.acquire_session(
            MicDeviceKey::new(Some("mic-b".into())),
            MicSessionKind::CliListen,
            "CLI B",
            "words",
        )?;
        assert_eq!(starts.load(Ordering::Acquire), 3);
        assert_eq!(mux.list_leases().len(), 2);
        Ok(())
    }
}
