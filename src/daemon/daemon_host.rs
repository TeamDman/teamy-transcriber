use super::backlog_entry::BacklogEntry;
use super::daemon_endpoint::DaemonEndpoint;
use super::daemon_listen_session::DaemonListenSession;
use super::daemon_lock_guard::DaemonLockGuard;
use super::daemon_request::DaemonRequest;
use super::daemon_response::DaemonResponse;
use super::daemon_status_report::DaemonStatusReport;
use super::daemon_transcribe_job::DaemonTranscribeJob;
use super::daemon_transport::read_json_line;
use super::daemon_transport::write_json_line;
use super::idle_shutdown_state::IdleShutdownState;
use super::idle_shutdown_tracker::IdleShutdownTracker;
use super::mic_capture_driver::LiveMicCaptureDriver;
use super::mic_capture_driver::MicCaptureDriver;
use super::mic_device_key::MicDeviceKey;
use super::microphone_multiplexer::MicrophoneMultiplexer;
use super::model_residency_summary::ModelResidencySummary;
use super::priority_inference_scheduler::PriorityInferenceScheduler;
use super::session_event::SessionEvent;
use super::session_id::SessionId;
use super::shared_model_host::SharedModelHost;
use super::window_close_decision::WindowCloseDecision;
use crate::cli::transcribe::TranscribeArgs;
use crate::cli::window::control_studio_window;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use eyre::Result;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationToken;
use tokio::io::AsyncRead;
use tokio::io::AsyncWrite;
use tokio::io::BufReader;
#[cfg(windows)]
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::broadcast::error::RecvError;

/// Callback invoked when a client asks the daemon to restore/focus an in-process Studio window.
pub type StudioFocusCallback = Arc<dyn Fn() + Send + Sync>;

/// Resident daemon hosting shared Whisper/PhoneticXeus models, per-microphone leases,
/// priority inference scheduling, and local IPC coordination for CLI, CTMP, and Studio.
pub struct DaemonHost {
    app_home: AppHome,
    cache_home: CacheHome,
    endpoint: DaemonEndpoint,
    scheduler: Arc<PriorityInferenceScheduler<SharedModelHost>>,
    residency: Arc<Mutex<ModelResidencySummary>>,
    multiplexer: Arc<MicrophoneMultiplexer>,
    idle_tracker: Mutex<IdleShutdownTracker>,
    studio_windows: AtomicUsize,
    focus_window_requested: AtomicBool,
    focus_callback: Mutex<Option<StudioFocusCallback>>,
    cancellation: CancellationToken,
    _lock_guard: DaemonLockGuard,
}

impl std::fmt::Debug for DaemonHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonHost")
            .field("endpoint", &self.endpoint)
            .field(
                "studio_windows",
                &self.studio_windows.load(Ordering::Acquire),
            )
            .finish_non_exhaustive()
    }
}

impl DaemonHost {
    /// Start a resident daemon for `app_home` using the production OS microphone driver.
    ///
    /// Must be called from within a Tokio runtime context.
    ///
    /// # Errors
    ///
    /// Returns an error if another daemon already holds the lock for `app_home` or
    /// if the local IPC server cannot be initialized.
    pub async fn start(
        app_home: AppHome,
        cache_home: CacheHome,
        idle_timeout_minutes: u32,
        cancellation: CancellationToken,
    ) -> Result<Arc<Self>> {
        Self::start_with_driver(
            app_home,
            cache_home,
            idle_timeout_minutes,
            cancellation,
            Arc::new(LiveMicCaptureDriver),
        )
        .await
    }

