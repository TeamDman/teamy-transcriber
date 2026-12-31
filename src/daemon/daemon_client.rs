use super::backlog_entry::BacklogEntry;
use super::daemon_endpoint::DaemonEndpoint;
use super::daemon_request::DaemonRequest;
use super::daemon_response::DaemonResponse;
use super::daemon_status_report::DaemonStatusReport;
use super::daemon_transport::LocalStream;
use super::daemon_transport::connect_local;
use super::daemon_transport::read_json_line;
use super::daemon_transport::write_json_line;
use super::detached_process::spawn_detached_daemon;
use super::idle_shutdown_tracker::DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES;
use super::session_event::SessionEvent;
use super::studio_capture_region::StudioCaptureRegion;
use super::studio_window_command::StudioWindowCommand;
use super::studio_window_reply::StudioWindowReply;
use crate::cli::recording::transcribe::RecordingTranscribeArgs;
use crate::cli::recording::transcribe::RecordingTranscribeReport;
use crate::cli::transcribe::TranscribeArgs;
use crate::cli::transcribe::TranscribeOutput;
use crate::live_microphone::recovery::RecoveryAction;
use crate::live_microphone::recovery::RecoveryReport;
use crate::paths::APP_HOME_ENV_VAR;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::ui_egui::nav::PageKind;
use eyre::Result;
use eyre::bail;
use eyre::eyre;
use std::path::Path;
use std::sync::mpsc::SyncSender;
use std::sync::mpsc::sync_channel;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationScope;
use teamy_cancellation::CancellationToken;
use tokio::io::BufReader;
use tokio::io::ReadHalf;
use tokio::io::WriteHalf;
use tokio::sync::mpsc::unbounded_channel;
use tokio::sync::oneshot::Receiver as OneshotReceiver;

/// Environment variable that forces direct standalone execution without contacting a daemon.
pub const NO_DAEMON_ENV_VAR: &str = "TEAMY_TRANSCRIBER_NO_DAEMON";
/// Environment variable that explicitly enables daemon auto-start even for custom app homes.
pub const AUTOSTART_DAEMON_ENV_VAR: &str = "TEAMY_TRANSCRIBER_AUTOSTART_DAEMON";

/// Local IPC client for communicating with a resident [`super::DaemonHost`].
pub struct DaemonClient {
    speech_selection: bool,
    pub(super) window_pcm: bool,
    #[cfg(feature = "tinyasr-cpu")]
    tinyasr_cpu: bool,
    reader: BufReader<ReadHalf<LocalStream>>,
    writer: WriteHalf<LocalStream>,
}

impl std::fmt::Debug for DaemonClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonClient").finish_non_exhaustive()
    }
}

impl DaemonClient {
    pub(super) fn require_speech_selection(&self) -> Result<()> {
        eyre::ensure!(
            self.speech_selection,
            "the running daemon predates speech model selection. Finish active sessions before restarting it with the current build"
        );
        Ok(())
    }

    /// Whether daemon usage has been explicitly disabled by environment variable.
    #[must_use]
    pub fn is_daemon_disabled() -> bool {
        std::env::var(NO_DAEMON_ENV_VAR)
            .is_ok_and(|val| matches!(val.trim(), "1" | "true" | "TRUE" | "yes" | "on"))
    }

    /// Whether auto-starting a background daemon is appropriate for `app_home`.
    ///
    /// Returns `true` for normal user homes (where `TEAMY_TRANSCRIBER_HOME_DIR` is not
    /// overridden and `app_home` is not inside the system temp directory) or when
    /// `TEAMY_TRANSCRIBER_AUTOSTART_DAEMON=1`.
    #[must_use]
    pub fn should_autostart(app_home: &AppHome) -> bool {
        if Self::is_daemon_disabled() {
            return false;
        }
        if std::env::var(AUTOSTART_DAEMON_ENV_VAR)
            .is_ok_and(|val| matches!(val.trim(), "1" | "true" | "TRUE" | "yes" | "on"))
        {
            return true;
        }
        if std::env::var_os(APP_HOME_ENV_VAR).is_some() {
            return false;
        }
        !app_home.as_ref().starts_with(std::env::temp_dir())
    }

