//! Non-blocking bridge connecting Studio UI to either an in-process or external resident daemon.
//!
//! Never performs blocking IPC or filesystem I/O on the `egui` render thread.

use crate::daemon::BacklogEntry;
use crate::daemon::DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES;
use crate::daemon::DaemonClient;
use crate::daemon::DaemonHost;
use crate::daemon::DaemonRuntimeHandle;
use crate::daemon::DaemonStatusReport;
use crate::daemon::SessionEvent;
use crate::daemon::SessionId;
use crate::daemon::WindowCloseDecision;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use eframe::egui::Context;
use eyre::Result;
use eyre::eyre;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::Duration;
use teamy_cancellation::CancellationToken;
use tokio::sync::broadcast;

/// Bridge between `StudioApp` and the resident shared-model daemon.
pub struct StudioDaemonBridge {
    in_process: Option<DaemonRuntimeHandle>,
    external_status: Arc<Mutex<DaemonStatusReport>>,
    external_backlog: Arc<Mutex<Vec<BacklogEntry>>>,
    external_stop: Arc<AtomicBool>,
    external_poller: Option<JoinHandle<()>>,
    external_app_home: Option<AppHome>,
}

impl std::fmt::Debug for StudioDaemonBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StudioDaemonBridge")
            .field("in_process", &self.in_process.is_some())
            .field("external_attached", &self.external_app_home.is_some())
            .finish_non_exhaustive()
    }
}

impl StudioDaemonBridge {
    /// Start an in-process resident daemon for Studio, or attach to an already-running external daemon.
    ///
    /// When `headless` is `true` (bounded virtual-viewport checks) or daemon mode is disabled via
    /// environment variable, returns an inert bridge with no background threads.
    /// Note that `--no-capture` disables live microphone capture only; Studio still hosts or
    /// attaches to the resident daemon so CLI/CTMP jobs appear in the Backlog view.
    #[must_use]
    pub fn start_or_attach(
        app_home: &AppHome,
        cache_home: &CacheHome,
        idle_timeout_minutes: u32,
        ctx: Context,
        headless: bool,
    ) -> Self {
        let idle_default = DaemonStatusReport::not_running(idle_timeout_minutes);
        if headless || DaemonClient::is_daemon_disabled() {
            return Self {
                in_process: None,
                external_status: Arc::new(Mutex::new(idle_default)),
                external_backlog: Arc::new(Mutex::new(Vec::new())),
                external_stop: Arc::new(AtomicBool::new(true)),
                external_poller: None,
                external_app_home: None,
            };
        }

        match DaemonRuntimeHandle::start(
            app_home.clone(),
            cache_home.clone(),
            idle_timeout_minutes,
            CancellationToken::new(),
        ) {
            Ok(runtime) => {
                let focus_ctx = ctx;
                runtime.host().set_focus_callback(Arc::new(move || {
                    focus_ctx.request_repaint();
                }));
                runtime.host().register_studio_window();
                tracing::info!(
                    endpoint = %runtime.host().endpoint().address,
                    "Studio started in-process resident daemon"
                );
                Self {
                    in_process: Some(runtime),
                    external_status: Arc::new(Mutex::new(idle_default)),
                    external_backlog: Arc::new(Mutex::new(Vec::new())),
                    external_stop: Arc::new(AtomicBool::new(true)),
                    external_poller: None,
                    external_app_home: None,
                }
            }
            Err(error) => {
                tracing::info!(
                    error = %format!("{error:#}"),
                    "In-process daemon lock held; attaching Studio to external resident daemon"
                );
                let external_status = Arc::new(Mutex::new(idle_default));
                let external_backlog = Arc::new(Mutex::new(Vec::new()));
                let external_stop = Arc::new(AtomicBool::new(false));
                let poller = spawn_external_poller(
                    app_home.clone(),
                    Arc::clone(&external_status),
                    Arc::clone(&external_backlog),
                    Arc::clone(&external_stop),
                    ctx,
                );
                Self {
                    in_process: None,
                    external_status,
                    external_backlog,
                    external_stop,
                    external_poller: poller,
                    external_app_home: Some(app_home.clone()),
                }
            }
        }
    }

    /// Reference to the in-process [`DaemonHost`] when Studio owns the daemon.
    #[must_use]
    pub fn in_process_host(&self) -> Option<Arc<DaemonHost>> {
        self.in_process.as_ref().map(|rt| Arc::clone(rt.host()))
    }

    /// Non-blocking snapshot of current daemon status for the render thread.
    #[must_use]
    pub fn status_snapshot(&self) -> DaemonStatusReport {
        if let Some(runtime) = &self.in_process {
            return runtime.host().status_snapshot();
        }
        self.external_status.lock().map_or_else(
            |_| DaemonStatusReport::not_running(DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES),
            |guard| guard.clone(),
        )
    }

