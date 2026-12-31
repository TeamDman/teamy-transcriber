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
use super::studio_window_command::StudioWindowCommand;
use super::studio_window_hub::StudioWindowHub;
use super::window_close_decision::WindowCloseDecision;
use super::window_lease::WindowLease;
use crate::cli::transcribe::TranscribeArgs;
use crate::cli::window::control_studio_window;
use crate::live_microphone::recovery::RecoveryAction;
use crate::live_microphone::recovery::RecoveryJob;
use crate::live_microphone::recovery::RecoveryQueue;
#[cfg(feature = "tinyasr-cpu")]
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::ui_egui::studio_settings::StudioSettings;
use eyre::Result;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationToken;
use tokio::io::AsyncBufReadExt;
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
    window_streams: Arc<AtomicUsize>,
    recovery: Arc<RecoveryQueue>,
    window_hub: Arc<StudioWindowHub>,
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
    pub(crate) fn recovery(&self) -> &Arc<RecoveryQueue> {
        &self.recovery
    }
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
        let scheduler = Arc::new(PriorityInferenceScheduler::start_with_state(
            SharedModelHost::for_home(Arc::clone(&residency), &app_home),
        )?);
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
            window_streams: Arc::default(),
            recovery: Arc::default(),
            window_hub: Arc::new(StudioWindowHub::default()),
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

    /// Registry routing `window page` and `window capture` commands to attached Studio windows.
    #[must_use]
    pub const fn window_hub(&self) -> &Arc<StudioWindowHub> {
        &self.window_hub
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
        WindowCloseDecision::evaluate(
            remaining,
            external_sessions + self.window_stream_count(),
            pending_backlog,
        )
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
        WindowCloseDecision::evaluate(
            remaining,
            external_sessions + self.window_stream_count(),
            pending_backlog,
        )
    }

    /// Mark whether the Studio window is open (`1`, including minimized to tray) or closed
    /// and staying resident only for external daemon work (`0`).
    pub fn set_studio_window_visible(&self, visible: bool) {
        let next = usize::from(visible);
        let prev = self.studio_windows.swap(next, Ordering::AcqRel);
        if visible
            && prev == 0
            && let Ok(mut tracker) = self.idle_tracker.lock()
        {
            let _ = tracker.observe(Instant::now(), 1, 0, 0);
        }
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

    /// Whether any shared Whisper, `PhoneticXeus`, or VAD models are currently resident.
    #[must_use]
    pub fn has_loaded_models(&self) -> bool {
        self.residency
            .lock()
            .is_ok_and(|guard| guard.has_words() || guard.phone_loaded || guard.vad_loaded)
    }

    fn window_stream_count(&self) -> usize {
        self.window_streams.load(Ordering::Acquire)
    }

    /// An unsaved result keeps its owner alive. It does not require a
    /// resident model, so normal idle unloading remains available.
    #[must_use]
    pub fn has_active_work(&self) -> bool {
        self.has_model_work() || self.recovery.unsaved()
    }

    pub(crate) fn has_model_work(&self) -> bool {
        self.recovery.busy()
            || self.multiplexer.active_session_count() > 0
            || self.window_stream_count() > 0
            || self.scheduler.pending_count() > 0
    }

    /// Request cooperative cancellation of one active session without affecting siblings.
    #[must_use]
    pub fn stop_session(&self, session_id: SessionId) -> bool {
        self.multiplexer.stop_session(session_id)
    }

    /// Safely unload resident shared models when no live sessions or backlog jobs are active.
    ///
    /// Returns `Ok(true)` when at least one model was unloaded, `Ok(false)` when none were loaded,
    /// or an error if active sessions or transcription jobs prevent unloading.
    ///
    /// # Errors
    ///
    /// Returns an error if active sessions or pending backlog jobs are running, or if the
    /// scheduler has shut down.
    pub fn unload_idle_models(&self) -> Result<bool> {
        let active_sessions = self.multiplexer.active_session_count() + self.window_stream_count();
        if active_sessions > 0 {
            eyre::bail!(
                "Cannot unload daemon models while {} active session(s) are running.",
                active_sessions
            );
        }
        let pending_jobs = self.scheduler.pending_count();
        if pending_jobs > 0 {
            eyre::bail!(
                "Cannot unload daemon models while {} transcription job(s) are active.",
                pending_jobs
            );
        }
        let Some(unloaded) = self
            .scheduler
            .run_when_idle(SharedModelHost::unload_models)?
        else {
            eyre::bail!("Cannot unload daemon models while transcription work is active.");
        };
        Ok(unloaded)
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
            window_streams: self.window_stream_count(),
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
        let mut windows = None;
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
            if matches!(request, DaemonRequest::AttachStudioControl { .. }) {
                if let DaemonRequest::AttachStudioControl { hwnd } = request
                    && let Err(error) = self
                        .handle_attach_studio_control(hwnd, &mut reader, &mut write_half)
                        .await
                {
                    let _ = write_json_line(
                        &mut write_half,
                        &DaemonResponse::Error {
                            message: format!("{error:#}"),
                        },
                    )
                    .await;
                }
                return;
            }
            let is_terminal = matches!(
                request,
                DaemonRequest::Stop
                    | DaemonRequest::StartListen { .. }
                    | DaemonRequest::AttuneSession { .. }
            );
            // Window IPC is strictly one request / one reply. A peer can
            // cancel a pending reservation or window by closing its stream.
            // Never leave a queued model switch alive after the caller exits.
            let window_work = matches!(
                request,
                DaemonRequest::OpenWindowStream { .. }
                    | DaemonRequest::RecognizeWindow { .. }
                    | DaemonRequest::WindowWords { .. }
                    | DaemonRequest::WindowPhonemes { .. }
            );
            let window_cancel = self.cancellation.child_token();
            let dispatch =
                self.dispatch_request(request, &mut write_half, &mut windows, &window_cancel);
            let result = if window_work {
                tokio::select! {
                    biased;
                    response = dispatch => response,
                    _ = reader.fill_buf() => {
                        window_cancel.request_cancel("window caller disconnected");
                        return;
                    }
                    () = self.cancellation.cancelled() => return,
                }
            } else {
                dispatch.await
            };
            if let Err(error) = result {
                drop(windows.take());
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

    #[expect(
        clippy::too_many_lines,
        reason = "flat IPC router dispatching each DaemonRequest variant explicitly"
    )]
    async fn dispatch_request<W>(
        &self,
        request: DaemonRequest,
        writer: &mut W,
        windows: &mut Option<WindowLease>,
        window_cancel: &CancellationToken,
    ) -> Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        match request {
            DaemonRequest::Status => {
                let report = self.status_snapshot();
                write_json_line(writer, &DaemonResponse::Status { report }).await?;
            }
            DaemonRequest::Recovery { action } => {
                eyre::ensure!(
                    !action.inference()
                        || (self.multiplexer.active_session_count() == 0
                            && self.window_stream_count() == 0),
                    "Stop and drain live sessions before retrying recognition. Flush can run during capture."
                );
                let job = RecoveryJob {
                    queue: Arc::clone(&self.recovery),
                    home: self.app_home.clone(),
                    cache: self.cache_home.clone(),
                    private: false,
                    scheduler: Some(Arc::clone(&self.scheduler)),
                    local_cache: None,
                };
                let report = if matches!(action, RecoveryAction::Status) {
                    self.recovery.snapshot()
                } else {
                    tokio::task::spawn_blocking(move || job.run(action))
                        .await??
                        .report
                };
                write_json_line(writer, &DaemonResponse::Recovery { report }).await?;
            }
            DaemonRequest::Backlog => {
                let entries = self.backlog_snapshot();
                write_json_line(writer, &DaemonResponse::Backlog { entries }).await?;
            }
            DaemonRequest::Stop => {
                eyre::ensure!(
                    !self.has_active_work(),
                    "Stop capture and check recording recovery before shutting down. Pending audio exists only in this process."
                );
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
            DaemonRequest::SelectStudioPage { hwnd, page } => {
                self.handle_window_control_command(
                    hwnd,
                    StudioWindowCommand::SelectPage { page },
                    Duration::from_secs(10),
                    writer,
                )
                .await?;
            }
            DaemonRequest::TranscriptControl { hwnd, command } => {
                eyre::ensure!(
                    matches!(
                        &command,
                        StudioWindowCommand::Compose { .. }
                            | StudioWindowCommand::Recovery { .. }
                            | StudioWindowCommand::SelectHistory { .. }
                    ),
                    "Invalid transcript command"
                );
                let seconds = if matches!(command, StudioWindowCommand::Recovery { .. }) {
                    300
                } else {
                    10
                };
                self.handle_window_control_command(
                    hwnd,
                    command,
                    Duration::from_secs(seconds),
                    writer,
                )
                .await?;
            }
            DaemonRequest::CaptureStudioWindow { hwnd, region } => {
                self.handle_window_control_command(
                    hwnd,
                    StudioWindowCommand::Capture { region },
                    Duration::from_secs(15),
                    writer,
                )
                .await?;
            }
            DaemonRequest::AttachStudioControl { .. } => {
                eyre::bail!("AttachStudioControl must be handled as a bidirectional stream");
            }
            DaemonRequest::StudioControlReply { request_id, reply } => {
                self.window_hub.complete_external_reply(request_id, reply);
                write_json_line(
                    writer,
                    &DaemonResponse::Ack {
                        message: "Window control reply recorded.".to_owned(),
                    },
                )
                .await?;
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
            DaemonRequest::UnloadIdleModels => {
                let unloaded = self.unload_idle_models()?;
                let message = if unloaded {
                    "Unloaded idle daemon models.".to_owned()
                } else {
                    "No daemon models were loaded.".to_owned()
                };
                write_json_line(writer, &DaemonResponse::Ack { message }).await?;
            }
            #[cfg(feature = "tinyasr-cpu")]
            DaemonRequest::CompareSpeech {
                model_dir,
                audio,
                glossary,
            } => {
                use super::backlog_job_kind::BacklogJobKind;
                use super::inference_priority::InferencePriority;
                use crate::speech;
                let (_, rx) = self.scheduler.submit(
                    InferencePriority::Batch,
                    BacklogJobKind::FileTranscription,
                    "TinyASR comparison".to_owned(),
                    self.cancellation.child_token(),
                    move |host, scope| {
                        scope.bail_if_cancelled()?;
                        speech::validate_comparison(&audio, glossary.as_deref())?;
                        let options = crate::workflow::TranscriptionOptions {
                            engine: speech::SpeechEngine::Tinyasr,
                            model_dir,
                            cuda: CudaWhisperOptions::default(),
                            max_decode_tokens: 448,
                            chunk_duration_us: None,
                            profile: crate::media::AudioProfile::Original,
                        };
                        let load = host.warm_up_words(&options, None)?;
                        let model = host
                            .tiny_model()
                            .ok_or_else(|| eyre::eyre!("TinyASR not loaded"))?;
                        speech::compare(
                            &model,
                            u64::try_from(load.as_millis())?,
                            &audio,
                            glossary.as_deref(),
                            scope,
                        )
                    },
                )?;
                let report = tokio::task::spawn_blocking(move || rx.recv()).await???;
                write_json_line(
                    writer,
                    &DaemonResponse::SpeechComparison {
                        report: Box::new(report),
                    },
                )
                .await?;
            }
            DaemonRequest::CloseWindowStream => {
                eyre::ensure!(windows.take().is_some(), "no open window stream");
                write_json_line(
                    writer,
                    &DaemonResponse::Ack {
                        message: "Window stream released".to_owned(),
                    },
                )
                .await?;
            }
            DaemonRequest::OpenWindowStream {
                engine,
                model_dir,
                phone_model_dir,
                cuda,
            } => {
                eyre::ensure!(windows.is_none(), "a window stream is already open");
                *windows = Some(
                    WindowLease::open(
                        &self.app_home,
                        &self.cache_home,
                        engine,
                        model_dir.as_deref(),
                        phone_model_dir.as_deref(),
                        cuda,
                        Arc::clone(&self.scheduler),
                        window_cancel.clone(),
                        Arc::clone(&self.window_streams),
                    )
                    .await?,
                );
                write_json_line(
                    writer,
                    &DaemonResponse::Ack {
                        message: "Window stream ready".to_owned(),
                    },
                )
                .await?;
            }
            DaemonRequest::RecognizeWindow {
                recording_id,
                phonemes,
                audio,
            } => {
                let lease = windows
                    .as_ref()
                    .ok_or_else(|| eyre::eyre!("reserve a window stream first"))?;
                // Inference failures belong to this stream only. A failed IPA
                // pass must not tear down the word lease or lose the next job.
                let response = lease
                    .recognize_pcm(
                        &self.scheduler,
                        window_cancel.clone(),
                        recording_id,
                        phonemes,
                        audio,
                    )
                    .await
                    .unwrap_or_else(|error| DaemonResponse::Error {
                        message: format!("{error:#}"),
                    });
                write_json_line(writer, &response).await?;
            }
            DaemonRequest::WindowWords { recording_id }
            | DaemonRequest::WindowPhonemes { recording_id } => {
                let phonemes = matches!(request, DaemonRequest::WindowPhonemes { .. });
                let lease = windows
                    .as_ref()
                    .ok_or_else(|| eyre::eyre!("reserve a window stream first"))?;
                let response = lease
                    .recognize(
                        &self.app_home,
                        &self.scheduler,
                        window_cancel.clone(),
                        recording_id,
                        phonemes,
                    )
                    .await?;
                write_json_line(writer, &response).await?;
            }
            DaemonRequest::TranscribeRecording { args } => {
                use super::backlog_job_kind::BacklogJobKind;
                use super::inference_priority::InferencePriority;
                use crate::cli::recording::transcribe::RecordingTranscribeReport;

                let id = args.recording_id;
                let options = args.transcription_options(&self.app_home, &self.cache_home)?;
                let store = crate::storage::RecordingStore::new(self.app_home.as_ref());
                let (_, rx) = self.scheduler.submit(
                    InferencePriority::Batch,
                    BacklogJobKind::FileTranscription,
                    format!("Recording {id}"),
                    self.cancellation.child_token(),
                    move |host, scope| {
                        let report = host.transcribe_words(&store, id, options, false, scope)?;
                        Ok(RecordingTranscribeReport::from_report(id, report))
                    },
                )?;
                let report = tokio::task::spawn_blocking(move || rx.recv()).await???;
                write_json_line(
                    writer,
                    &DaemonResponse::RecordingResult {
                        report: Box::new(report),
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
                engine,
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
                    engine,
                    model_dir,
                    phone_model_dir,
                    keep_recording,
                    transcript_file,
                    save,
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
        let stopped = self.stop_session(parsed);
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
        let settings = StudioSettings::load(&self.app_home)?;
        eyre::ensure!(
            !settings.private,
            "Private microphone sessions stay in the local process. Use --no-daemon."
        );
        let (words, phone_dir) = session.validate(&self.app_home, &self.cache_home)?;
        let plan = session.capture_plan(
            &self.app_home,
            &settings,
            &self.recovery,
            words.is_some(),
            phone_dir.is_some(),
        )?;
        let word_lease = if let Some(words) = words {
            let scheduler = Arc::clone(&self.scheduler);
            let token = self.cancellation.child_token();
            Some(
                tokio::task::spawn_blocking(move || {
                    super::LiveWordLease::acquire(&scheduler, words, token)
                })
                .await??,
            )
        } else {
            None
        };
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
                plan,
                word_lease,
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

    async fn handle_window_control_command<W>(
        &self,
        hwnd: Option<isize>,
        command: StudioWindowCommand,
        timeout: Duration,
        writer: &mut W,
    ) -> Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let reply = self.window_hub.dispatch(hwnd, command, timeout).await?;
        write_json_line(writer, &DaemonResponse::StudioWindowControl { reply }).await
    }

    async fn handle_attach_studio_control<R, W>(
        &self,
        hwnd: Option<isize>,
        reader: &mut BufReader<R>,
        writer: &mut W,
    ) -> Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let (guard, mut command_rx) = self.window_hub.register_external(hwnd);
        write_json_line(
            writer,
            &DaemonResponse::StudioControlAttached {
                registration_id: guard.registration_id(),
            },
        )
        .await?;
        loop {
            tokio::select! {
                () = self.cancellation.cancelled() => break,
                outbound = command_rx.recv() => {
                    let Some((request_id, command)) = outbound else {
                        break;
                    };
                    if write_json_line(
                        writer,
                        &DaemonResponse::StudioControlRequest {
                            request_id,
                            command,
                        },
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                }
                incoming = read_json_line::<_, DaemonRequest>(reader) => match incoming {
                    Ok(Some(DaemonRequest::StudioControlReply { request_id, reply })) => {
                        self.window_hub.complete_external_reply(request_id, reply);
                    }
                    Ok(None) | Err(_) => break,
                    Ok(Some(other)) => {
                        let _ = write_json_line(
                            writer,
                            &DaemonResponse::Error {
                                message: format!("unexpected frame on studio control stream: {other:?}"),
                            },
                        )
                        .await;
                        break;
                    }
                },
            }
        }
        drop(guard);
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
                        tracing::warn!(%error, "Daemon named pipe accept failed; recreating pipe instance");
                        match ServerOptions::new().create(&pipe_name) {
                            Ok(next) => current_server = next,
                            Err(recreate_error) => {
                                tracing::warn!(
                                    %recreate_error,
                                    "Could not recreate daemon named pipe after accept failure; retrying"
                                );
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        }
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
                    let sessions = host.multiplexer.active_session_count() + host.window_stream_count();
                    let backlog = host.scheduler.pending_count() + usize::from(host.recovery.busy() || host.recovery.unsaved());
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
                        first_frame: Instant::now(),
                    });
                    std::thread::sleep(Duration::from_millis(10));
                }
            }))
        }
    }

    #[tokio::test]
    async fn recovery_ipc_preserves_pending_audio_until_explicit_flush_and_allows_stop_after()
    -> Result<()> {
        use crate::capture::LiveAudioSource;
        use crate::live_microphone::recovery::CapturePlan;
        use crate::live_microphone::recovery::Results;
        use crate::phone_runtime::PhoneChunk;
        use crate::storage::RecordingStore;
        let root = tempfile::tempdir()?;
        let app = AppHome(root.path().join("app"));
        let host = DaemonHost::start_with_driver(
            app.clone(),
            CacheHome(root.path().join("cache")),
            15,
            CancellationToken::new(),
            Arc::new(SilentTestDriver),
        )
        .await?;
        let plan = CapturePlan {
            queue: Arc::clone(host.recovery()),
            store: RecordingStore::new(app.as_ref()),
            session: uuid::Uuid::new_v4(),
            target: Some((app.join("transcripts"), ["Mic".into(), "Playback".into()])),
            sequence: Arc::default(),
            keep: true,
            words: false,
            phones: true,
        };
        let row = plan.admit(
            LiveAudioSource::Microphone,
            Utc::now(),
            16_000,
            vec![0.15; 8_000],
        )?;
        let file = plan.open(row.at, None)?;
        row.bind(file.as_ref(), None)?;
        let mut result = Results::default();
        result.set_phones(Ok(vec![PhoneChunk {
            start_ms: 0,
            duration_ms: 480,
            phones: vec![],
            ipa: "fixture-only".to_owned(),
        }]));
        plan.queue.fault.hold(&["source-create", "plain"]);
        row.complete(result);
        drop(plan);
        assert!(host.has_active_work());
        assert!(!host.has_model_work());
        let mut client = DaemonClient::connect_if_running(&app).await?.unwrap();
        assert!(client.status().await?.running);
        let status = client.recover(RecoveryAction::Status).await?;
        assert_eq!(status.pending.len(), 1);
        assert!(status.pending[0].can_flush && !status.pending[0].can_retry);
        assert_eq!(status.pcm_bytes, 32_000);
        assert!(!facet_json::to_string(&status)?.contains("fixture-only"));
        let blocked = client
            .recover(RecoveryAction::Flush { recording_id: None })
            .await?;
        assert!(blocked.unsaved());
        assert!(
            client
                .stop()
                .await
                .unwrap_err()
                .to_string()
                .contains("recovery")
        );
        assert!(host.status_snapshot().running);
        host.recovery().fault.hold(&[]);
        let mut client = DaemonClient::connect_if_running(&app).await?.unwrap();
        let report = client
            .recover(RecoveryAction::Flush {
                recording_id: Some(row.id),
            })
            .await?;
        assert!(!report.unsaved());
        assert_eq!(report.pcm_bytes, 0);
        assert!(!host.has_active_work());
        assert!(
            row.store
                .recording_dir(row.id)
                .join("phones.json")
                .is_file()
        );
        let paths = file.unwrap().lock().unwrap().paths().unwrap();
        assert_eq!(
            std::fs::read_to_string(paths.plain)?
                .matches("fixture-only")
                .count(),
            1
        );
        client.stop().await?;
        host.wait_for_shutdown().await;
        Ok(())
    }

    async fn test_daemon(
        home: &AppHome,
        root: &std::path::Path,
        cancel: &CancellationToken,
    ) -> Result<Arc<DaemonHost>> {
        DaemonHost::start_with_driver(
            home.clone(),
            CacheHome(root.join("cache")),
            15,
            cancel.clone(),
            Arc::new(SilentTestDriver),
        )
        .await
    }

    #[tokio::test]
    async fn daemon_ipc_round_trips_status_backlog_focus_attune_and_stop() -> Result<()> {
        let root = tempfile::tempdir()?;
        let app_home = AppHome(root.path().join("app"));
        let cancel = CancellationToken::new();
        let host = test_daemon(&app_home, root.path(), &cancel).await?;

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

        // Unload idle models succeeds when idle, and refuses when a session is active.
        let mut client = DaemonClient::connect_if_running(&app_home)
            .await?
            .expect("daemon running before unload");
        let unload_msg = client.unload_idle_models().await?;
        assert!(unload_msg.contains("model"));

        // Attune over IPC observes live events emitted by an active session!
        let lease = host.multiplexer().acquire_session(
            MicDeviceKey::new(None),
            MicSessionKind::Studio,
            "Studio test",
            "words",
        )?;
        let mut busy_client = DaemonClient::connect_if_running(&app_home)
            .await?
            .expect("daemon running while leased");
        let unload_err = busy_client.unload_idle_models().await.unwrap_err();
        assert!(unload_err.to_string().contains("active session"));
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

    #[tokio::test]
    async fn daemon_ipc_routes_external_studio_control_page_and_capture() -> Result<()> {
        use crate::daemon::studio_capture_region::StudioCaptureRegion;
        use crate::daemon::studio_window_reply::StudioWindowReply;
        use crate::ui_egui::nav::PageKind;
        use tokio::sync::oneshot;

        let root = tempfile::tempdir()?;
        let app_home = AppHome(root.path().join("app"));
        let cancel = CancellationToken::new();
        let host = test_daemon(&app_home, root.path(), &cancel).await?;

        let stop_control = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop_control);
        let control_home = app_home.clone();
        let control_task = tokio::spawn(async move {
            let client = DaemonClient::connect_if_running(&control_home)
                .await?
                .expect("daemon reachable for studio control");
            client
                .serve_studio_control(
                    Some(777),
                    || stop_flag.load(Ordering::Acquire),
                    |command| {
                        let (tx, rx) = oneshot::channel();
                        let reply = match command {
                            StudioWindowCommand::SelectPage { page } => {
                                StudioWindowReply::PageSelected {
                                    page,
                                    hwnd: Some(777),
                                }
                            }
                            StudioWindowCommand::Compose { .. }
                            | StudioWindowCommand::Recovery { .. }
                            | StudioWindowCommand::SelectHistory { .. } => {
                                StudioWindowReply::Error {
                                    message: "Unsupported by capture fixture".into(),
                                }
                            }
                            StudioWindowCommand::Capture { region } => {
                                let (width, height) =
                                    region.map_or((64, 32), |r| (r.width, r.height));
                                StudioWindowReply::Captured {
                                    png_bytes: vec![137, 80, 78, 71],
                                    width,
                                    height,
                                    hwnd: Some(777),
                                }
                            }
                        };
                        let _ = tx.send(reply);
                        rx
                    },
                )
                .await
        });

        tokio::time::sleep(Duration::from_millis(60)).await;
        let caller_token = CancellationToken::new();
        let mut caller = DaemonClient::connect_if_running(&app_home)
            .await?
            .expect("daemon reachable for caller");
        let page_reply = caller_token
            .with_async_scope(async |scope| {
                caller
                    .select_studio_page(Some(777), PageKind::Backlog, &scope)
                    .await
            })
            .await?;
        assert_eq!(
            page_reply,
            StudioWindowReply::PageSelected {
                page: PageKind::Backlog,
                hwnd: Some(777),
            }
        );

        let region = StudioCaptureRegion::new(2, 3, 20, 10)?;
        let capture_reply = caller_token
            .with_async_scope(async |scope| {
                caller
                    .capture_studio_window(Some(777), Some(region), &scope)
                    .await
            })
            .await?;
        assert_eq!(
            capture_reply,
            StudioWindowReply::Captured {
                png_bytes: vec![137, 80, 78, 71],
                width: 20,
                height: 10,
                hwnd: Some(777),
            }
        );

        stop_control.store(true, Ordering::Release);
        control_task.await??;
        host.request_shutdown("test complete");
        host.wait_for_shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn restoring_studio_window_visibility_cancels_pending_idle_countdown() -> Result<()> {
        let root = tempfile::tempdir()?;
        let app_home = AppHome(root.path().join("app"));
        let cache_home = CacheHome(root.path().join("cache"));
        let cancel = CancellationToken::new();
        let host = DaemonHost::start_with_driver(
            app_home,
            cache_home,
            15,
            cancel,
            Arc::new(SilentTestDriver),
        )
        .await?;

        host.register_studio_window();
        assert_eq!(host.status_snapshot().studio_windows, 1);
        assert_eq!(host.status_snapshot().idle_remaining_secs, None);

        // Relinquishing the window (X-close into resident tray mode) lets idle countdown start.
        host.set_studio_window_visible(false);
        tokio::time::sleep(Duration::from_millis(1_150)).await;
        assert_eq!(host.status_snapshot().studio_windows, 0);
        assert!(host.status_snapshot().idle_remaining_secs.is_some());

        // Restoring the window clears the countdown immediately without waiting for the next monitor tick.
        host.set_studio_window_visible(true);
        let restored = host.status_snapshot();
        assert_eq!(restored.studio_windows, 1);
        assert_eq!(restored.idle_remaining_secs, None);

        host.request_shutdown("test complete");
        host.wait_for_shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn stop_session_cancels_active_session_and_unblocks_unload_idle_models() -> Result<()> {
        let root = tempfile::tempdir()?;
        let app_home = AppHome(root.path().join("app"));
        let cache_home = CacheHome(root.path().join("cache"));
        let cancel = CancellationToken::new();
        let host = DaemonHost::start_with_driver(
            app_home.clone(),
            cache_home,
            15,
            cancel,
            Arc::new(SilentTestDriver),
        )
        .await?;

        // Simulate a resident Whisper model loaded in SharedModelHost.
        host.scheduler().run_when_idle(|model_host| {
            model_host.mark_whisper_loaded_for_test(crate::paths::WhisperModelDir::from(
                std::path::PathBuf::from("test-whisper-model"),
            ));
        })?;
        assert!(host.has_loaded_models());

        // Acquire an active CTMP listen session lease; unloading must be blocked while active.
        let lease = host.multiplexer().acquire_session(
            MicDeviceKey::new(None),
            MicSessionKind::CtmpListen,
            "CTMP listen",
            "words",
        )?;
        let session_id = lease.session_id();
        let session_token = lease.cancellation_token().clone();
        assert!(host.has_active_work());
        let _rejection = host.unload_idle_models().unwrap_err();

        // Stop the session over IPC (same path used by external Studio Daemon view).
        let mut client = DaemonClient::connect_if_running(&app_home)
            .await?
            .expect("daemon reachable for stop_session");
        let ack = client.stop_session(&session_id.to_string()).await?;
        assert!(ack.contains("Requested stop"));
        assert!(session_token.is_cancelled());

        // Releasing the cancelled lease immediately allows unload_idle_models to succeed.
        lease.release("stopped by daemon");
        assert!(!host.has_active_work());
        assert!(host.unload_idle_models()?);
        assert!(!host.has_loaded_models());
        assert!(!host.status_snapshot().models.whisper_loaded);

        host.request_shutdown("test complete");
        host.wait_for_shutdown().await;
        Ok(())
    }
}