    /// Connect to an already-running daemon for `app_home`, returning `Ok(None)` when absent.
    ///
    /// Automatically cleans up stale endpoint descriptors whose daemon no longer holds the lock.
    ///
    /// # Errors
    ///
    /// Returns an error only if the endpoint file exists and is unreadable/malformed.
    pub async fn connect_if_running(app_home: &AppHome) -> Result<Option<Self>> {
        if Self::is_daemon_disabled() {
            return Ok(None);
        }
        let Some(endpoint) = DaemonEndpoint::load(app_home)? else {
            return Ok(None);
        };
        if let Ok(stream) = connect_local(&endpoint.address).await {
            let window_pcm = endpoint.window_pcm
                && endpoint.app_home == app_home.display().to_string()
                && super::daemon_transport::local_window_peer(&stream, &endpoint);
            let (read_half, write_half) = tokio::io::split(stream);
            Ok(Some(Self {
                speech_selection: endpoint.speech_selection,
                window_pcm,
                #[cfg(feature = "tinyasr-cpu")]
                tinyasr_cpu: endpoint.tinyasr_cpu,
                reader: BufReader::new(read_half),
                writer: write_half,
            }))
        } else {
            DaemonEndpoint::remove_if_stale(app_home);
            Ok(None)
        }
    }

    /// Connect to a running daemon or spawn a detached background daemon and wait until ready.
    ///
    /// # Errors
    ///
    /// Returns an error if spawning or connecting to the daemon fails before readiness timeout.
    pub async fn connect_or_start(
        app_home: &AppHome,
        cache_home: &CacheHome,
        idle_timeout_minutes: u32,
    ) -> Result<Self> {
        let exe = std::env::current_exe()?;
        Self::connect_or_start_with_executable(&exe, app_home, cache_home, idle_timeout_minutes)
            .await
    }