    /// Start a resident daemon with an explicit [`MicCaptureDriver`] (used by offline tests).
    ///
    /// # Errors
    ///
    /// Returns an error if locking, scheduler startup, or IPC binding fails.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "non-Windows loopback listener binding awaits asynchronously"
    )]
    pub async fn start_with_driver(
        app_home: AppHome,
        cache_home: CacheHome,
        idle_timeout_minutes: u32,
        cancellation: CancellationToken,
        driver: Arc<dyn MicCaptureDriver>,
    ) -> Result<Arc<Self>> {
        let mut lock_guard = DaemonLockGuard::acquire(&app_home)?;
        let residency = Arc::new(Mutex::new(ModelResidencySummary::default()));
        let scheduler = Arc::new(PriorityInferenceScheduler::start_shared(Arc::clone(
            &residency,
        ))?);
        let multiplexer = MicrophoneMultiplexer::with_driver(driver);

        #[cfg(windows)]
        let (address, first_pipe) = {
            use tokio::net::windows::named_pipe::ServerOptions;
            let pipe_name = DaemonEndpoint::generate_pipe_address();
            let server = ServerOptions::new()
                .first_pipe_instance(true)
                .create(&pipe_name)?;
            (pipe_name, server)
        };

        #[cfg(not(windows))]
        let (address, tcp_listener) = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?.to_string();
            (addr, listener)
        };

        let endpoint = DaemonEndpoint::new(&app_home, idle_timeout_minutes, address.clone());
        endpoint.publish(&app_home)?;
        lock_guard.set_endpoint_address(address);

        let host = Arc::new(Self {
            app_home,
            cache_home,
            endpoint,
            scheduler,
            residency,
            multiplexer,
            idle_tracker: Mutex::new(IdleShutdownTracker::new(idle_timeout_minutes)),
            studio_windows: AtomicUsize::new(0),
            focus_window_requested: AtomicBool::new(false),
            focus_callback: Mutex::new(None),
            cancellation,
            _lock_guard: lock_guard,
        });

        #[cfg(windows)]
        spawn_windows_pipe_loop(Arc::clone(&host), first_pipe);

        #[cfg(not(windows))]
        spawn_tcp_loop(Arc::clone(&host), tcp_listener);

        spawn_idle_monitor(Arc::clone(&host));
        Ok(host)
    }

    /// Published local IPC discovery metadata for this daemon.
    #[must_use]
    pub const fn endpoint(&self) -> &DaemonEndpoint {
        &self.endpoint
    }

    /// Shared per-microphone multiplexer.
    #[must_use]
    pub const fn multiplexer(&self) -> &Arc<MicrophoneMultiplexer> {
        &self.multiplexer
    }

    /// Shared priority inference scheduler.
    #[must_use]
    pub const fn scheduler(&self) -> &Arc<PriorityInferenceScheduler<SharedModelHost>> {
        &self.scheduler
    }

    /// Cooperative cancellation token governing the daemon's lifetime.
    #[must_use]
    pub const fn cancellation_token(&self) -> &CancellationToken {
        &self.cancellation
    }

    /// Register an optional callback invoked when another process requests Studio focus.
    pub fn set_focus_callback(&self, callback: StudioFocusCallback) {
        if let Ok(mut guard) = self.focus_callback.lock() {
            *guard = Some(callback);
        }
    }

    /// Record that a Studio UI window is open and visible.
    pub fn register_studio_window(&self) {
        self.studio_windows.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut tracker) = self.idle_tracker.lock() {
            let _ = tracker.observe(Instant::now(), 1, 0, 0);
        }
    }

    /// Record that a Studio UI window is closing and evaluate whether to exit or stay in tray.
    #[must_use]
    pub fn unregister_studio_window(&self) -> WindowCloseDecision {
        let prev = self.studio_windows.load(Ordering::Acquire);
        let remaining = if prev > 0 {
            self.studio_windows
                .fetch_sub(1, Ordering::AcqRel)
                .saturating_sub(1)
        } else {
            0
        };
        let external_sessions = self.multiplexer.external_session_count();
        let pending_backlog = self.scheduler.pending_count();
        WindowCloseDecision::evaluate(remaining, external_sessions, pending_backlog)
    }

    /// Evaluate the Studio `X`-close policy without decrementing the window counter yet.
    #[must_use]
    pub fn evaluate_window_close_policy(&self) -> WindowCloseDecision {
        let remaining = self
            .studio_windows
            .load(Ordering::Acquire)
            .saturating_sub(1);
        let external_sessions = self.multiplexer.external_session_count();
        let pending_backlog = self.scheduler.pending_count();
        WindowCloseDecision::evaluate(remaining, external_sessions, pending_backlog)
    }

    /// Mark whether the Studio window is currently open (`1`) or hidden to tray (`0`).
    pub fn set_studio_window_visible(&self, visible: bool) {
        self.studio_windows
            .store(usize::from(visible), Ordering::Release);
    }

    /// Consume a pending request from a second launch to restore/focus the Studio window.
    #[must_use]
    pub fn take_focus_window_request(&self) -> bool {
        self.focus_window_requested.swap(false, Ordering::AcqRel)
    }

    /// Update the Ollama-style idle auto-shutdown timeout in minutes (`0` disables auto-exit).
    pub fn set_idle_timeout_minutes(&self, minutes: u32) {
        if let Ok(mut tracker) = self.idle_tracker.lock() {
            tracker.set_timeout_minutes(minutes);
        }
    }

    /// Request graceful daemon shutdown.
    pub fn request_shutdown(&self, reason: &str) {
        self.cancellation.request_cancel(reason);
        self.multiplexer.shutdown_all();
        self.scheduler.shutdown();
    }

    /// Await daemon shutdown cleanly.
    pub async fn wait_for_shutdown(&self) {
        self.cancellation.cancelled().await;
        self.multiplexer.shutdown_all();
        self.scheduler.shutdown();
    }

    /// Snapshot live daemon status without blocking on inference.
    #[must_use]
    pub fn status_snapshot(&self) -> DaemonStatusReport {
        let now = Instant::now();
        let (backlog_queued, backlog_running) = self.scheduler.counts();
        let (idle_timeout_minutes, idle_remaining_secs) =
            self.idle_tracker.lock().map_or((0, None), |tracker| {
                (tracker.timeout_minutes(), tracker.remaining_secs(now))
            });
        let models = self
            .residency
            .lock()
            .map_or_else(|_| ModelResidencySummary::default(), |guard| guard.clone());
        DaemonStatusReport {
            running: !self.cancellation.is_cancelled(),
            pid: Some(self.endpoint.pid),
            endpoint: Some(self.endpoint.address.clone()),
            started_at: Some(self.endpoint.started_at.clone()),
            idle_timeout_minutes,
            idle_remaining_secs,
            studio_windows: self.studio_windows.load(Ordering::Acquire),
            models,
            active_leases: self.multiplexer.list_leases(),
            active_sessions: self.multiplexer.list_sessions(),
            backlog_queued,
            backlog_running,
        }
    }

    /// Snapshot all active and recent backlog jobs.
    #[must_use]
    pub fn backlog_snapshot(&self) -> Vec<BacklogEntry> {
        self.scheduler.snapshot()
    }

    async fn handle_stream<S>(self: Arc<Self>, stream: S)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (read_half, mut write_half) = tokio::io::split(stream);
        let mut reader = BufReader::new(read_half);
        while !self.cancellation.is_cancelled() {
            let request = tokio::select! {
                () = self.cancellation.cancelled() => return,
                next = read_json_line::<_, DaemonRequest>(&mut reader) => match next {
                    Ok(Some(req)) => req,
                    Ok(None) => return,
                    Err(error) => {
                        let _ = write_json_line(
                            &mut write_half,
                            &DaemonResponse::Error {
                                message: format!("{error:#}"),
                            },
                        )
                        .await;
                        return;
                    }
                },
            };
            let is_terminal = matches!(
                request,
                DaemonRequest::Stop
                    | DaemonRequest::StartListen { .. }
                    | DaemonRequest::AttuneSession { .. }
            );
            if let Err(error) = self.dispatch_request(request, &mut write_half).await {
                let _ = write_json_line(
                    &mut write_half,
                    &DaemonResponse::Error {
                        message: format!("{error:#}"),
                    },
                )
                .await;
                return;
            }
            if is_terminal {
                return;
            }
        }
    }

    async fn dispatch_request<W>(&self, request: DaemonRequest, writer: &mut W) -> Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        match request {
            DaemonRequest::Status => {
                let report = self.status_snapshot();
                write_json_line(writer, &DaemonResponse::Status { report }).await?;
            }
            DaemonRequest::Backlog => {
                let entries = self.backlog_snapshot();
                write_json_line(writer, &DaemonResponse::Backlog { entries }).await?;
            }
            DaemonRequest::Stop => {
                write_json_line(
                    writer,
                    &DaemonResponse::Ack {
                        message: "Daemon shutdown requested.".to_owned(),
                    },
                )
                .await?;
                self.cancellation.request_cancel("daemon stop requested");
            }
            DaemonRequest::OpenOrFocusStudio => {
                let response = self.handle_open_or_focus_studio();
                write_json_line(writer, &response).await?;
            }
            DaemonRequest::RegisterStudioWindow => {
                self.register_studio_window();
                write_json_line(
                    writer,
                    &DaemonResponse::Ack {
                        message: "Studio window registered.".to_owned(),
                    },
                )
                .await?;
            }
            DaemonRequest::UnregisterStudioWindow => {
                let decision = self.unregister_studio_window();
                write_json_line(writer, &DaemonResponse::WindowClosePolicy { decision }).await?;
            }
            DaemonRequest::UpdateIdleTimeout { minutes } => {
                self.set_idle_timeout_minutes(minutes);
                write_json_line(
                    writer,
                    &DaemonResponse::Ack {
                        message: format!("Idle shutdown timeout updated to {minutes} minute(s)."),
                    },
                )
                .await?;
            }
            DaemonRequest::TranscribeFiles {
                args,
                allow_batch_sidecars,
            } => {
                self.handle_transcribe_files(args, allow_batch_sidecars, writer)
                    .await?;
            }
            DaemonRequest::StartListen {
                device_id,
                mode,
                duration_ms,
                chunk_duration_ms,
                model_dir,
                phone_model_dir,
                keep_recording,
                transcript_file,
                save,
                label,
                kind,
                ..
            } => {
                let session = DaemonListenSession {
                    mode,
                    duration_ms,
                    chunk_duration_ms,
                    model_dir,
                    phone_model_dir,
                    keep_recording,
                    transcript_file,
                    save,
                    label: label.clone(),
                };
                self.handle_start_listen(device_id, kind, label, session, writer)
                    .await?;
            }
            DaemonRequest::StopSession { session_id } => {
                self.handle_stop_session(&session_id, writer).await?;
            }
            DaemonRequest::AttuneSession { session_id } => {
                self.handle_attune_session(&session_id, writer).await?;
            }
        }
        Ok(())
    }

    async fn handle_transcribe_files<W>(
        &self,
        args: TranscribeArgs,
        allow_batch_sidecars: bool,
        writer: &mut W,
    ) -> Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let job = DaemonTranscribeJob {
            args,
            allow_batch_sidecars,
        };
        let job_cancel = self.cancellation.child_token();
        let output = job
            .run(
                &self.app_home,
                &self.cache_home,
                &self.scheduler,
                &job_cancel,
            )
            .await?;
        write_json_line(writer, &DaemonResponse::TranscribeResult { output }).await
    }

    async fn handle_stop_session<W>(&self, session_id: &str, writer: &mut W) -> Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let parsed = SessionId::parse(session_id)?;
        let stopped = self.multiplexer.stop_session(parsed);
        write_json_line(
            writer,
            &DaemonResponse::Ack {
                message: if stopped {
                    format!("Requested stop for session {parsed}.")
                } else {
                    format!("Session {parsed} is no longer active.")
                },
            },
        )
        .await
    }

    async fn handle_start_listen<W>(
        &self,
        device_id: Option<String>,
        kind: super::mic_session_kind::MicSessionKind,
        label: String,
        session: DaemonListenSession,
        writer: &mut W,
    ) -> Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let (whisper_dir, phone_dir) = session.validate(&self.app_home, &self.cache_home)?;
        let mode_label = format!("{:?}", session.mode);
        let lease = self.multiplexer.acquire_session(
            MicDeviceKey::new(device_id),
            kind,
            label,
            mode_label,
        )?;
        let session_id = lease.session_id().to_string();
        write_json_line(writer, &DaemonResponse::SessionStarted { session_id }).await?;
        session
            .run(
                lease,
                writer,
                &self.app_home,
                whisper_dir,
                phone_dir,
                &self.scheduler,
                &self.cancellation,
            )
            .await
    }

    async fn handle_attune_session<W>(&self, session_id: &str, writer: &mut W) -> Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let parsed = SessionId::parse(session_id)?;
        let mut rx = self.multiplexer.attune(parsed)?;
        write_json_line(
            writer,
            &DaemonResponse::SessionStarted {
                session_id: parsed.to_string(),
            },
        )
        .await?;
        loop {
            tokio::select! {
                () = self.cancellation.cancelled() => break,
                received = rx.recv() => match received {
                    Ok(event) => {
                        let ended = matches!(event, SessionEvent::Ended { .. });
                        if write_json_line(writer, &DaemonResponse::SessionEvent { event })
                            .await
                            .is_err()
                        {
                            break;
                        }
                        if ended {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        }
        let _ = write_json_line(writer, &DaemonResponse::StreamCompleted).await;
        Ok(())
    }

    fn handle_open_or_focus_studio(&self) -> DaemonResponse {
        let has_in_process_callback = self
            .focus_callback
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        if let Some(callback) = has_in_process_callback {
            self.focus_window_requested.store(true, Ordering::Release);
            callback();
            return DaemonResponse::StudioWindowAction {
                opened_or_focused: true,
                message: "Focused running Studio window.".to_owned(),
            };
        }
        let report = control_studio_window("focus", None);
        if report.matched {
            return DaemonResponse::StudioWindowAction {
                opened_or_focused: true,
                message: "Focused existing Studio window.".to_owned(),
            };
        }
        DaemonResponse::StudioWindowAction {
            opened_or_focused: false,
            message: "No Studio window open; launch a window attached to this daemon.".to_owned(),
        }
    }
}

#[cfg(windows)]
fn spawn_windows_pipe_loop(host: Arc<DaemonHost>, mut current_server: NamedPipeServer) {
    use tokio::net::windows::named_pipe::ServerOptions;

    let pipe_name = host.endpoint.address.clone();
    let cancel = host.cancellation.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                connected = current_server.connect() => {
                    if let Err(error) = connected {
                        tracing::warn!(%error, "Daemon named pipe accept failed");
                        continue;
                    }
                    let ready_stream = current_server;
                    match ServerOptions::new().create(&pipe_name) {
                        Ok(next) => current_server = next,
                        Err(error) => {
                            tracing::error!(%error, "Could not recreate daemon named pipe instance");
                            break;
                        }
                    }
                    let conn_host = Arc::clone(&host);
                    tokio::spawn(async move {
                        conn_host.handle_stream(ready_stream).await;
                    });
                }
            }
        }
    });
}