    /// Non-blocking snapshot of the priority transcription backlog for the render thread.
    #[must_use]
    pub fn backlog_snapshot(&self) -> Vec<BacklogEntry> {
        if let Some(runtime) = &self.in_process {
            return runtime.host().backlog_snapshot();
        }
        self.external_backlog
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    /// Whether a second Studio launch asked to focus/restore this window.
    #[must_use]
    pub fn take_focus_window_request(&self) -> bool {
        self.in_process
            .as_ref()
            .is_some_and(|runtime| runtime.host().take_focus_window_request())
    }

    /// Whether the in-process daemon's Ollama-style idle timeout triggered shutdown.
    #[must_use]
    pub fn idle_shutdown_triggered(&self) -> bool {
        self.in_process
            .as_ref()
            .is_some_and(|runtime| runtime.host().cancellation_token().is_cancelled())
    }

    /// Evaluate the `X`-close policy: exit cleanly if idle, or keep resident in tray if other work is active.
    #[must_use]
    pub fn evaluate_window_close_policy(&self) -> WindowCloseDecision {
        self.in_process
            .as_ref()
            .map_or(WindowCloseDecision::ExitDaemon, |runtime| {
                runtime.host().evaluate_window_close_policy()
            })
    }

    /// Notify the in-process daemon whether the Studio window is currently visible or hidden to tray.
    pub fn set_studio_window_visible(&self, visible: bool) {
        if let Some(runtime) = &self.in_process {
            runtime.host().set_studio_window_visible(visible);
        }
    }

    /// Update the idle auto-shutdown timeout (in minutes; `0` disables auto-exit).
    pub fn set_idle_timeout_minutes(&self, minutes: u32) {
        if let Some(runtime) = &self.in_process {
            runtime.host().set_idle_timeout_minutes(minutes);
        }
    }

    /// Stop one active daemon session without disturbing sibling sessions.
    pub fn stop_session(&self, session_id: SessionId) {
        if let Some(runtime) = &self.in_process {
            let _ = runtime.host().multiplexer().stop_session(session_id);
        }
    }

    /// Subscribe to live [`SessionEvent`]s for an active in-process daemon session.
    ///
    /// # Errors
    ///
    /// Returns an error if the session does not exist or Studio is not hosting the daemon in-process.
    pub fn attune_session(
        &self,
        session_id: SessionId,
    ) -> Result<broadcast::Receiver<SessionEvent>> {
        if let Some(runtime) = &self.in_process {
            return runtime.host().multiplexer().attune(session_id);
        }
        Err(eyre!(
            "session attune in Studio requires an in-process daemon; use `daemon attune` CLI for external daemons"
        ))
    }

    /// Shut down the in-process daemon or unregister Studio from an external daemon cleanly.
    pub fn shutdown(&mut self) {
        self.external_stop.store(true, Ordering::Release);
        if let Some(poller) = self.external_poller.take() {
            let _ = poller.join();
        }
        if let Some(app_home) = self.external_app_home.take() {
            let _ = DaemonClient::block_on(async move {
                if let Some(mut client) = DaemonClient::connect_if_running(&app_home).await? {
                    let _ = client.unregister_studio_window().await;
                }
                Ok(())
            });
        }
        if let Some(mut runtime) = self.in_process.take() {
            runtime.shutdown("Studio window exiting");
        }
    }
}

fn spawn_external_poller(
    app_home: AppHome,
    status: Arc<Mutex<DaemonStatusReport>>,
    backlog: Arc<Mutex<Vec<BacklogEntry>>>,
    stop: Arc<AtomicBool>,
    ctx: Context,
) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("studio-daemon-poller".to_owned())
        .spawn(move || {
            let _ = DaemonClient::block_on({
                let home = app_home.clone();
                async move {
                    if let Some(mut client) = DaemonClient::connect_if_running(&home).await? {
                        let _ = client.register_studio_window().await;
                    }
                    Ok(())
                }
            });
            while !stop.load(Ordering::Acquire) {
                match DaemonClient::poll_snapshot_blocking(&app_home) {
                    Ok(Some((next_status, next_backlog))) => {
                        if let Ok(mut guard) = status.lock() {
                            *guard = next_status;
                        }
                        if let Ok(mut guard) = backlog.lock() {
                            *guard = next_backlog;
                        }
                        ctx.request_repaint();
                    }
                    Ok(None) => {
                        if let Ok(mut guard) = status.lock() {
                            *guard = DaemonStatusReport::not_running(
                                DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES,
                            );
                        }
                        if let Ok(mut guard) = backlog.lock() {
                            guard.clear();
                        }
                    }
                    Err(error) => {
                        tracing::debug!(%error, "External daemon snapshot poll failed");
                    }
                }
                for _ in 0..5 {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        })
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_bridge_is_inert_while_windowed_bridge_hosts_daemon() -> Result<()> {
        let root = tempfile::tempdir()?;
        let app_home = AppHome(root.path().join("app"));
        let cache_home = CacheHome(root.path().join("cache"));
        let ctx = Context::default();

        // Headless virtual-viewport mode must stay inert and never bind a daemon lock.
        let headless_bridge =
            StudioDaemonBridge::start_or_attach(&app_home, &cache_home, 15, ctx.clone(), true);
        assert!(headless_bridge.in_process_host().is_none());
        assert!(!headless_bridge.status_snapshot().running);

        // Windowed mode (including `gui --no-capture`) hosts the resident daemon with studio_windows == 1.
        let mut windowed_bridge =
            StudioDaemonBridge::start_or_attach(&app_home, &cache_home, 15, ctx, false);
        assert!(windowed_bridge.in_process_host().is_some());
        let status = windowed_bridge.status_snapshot();
        assert!(status.running);
        assert_eq!(status.studio_windows, 1);

        // External CLI clients immediately discover the Studio-hosted daemon over local IPC.
        let discovered = DaemonClient::block_on({
            let home = app_home.clone();
            async move {
                let Some(mut client) = DaemonClient::connect_if_running(&home).await? else {
                    return Ok(None);
                };
                Ok(Some(client.status().await?))
            }
        })?
        .expect("CLI client should connect to Studio's in-process daemon");
        assert!(discovered.running);
        assert_eq!(discovered.studio_windows, 1);

        windowed_bridge.shutdown();
        Ok(())
    }
}