    /// Connect to a running daemon or spawn `executable` as a detached background daemon and
    /// wait until it accepts local IPC connections.
    ///
    /// # Errors
    ///
    /// Returns an error if spawning or connecting to the daemon fails before readiness timeout.
    pub async fn connect_or_start_with_executable(
        executable: &Path,
        app_home: &AppHome,
        cache_home: &CacheHome,
        idle_timeout_minutes: u32,
    ) -> Result<Self> {
        if let Some(client) = Self::connect_if_running(app_home).await? {
            return Ok(client);
        }
        spawn_detached_daemon(executable, app_home, cache_home, idle_timeout_minutes)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(client) = Self::connect_if_running(app_home).await? {
                return Ok(client);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        bail!("timed out waiting for resident teamy-transcriber daemon to accept IPC connections");
    }

    /// Query daemon status, shared model residency, active mic leases, sessions, and backlog depth.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure or unexpected response framing.
    pub async fn status(&mut self) -> Result<DaemonStatusReport> {
        match self.request_once(&DaemonRequest::Status).await? {
            DaemonResponse::Status { report } => Ok(report),
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            other => Err(eyre!("unexpected daemon status response: {other:?}")),
        }
    }

    pub(crate) fn require_recovery(&self) -> Result<()> {
        eyre::ensure!(
            self.window_pcm,
            "a current local daemon for this application home is required for recovery"
        );
        Ok(())
    }

    /// Query or retry the regular library in the owning process.
    /// The reply contains status only. No device is opened and no text is shared.
    ///
    /// # Errors
    ///
    /// Returns an error for incompatible owners, invalid requests or lost IPC.
    /// Check status before retrying an interrupted operation.
    pub async fn recover(&mut self, action: RecoveryAction) -> Result<RecoveryReport> {
        self.require_recovery()?;
        match self
            .request_once(&DaemonRequest::Recovery { action })
            .await?
        {
            DaemonResponse::Recovery { report } => Ok(report),
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            _ => Err(eyre!(
                "unexpected recovery reply. Check status before retrying"
            )),
        }
    }

    /// Query the live transcription priority backlog.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure or unexpected response framing.
    pub async fn backlog(&mut self) -> Result<Vec<BacklogEntry>> {
        match self.request_once(&DaemonRequest::Backlog).await? {
            DaemonResponse::Backlog { entries } => Ok(entries),
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            other => Err(eyre!("unexpected daemon backlog response: {other:?}")),
        }
    }

    /// Ask the running daemon to shut down gracefully.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure or unexpected response framing.
    pub async fn stop(&mut self) -> Result<String> {
        match self.request_once(&DaemonRequest::Stop).await? {
            DaemonResponse::Ack { message } => Ok(message),
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            other => Err(eyre!("unexpected daemon stop response: {other:?}")),
        }
    }

    /// Ask the running daemon to safely unload idle shared models.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure, if active sessions/jobs block unloading, or on unexpected framing.
    pub async fn unload_idle_models(&mut self) -> Result<String> {
        match self.request_once(&DaemonRequest::UnloadIdleModels).await? {
            DaemonResponse::Ack { message } => Ok(message),
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            other => Err(eyre!(
                "unexpected daemon unload-idle-models response: {other:?}"
            )),
        }
    }

    /// Ask the running daemon to stop one active live session by ID without affecting siblings.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure, invalid session ID, or unexpected framing.
    pub async fn stop_session(&mut self, session_id: &str) -> Result<String> {
        match self
            .request_once(&DaemonRequest::StopSession {
                session_id: session_id.to_owned(),
            })
            .await?
        {
            DaemonResponse::Ack { message } => Ok(message),
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            other => Err(eyre!("unexpected daemon stop-session response: {other:?}")),
        }
    }

    /// Ask the running daemon to focus an open Studio window (or report that none is open).
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure or unexpected response framing.
    pub async fn open_or_focus_studio(&mut self) -> Result<(bool, String)> {
        match self.request_once(&DaemonRequest::OpenOrFocusStudio).await? {
            DaemonResponse::StudioWindowAction {
                opened_or_focused,
                message,
            } => Ok((opened_or_focused, message)),
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            other => Err(eyre!("unexpected daemon focus response: {other:?}")),
        }
    }

    /// Register a Studio window with an externally running daemon.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure.
    pub async fn register_studio_window(&mut self) -> Result<()> {
        match self
            .request_once(&DaemonRequest::RegisterStudioWindow)
            .await?
        {
            DaemonResponse::Ack { .. } => Ok(()),
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            other => Err(eyre!(
                "unexpected daemon register-window response: {other:?}"
            )),
        }
    }

    /// Unregister a Studio window from an externally running daemon and read its close policy.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure.
    pub async fn unregister_studio_window(
        &mut self,
    ) -> Result<super::window_close_decision::WindowCloseDecision> {
        match self
            .request_once(&DaemonRequest::UnregisterStudioWindow)
            .await?
        {
            DaemonResponse::WindowClosePolicy { decision } => Ok(decision),
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            other => Err(eyre!(
                "unexpected daemon unregister-window response: {other:?}"
            )),
        }
    }

    /// Ask an attached Studio window to switch to `page`.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure, cancellation, or if no matching Studio window responds.
    pub async fn select_studio_page(
        &mut self,
        hwnd: Option<isize>,
        page: PageKind,
        cancellation: &CancellationScope,
    ) -> Result<StudioWindowReply> {
        write_json_line(
            &mut self.writer,
            &DaemonRequest::SelectStudioPage { hwnd, page },
        )
        .await?;
        let response = tokio::select! {
            () = cancellation.cancelled() => return Err(eyre!("window page command cancelled")),
            frame = read_json_line::<_, DaemonResponse>(&mut self.reader) => frame?,
        };
        match response {
            Some(DaemonResponse::StudioWindowControl { reply }) => Ok(reply),
            Some(DaemonResponse::Error { message }) => Err(eyre!("{message}")),
            other => Err(eyre!("unexpected daemon window-page response: {other:?}")),
        }
    }

    /// Never spawns or focuses Studio, retries a text edit or includes payloads in diagnostics.
    pub(crate) async fn transcript_control(
        &mut self,
        hwnd: Option<isize>,
        command: StudioWindowCommand,
        cancellation: &CancellationScope,
    ) -> Result<StudioWindowReply> {
        cancellation.bail_if_cancelled()?;
        write_json_line(
            &mut self.writer,
            &DaemonRequest::TranscriptControl { hwnd, command },
        )
        .await?;
        let response = tokio::select! {
            () = cancellation.cancelled() => return Err(eyre!("Transcript command cancelled. Check status before retrying.")),
            frame = read_json_line::<_, DaemonResponse>(&mut self.reader) => frame?,
        };
        match response {
            Some(DaemonResponse::StudioWindowControl { reply }) => Ok(reply),
            Some(DaemonResponse::Error { message }) => Err(eyre!("{message}")),
            _ => Err(eyre!(
                "Unexpected transcript control response. Check status before retrying."
            )),
        }
    }

    /// Ask an attached Studio window to capture its current rendered frame as PNG bytes.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure, cancellation, or if no matching Studio window responds.
    pub async fn capture_studio_window(
        &mut self,
        hwnd: Option<isize>,
        region: Option<StudioCaptureRegion>,
        cancellation: &CancellationScope,
    ) -> Result<StudioWindowReply> {
        write_json_line(
            &mut self.writer,
            &DaemonRequest::CaptureStudioWindow { hwnd, region },
        )
        .await?;
        let response = tokio::select! {
            () = cancellation.cancelled() => return Err(eyre!("window capture cancelled")),
            frame = read_json_line::<_, DaemonResponse>(&mut self.reader) => frame?,
        };
        match response {
            Some(DaemonResponse::StudioWindowControl { reply }) => Ok(reply),
            Some(DaemonResponse::Error { message }) => Err(eyre!("{message}")),
            other => Err(eyre!(
                "unexpected daemon window-capture response: {other:?}"
            )),
        }
    }

    /// Attach an external Studio window as a bidirectional control target for the daemon.
    ///
    /// Calls `on_command` for every incoming [`StudioWindowCommand`] and forwards replies back
    /// until `stop` returns `true`, the daemon cancels, or the stream closes.
    ///
    /// # Errors
    ///
    /// Returns an error if the control stream handshake or transport fails.
    pub async fn serve_studio_control<F, S>(
        mut self,
        hwnd: Option<isize>,
        should_stop: S,
        mut on_command: F,
    ) -> Result<()>
    where
        S: Fn() -> bool,
        F: FnMut(StudioWindowCommand) -> OneshotReceiver<StudioWindowReply>,
    {
        write_json_line(
            &mut self.writer,
            &DaemonRequest::AttachStudioControl { hwnd },
        )
        .await?;
        match read_json_line::<_, DaemonResponse>(&mut self.reader).await? {
            Some(DaemonResponse::StudioControlAttached { .. }) => {}
            Some(DaemonResponse::Error { message }) => return Err(eyre!("{message}")),
            other => {
                return Err(eyre!(
                    "unexpected daemon attach-studio-control response: {other:?}"
                ));
            }
        }
        let (reply_tx, mut reply_rx) = unbounded_channel::<(u64, StudioWindowReply)>();
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    if should_stop() {
                        return Ok(());
                    }
                }
                next_reply = reply_rx.recv() => {
                    if let Some((request_id, reply)) = next_reply {
                        write_json_line(
                            &mut self.writer,
                            &DaemonRequest::StudioControlReply { request_id, reply },
                        )
                        .await?;
                    }
                }
                incoming = read_json_line::<_, DaemonResponse>(&mut self.reader) => {
                    match incoming? {
                        Some(DaemonResponse::StudioControlRequest { request_id, command }) => {
                            let rx = on_command(command);
                            let tx = reply_tx.clone();
                            tokio::spawn(async move {
                                let reply = rx.await.unwrap_or_else(|_dropped| {
                                    StudioWindowReply::Error {
                                        message: "Studio window dropped control request".to_owned(),
                                    }
                                });
                                let _ = tx.send((request_id, reply));
                            });
                        }
                        Some(DaemonResponse::Error { message }) => return Err(eyre!("{message}")),
                        Some(other) => {
                            return Err(eyre!(
                                "unexpected daemon control stream frame: {other:?}"
                            ));
                        }
                        None => return Ok(()),
                    }
                }
            }
        }
    }

    #[cfg(feature = "tinyasr-cpu")]
    pub(crate) async fn compare_speech(
        &mut self,
        model_dir: std::path::PathBuf,
        audio: std::path::PathBuf,
        glossary: Option<String>,
        cancel: &CancellationScope,
    ) -> Result<crate::speech::Comparison> {
        self.require_speech_selection()?;
        eyre::ensure!(
            self.tinyasr_cpu,
            "the running daemon was built without TinyASR support"
        );
        let request = DaemonRequest::CompareSpeech {
            model_dir,
            audio,
            glossary,
        };
        let response = tokio::select! {
            ()=cancel.cancelled()=>return Err(eyre!("comparison cancelled")),
            response=self.request_once(&request)=>response?,
        };
        match response {
            DaemonResponse::SpeechComparison { report } => Ok(*report),
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            _ => Err(eyre!("unexpected daemon comparison response")),
        }
    }

    /// Resolve paths at the submitting process, before crossing into a
    /// resident daemon which may have started in a different directory.
    pub(crate) fn caller_path(path: impl AsRef<Path>) -> Result<String> {
        std::path::absolute(path)?
            .into_os_string()
            .into_string()
            .map_err(|_non_utf8| eyre!("IPC paths must be UTF-8"))
    }

    pub(crate) async fn transcribe_recording(
        &mut self,
        args: RecordingTranscribeArgs,
        cancel: &CancellationScope,
    ) -> Result<RecordingTranscribeReport> {
        self.require_speech_selection()?;
        cancel.bail_if_cancelled()?;
        let request = DaemonRequest::TranscribeRecording { args };
        let response = tokio::select! {
            ()=cancel.cancelled()=>return Err(eyre!("recording transcription cancelled")),
            response=self.request_once(&request)=>response?,
        };
        match response {
            DaemonResponse::RecordingResult { report } => Ok(*report),
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            _ => Err(eyre!("unexpected daemon recording response")),
        }
    }

    /// Run file transcription through the daemon's priority scheduler and shared model host.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure, cancellation, or remote transcription failure.
    pub async fn transcribe_files(
        &mut self,
        args: TranscribeArgs,
        allow_batch_sidecars: bool,
        cancellation: &CancellationToken,
    ) -> Result<TranscribeOutput> {
        self.require_speech_selection()?;
        let mut args = args;
        for path in args
            .sources
            .iter_mut()
            .chain(args.output.iter_mut())
            .chain(args.model_dir.iter_mut())
            .chain(args.phone_model_dir.iter_mut())
        {
            *path = Self::caller_path(&*path)?;
        }
        write_json_line(
            &mut self.writer,
            &DaemonRequest::TranscribeFiles {
                args,
                allow_batch_sidecars,
            },
        )
        .await?;
        let response = tokio::select! {
            () = cancellation.cancelled() => return Err(eyre!("transcription cancelled")),
            frame = read_json_line::<_, DaemonResponse>(&mut self.reader) => frame?,
        };
        match response {
            Some(DaemonResponse::TranscribeResult { output }) => Ok(output),
            Some(DaemonResponse::Error { message }) => Err(eyre!("{message}")),
            other => Err(eyre!("unexpected daemon transcribe response: {other:?}")),
        }
    }

    /// Stream live microphone utterances from a daemon-leased session.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure or remote session failure.
    pub async fn stream_listen<F>(
        &mut self,
        request: DaemonRequest,
        cancellation: &CancellationToken,
        mut on_event: F,
    ) -> Result<Option<String>>
    where
        F: FnMut(SessionEvent) -> Result<()>,
    {
        self.require_speech_selection()?;
        write_json_line(&mut self.writer, &request).await?;
        let mut session_id = None;
        loop {
            let frame = tokio::select! {
                () = cancellation.cancelled() => break,
                next = read_json_line::<_, DaemonResponse>(&mut self.reader) => next?,
            };
            match frame {
                Some(DaemonResponse::SessionStarted { session_id: id }) => {
                    session_id = Some(id);
                }
                Some(DaemonResponse::SessionEvent { event }) => {
                    on_event(event)?;
                }
                Some(DaemonResponse::StreamCompleted) | None => break,
                Some(DaemonResponse::Error { message }) => return Err(eyre!("{message}")),
                Some(other) => return Err(eyre!("unexpected daemon listen frame: {other:?}")),
            }
        }
        Ok(session_id)
    }

    /// Attune to an already-active daemon session's live event stream.
    ///
    /// # Errors
    ///
    /// Returns an error if the session does not exist or IPC fails.
    pub async fn attune_session<F>(
        &mut self,
        session_id: &str,
        cancellation: &CancellationToken,
        mut on_event: F,
    ) -> Result<()>
    where
        F: FnMut(SessionEvent) -> Result<()>,
    {
        write_json_line(
            &mut self.writer,
            &DaemonRequest::AttuneSession {
                session_id: session_id.to_owned(),
            },
        )
        .await?;
        loop {
            let frame = tokio::select! {
                () = cancellation.cancelled() => break,
                next = read_json_line::<_, DaemonResponse>(&mut self.reader) => next?,
            };
            match frame {
                Some(DaemonResponse::SessionStarted { .. }) => {}
                Some(DaemonResponse::SessionEvent { event }) => {
                    let ended = matches!(event, SessionEvent::Ended { .. });
                    on_event(event)?;
                    if ended {
                        break;
                    }
                }
                Some(DaemonResponse::StreamCompleted) | None => break,
                Some(DaemonResponse::Error { message }) => return Err(eyre!("{message}")),
                Some(other) => return Err(eyre!("unexpected daemon attune frame: {other:?}")),
            }
        }
        Ok(())
    }

    pub(super) async fn request_once(&mut self, request: &DaemonRequest) -> Result<DaemonResponse> {
        write_json_line(&mut self.writer, request).await?;
        read_json_line::<_, DaemonResponse>(&mut self.reader)
            .await?
            .ok_or_else(|| eyre::eyre!("daemon closed IPC connection without responding"))
    }

    /// Connect (or auto-start when appropriate) using a temporary single-thread Tokio runtime
    /// from synchronous callers.
    ///
    /// # Errors
    ///
    /// Returns an error if the temporary runtime cannot be created.
    pub fn try_focus_running_studio_blocking(app_home: &AppHome) -> Result<Option<bool>> {
        if Self::is_daemon_disabled() {
            return Ok(None);
        }
        Self::block_on(async {
            let Some(mut client) = Self::connect_if_running(app_home).await? else {
                return Ok(None);
            };
            let (focused, _) = client.open_or_focus_studio().await?;
            Ok(Some(focused))
        })
    }

    /// Synchronously query status + backlog from an external running daemon (for UI background polling).
    ///
    /// # Errors
    ///
    /// Returns an error if the runtime cannot be initialized or IPC fails.
    pub fn poll_snapshot_blocking(
        app_home: &AppHome,
    ) -> Result<Option<(DaemonStatusReport, Vec<BacklogEntry>)>> {
        Self::block_on(async {
            let Some(mut status_client) = Self::connect_if_running(app_home).await? else {
                return Ok(None);
            };
            let status = status_client.status().await?;
            let backlog = status_client.backlog().await?;
            Ok(Some((status, backlog)))
        })
    }

    /// Stream live microphone utterances from a daemon-leased session into a bounded
    /// synchronous channel with cooperative backpressure and cancellation.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure or remote session failure.
    pub async fn stream_listen_to_channel(
        &mut self,
        request: DaemonRequest,
        cancellation: &CancellationToken,
        event_tx: &SyncSender<SessionEvent>,
    ) -> Result<Option<String>> {
        use std::sync::mpsc::TrySendError;

        self.require_speech_selection()?;
        write_json_line(&mut self.writer, &request).await?;
        let mut session_id = None;
        loop {
            let frame = tokio::select! {
                () = cancellation.cancelled() => break,
                next = read_json_line::<_, DaemonResponse>(&mut self.reader) => next?,
            };
            match frame {
                Some(DaemonResponse::SessionStarted { session_id: id }) => {
                    session_id = Some(id);
                }
                Some(DaemonResponse::SessionEvent { event }) => {
                    let mut pending = event;
                    loop {
                        match event_tx.try_send(pending) {
                            Ok(()) => break,
                            Err(TrySendError::Disconnected(_)) => return Ok(session_id),
                            Err(TrySendError::Full(returned)) => {
                                pending = returned;
                                tokio::select! {
                                    () = cancellation.cancelled() => return Ok(session_id),
                                    () = tokio::time::sleep(Duration::from_millis(5)) => {}
                                }
                            }
                        }
                    }
                }
                Some(DaemonResponse::StreamCompleted) | None => break,
                Some(DaemonResponse::Error { message }) => return Err(eyre!("{message}")),
                Some(other) => return Err(eyre!("unexpected daemon listen frame: {other:?}")),
            }
        }
        Ok(session_id)
    }

    /// Connect to the resident daemon (auto-starting when appropriate) and stream a live listen
    /// session while delivering every [`SessionEvent`] to `on_event` on the caller's synchronous
    /// thread — strictly outside the inner Tokio runtime.
    ///
    /// Pumping events across a bounded synchronous channel guarantees that blocking `Write` sinks
    /// (such as CTMP's `TranscriptSink`, which calls `tokio::sync::mpsc::Sender::blocking_send`)
    /// never panic with `"Cannot block the current thread from within a runtime"`, even when
    /// invoked from inside `tokio::task::spawn_blocking`.
    ///
    /// Returns `Ok(true)` when routed through a daemon, or `Ok(false)` when daemon mode is
    /// disabled or unavailable.
    ///
    /// # Errors
    ///
    /// Returns an error on IPC failure, sink callback failure, or bridge thread panic.
    pub fn stream_listen_blocking<F>(
        app_home: &AppHome,
        cache_home: &CacheHome,
        request: DaemonRequest,
        cancellation: &CancellationScope,
        mut on_event: F,
    ) -> Result<bool>
    where
        F: FnMut(SessionEvent) -> Result<()>,
    {
        if Self::is_daemon_disabled() {
            return Ok(false);
        }
        let (event_tx, event_rx) = sync_channel::<SessionEvent>(64);
        let worker_cancel = CancellationToken::new();
        let worker_cancel_thread = worker_cancel.clone();
        let app_home_owned = app_home.clone();
        let cache_home_owned = cache_home.clone();
        let scope_cancel = cancellation.clone();

        std::thread::scope(|scope| {
            let worker = scope.spawn(move || -> Result<bool> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                runtime.block_on(async move {
                    let Some(mut client) =
                        Self::connect_for_workload(&app_home_owned, &cache_home_owned).await?
                    else {
                        return Ok(false);
                    };
                    let watcher_token = worker_cancel_thread.clone();
                    let watcher = tokio::spawn(async move {
                        scope_cancel.cancelled().await;
                        watcher_token.request_cancel("live listen caller cancelled");
                    });
                    let stream_result = client
                        .stream_listen_to_channel(request, &worker_cancel_thread, &event_tx)
                        .await;
                    watcher.abort();
                    drop(event_tx);
                    stream_result?;
                    Ok(true)
                })
            });

            let mut callback_error: Option<eyre::Report> = None;
            for event in event_rx {
                if let Err(error) = on_event(event) {
                    worker_cancel.request_cancel("live listen sink failed");
                    callback_error = Some(error);
                    break;
                }
            }

            let worker_outcome = worker
                .join()
                .map_err(|payload| format_bridge_panic(&*payload))?;
            if let Some(error) = callback_error {
                return Err(error);
            }
            worker_outcome
        })
    }

    /// Run an async daemon IPC future safely from synchronous code, even when called
    /// inside an active Tokio runtime thread.
    ///
    /// # Errors
    ///
    /// Returns an error if the temporary runtime cannot be created, the bridge thread panics
    /// (preserving the panic payload and backtrace), or the future returns an error.
    pub fn block_on<F, T>(future: F) -> Result<T>
    where
        F: Future<Output = Result<T>> + Send,
        T: Send,
    {
        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|scope| {
                scope
                    .spawn(move || {
                        let runtime = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()?;
                        runtime.block_on(future)
                    })
                    .join()
                    .map_err(|payload| format_bridge_panic(&*payload))?
            })
        } else {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(future)
        }
    }

    /// Connect to a running daemon, or auto-start one when appropriate.
    ///
    /// Returns `Ok(None)` when daemon mode is disabled or auto-start is skipped.
    ///
    /// # Errors
    ///
    /// Returns an error on discovery or start failure. An unreachable resident
    /// must not cause a second copy of its model to load.
    pub async fn connect_for_workload(
        app_home: &AppHome,
        cache_home: &CacheHome,
    ) -> Result<Option<Self>> {
        if Self::is_daemon_disabled() {
            return Ok(None);
        }
        if let Some(client) = Self::connect_if_running(app_home).await? {
            return Ok(Some(client));
        }
        if !Self::should_autostart(app_home) {
            if DaemonEndpoint::load(app_home)?.is_some() {
                bail!("resident daemon is unavailable; retry after it starts or finishes");
            }
            return Ok(None);
        }
        // A slow or temporarily unreachable owner might already have a model
        // resident. Never load another one as an implicit recovery path.
        Self::connect_or_start(app_home, cache_home, DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES)
            .await
            .map(Some)
    }
}