#[cfg(not(windows))]
fn spawn_tcp_loop(host: Arc<DaemonHost>, listener: tokio::net::TcpListener) {
    let cancel = host.cancellation.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let conn_host = Arc::clone(&host);
                        tokio::spawn(async move {
                            conn_host.handle_stream(stream).await;
                        });
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Daemon loopback accept failed");
                    }
                }
            }
        }
    });
}

fn spawn_idle_monitor(host: Arc<DaemonHost>) {
    let cancel = host.cancellation.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = interval.tick() => {
                    let windows = host.studio_windows.load(Ordering::Acquire);
                    let sessions = host.multiplexer.active_session_count();
                    let backlog = host.scheduler.pending_count();
                    let state = host.idle_tracker.lock().map_or(
                        IdleShutdownState::IdleDisabled,
                        |mut tracker| tracker.observe(Instant::now(), windows, sessions, backlog),
                    );
                    if state == IdleShutdownState::ShouldShutdown {
                        tracing::info!("Daemon idle timeout elapsed with zero windows and sessions; shutting down");
                        host.cancellation.request_cancel("daemon idle timeout elapsed");
                        break;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::captured_audio_chunk::CapturedAudioChunk;
    use crate::daemon::daemon_client::DaemonClient;
    use crate::daemon::mic_capture_driver::AudioChunkPublisher;
    use crate::daemon::mic_session_kind::MicSessionKind;
    use chrono::SecondsFormat;
    use chrono::Utc;
    use std::thread::JoinHandle;

    struct SilentTestDriver;

    impl MicCaptureDriver for SilentTestDriver {
        fn start_capture(
            &self,
            _device_key: MicDeviceKey,
            cancellation: CancellationToken,
            publish: AudioChunkPublisher,
        ) -> Result<JoinHandle<()>> {
            Ok(std::thread::spawn(move || {
                while !cancellation.is_cancelled() {
                    publish(CapturedAudioChunk {
                        samples: Arc::from([0.0_f32; 160]),
                        sample_rate: 16_000,
                        captured_at: Utc::now(),
                    });
                    std::thread::sleep(Duration::from_millis(10));
                }
            }))
        }
    }

    #[tokio::test]
    async fn daemon_ipc_round_trips_status_backlog_focus_attune_and_stop() -> Result<()> {
        let root = tempfile::tempdir()?;
        let app_home = AppHome(root.path().join("app"));
        let cache_home = CacheHome(root.path().join("cache"));
        let cancel = CancellationToken::new();

        let host = DaemonHost::start_with_driver(
            app_home.clone(),
            cache_home,
            15,
            cancel.clone(),
            Arc::new(SilentTestDriver),
        )
        .await?;

        // A second daemon on the same AppHome must be rejected by the exclusive lock.
        let duplicate = DaemonHost::start_with_driver(
            app_home.clone(),
            CacheHome(root.path().join("cache")),
            15,
            CancellationToken::new(),
            Arc::new(SilentTestDriver),
        )
        .await;
        let _ = duplicate.unwrap_err();

        // Client discovers the endpoint and queries status + backlog over local IPC.
        let mut client = DaemonClient::connect_if_running(&app_home)
            .await?
            .expect("daemon should be discoverable");
        let status = client.status().await?;
        assert!(status.running);
        assert_eq!(status.idle_timeout_minutes, 15);
        assert_eq!(status.studio_windows, 0);
        assert_eq!(status.active_sessions, Vec::new());

        let mut client = DaemonClient::connect_if_running(&app_home)
            .await?
            .expect("daemon still running");
        let backlog = client.backlog().await?;
        assert_eq!(backlog, Vec::new());

        // Focus callback simulates a running Studio window being focused by a second launch.
        let focused = Arc::new(AtomicBool::new(false));
        let focused_flag = Arc::clone(&focused);
        host.set_focus_callback(Arc::new(move || {
            focused_flag.store(true, Ordering::Release);
        }));
        let mut client = DaemonClient::connect_if_running(&app_home)
            .await?
            .expect("daemon still running");
        let (opened_or_focused, _) = client.open_or_focus_studio().await?;
        assert!(opened_or_focused);
        assert!(focused.load(Ordering::Acquire));

        // Attune over IPC observes live events emitted by an active session!
        let lease = host.multiplexer().acquire_session(
            MicDeviceKey::new(None),
            MicSessionKind::Studio,
            "Studio test",
            "words",
        )?;
        let sid = lease.session_id().to_string();
        let emitter_lease = lease;
        let attune_home = app_home.clone();
        let attune_sid = sid.clone();
        let attune_task = tokio::spawn(async move {
            let mut client = DaemonClient::connect_if_running(&attune_home)
                .await?
                .expect("daemon running for attune");
            let mut seen = Vec::new();
            let scope_token = CancellationToken::new();
            client
                .attune_session(&attune_sid, &scope_token, |event| {
                    seen.push(event);
                    Ok(())
                })
                .await?;
            Ok::<Vec<SessionEvent>, eyre::Report>(seen)
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        emitter_lease.emit_event(SessionEvent::Utterance {
            session_id: sid.clone(),
            timestamp: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            text: "attuned speech".into(),
            phonemes: Some("spitʃ".into()),
            is_playback: false,
        });
        emitter_lease.release("done");
        let observed = attune_task.await??;
        assert!(observed.iter().any(|event| matches!(
            event,
            SessionEvent::Utterance { text, .. } if text == "attuned speech"
        )));

        // Stop over IPC cancels the daemon cleanly.
        let mut client = DaemonClient::connect_if_running(&app_home)
            .await?
            .expect("daemon running before stop");
        let ack = client.stop().await?;
        assert!(ack.contains("shutdown"));
        host.wait_for_shutdown().await;
        assert!(cancel.is_cancelled());
        Ok(())
    }
}