fn format_bridge_panic(payload: &(dyn std::any::Any + Send)) -> eyre::Report {
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("<non-string panic payload>");
    let backtrace = std::backtrace::Backtrace::force_capture();
    eyre!("daemon IPC bridge thread panicked: {message}\nBacktrace:\n{backtrace}")
}

#[cfg(test)]
mod tests {
    use super::DaemonClient;
    use crate::paths::AppHome;
    use tempfile::tempdir;

    #[tokio::test]
    async fn blocking_helpers_do_not_panic_inside_active_tokio_runtime() {
        let temp = tempdir().expect("tempdir");
        let app_home = AppHome(temp.path().to_path_buf());
        let focus = DaemonClient::try_focus_running_studio_blocking(&app_home)
            .expect("try_focus_running_studio_blocking inside runtime");
        assert_eq!(focus, None);
        let snapshot = DaemonClient::poll_snapshot_blocking(&app_home)
            .expect("poll_snapshot_blocking inside runtime");
        assert!(snapshot.is_none());
    }

    #[tokio::test]
    async fn block_on_preserves_panic_payload_and_backtrace_instead_of_erasing_details() {
        let error = DaemonClient::block_on(async {
            panic!("synthetic daemon bridge failure payload");
            #[expect(unreachable_code, reason = "explicit panic test")]
            Ok::<(), eyre::Report>(())
        })
        .unwrap_err();
        let text = format!("{error:#}");
        assert!(
            text.contains("synthetic daemon bridge failure payload"),
            "expected panic payload to be preserved, got: {text}"
        );
        assert!(
            text.contains("Backtrace:"),
            "expected captured backtrace in panic report, got: {text}"
        );
    }
}
