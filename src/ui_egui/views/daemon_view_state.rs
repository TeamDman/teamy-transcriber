//! Persistent state for the top-level Daemon view, including off-thread telemetry probes.

use super::daemon_process_memory::DaemonProcessMemory;
use super::daemon_session_feed::DaemonSessionFeed;
use super::daemon_session_stream::DaemonSessionStream;
use crate::daemon::SessionId;
use crate::daemon::SessionInfo;
use eframe::egui::Context;
use std::collections::BTreeMap;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

/// Refresh interval for background OS RAM/VRAM telemetry while the Daemon page is visible.
const MEMORY_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Persistent UI state owned by the Daemon view across page switches.
pub struct DaemonViewState {
    pub memory: Option<DaemonProcessMemory>,
    memory_probe: Option<JoinHandle<DaemonProcessMemory>>,
    last_memory_probe_at: Option<Instant>,
    last_probed_pid: Option<u32>,
    pending_action: Option<JoinHandle<Result<String, String>>>,
    pub action_notice: Option<String>,
    pub action_error: Option<String>,
    pub auto_probe_memory: bool,
    copied_endpoint_at: Option<Instant>,
    pub observed_sessions: BTreeMap<SessionId, DaemonSessionFeed>,
}

impl Default for DaemonViewState {
    fn default() -> Self {
        Self {
            memory: None,
            memory_probe: None,
            last_memory_probe_at: None,
            last_probed_pid: None,
            pending_action: None,
            action_notice: None,
            action_error: None,
            auto_probe_memory: true,
            copied_endpoint_at: None,
            observed_sessions: BTreeMap::new(),
        }
    }
}

impl std::fmt::Debug for DaemonViewState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonViewState")
            .field("memory", &self.memory)
            .field("probing_memory", &self.memory_probe.is_some())
            .field("action_in_flight", &self.pending_action.is_some())
            .field("action_notice", &self.action_notice)
            .field("action_error", &self.action_error)
            .field("observed_sessions", &self.observed_sessions.len())
            .finish_non_exhaustive()
    }
}

impl DaemonViewState {
    /// Create a deterministic state for headless tests that never spawns OS telemetry threads.
    #[must_use]
    pub fn fixture(memory: Option<DaemonProcessMemory>) -> Self {
        Self {
            memory,
            auto_probe_memory: false,
            ..Self::default()
        }
    }

    /// Whether a background OS memory probe or lifecycle command is currently in flight.
    #[must_use]
    pub const fn is_busy(&self) -> bool {
        self.memory_probe.is_some() || self.pending_action.is_some()
    }

    /// Whether a background daemon action (such as unloading idle models) is currently running.
    #[must_use]
    pub const fn action_in_flight(&self) -> bool {
        self.pending_action.is_some()
    }

    /// Poll completed off-thread probes and actions without blocking the UI paint thread.
    pub fn poll_background(&mut self, ctx: &Context, active_pid: Option<u32>) {
        if let Some(handle) = &self.memory_probe
            && handle.is_finished()
            && let Some(finished) = self.memory_probe.take()
            && let Ok(sample) = finished.join()
        {
            if active_pid == Some(sample.pid) {
                self.memory = Some(sample);
            }
            self.last_memory_probe_at = Some(Instant::now());
        }
        if let Some(handle) = &self.pending_action
            && handle.is_finished()
            && let Some(finished) = self.pending_action.take()
        {
            match finished.join() {
                Ok(Ok(message)) => {
                    self.action_notice = Some(message);
                    self.action_error = None;
                    if let Some(pid) = active_pid {
                        self.trigger_memory_probe(ctx, pid);
                    }
                }
                Ok(Err(error)) => {
                    self.action_error = Some(error);
                    self.action_notice = None;
                }
                Err(_) => {
                    self.action_error = Some("Background daemon action thread stopped.".to_owned());
                    self.action_notice = None;
                }
            }
        }
        if active_pid.is_none() {
            self.memory = None;
            self.last_probed_pid = None;
        } else if let Some(pid) = active_pid
            && self.auto_probe_memory
        {
            let pid_changed = self.last_probed_pid != Some(pid);
            let stale = self
                .last_memory_probe_at
                .is_none_or(|at| at.elapsed() >= MEMORY_POLL_INTERVAL);
            if (pid_changed || stale) && self.memory_probe.is_none() {
                self.trigger_memory_probe(ctx, pid);
            }
        }
        if self.is_busy() {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }

    /// Spawn a background RAM/VRAM telemetry probe for `pid` without blocking painting.
    pub fn trigger_memory_probe(&mut self, ctx: &Context, pid: u32) {
        if self.memory_probe.is_some() {
            return;
        }
        self.last_probed_pid = Some(pid);
        let wake = ctx.clone();
        match std::thread::Builder::new()
            .name("studio-daemon-memory".to_owned())
            .spawn(move || {
                let sample = DaemonProcessMemory::sample_for_pid(pid);
                wake.request_repaint();
                sample
            }) {
            Ok(handle) => {
                self.memory_probe = Some(handle);
            }
            Err(error) => {
                tracing::debug!(%error, "Could not spawn daemon memory probe thread");
            }
        }
    }

    /// Attach a running background daemon lifecycle action handle.
    pub fn set_pending_action(&mut self, handle: JoinHandle<Result<String, String>>) {
        self.action_notice = None;
        self.action_error = None;
        self.pending_action = Some(handle);
    }

    /// Record that the named-pipe endpoint text was just copied to the clipboard.
    pub fn mark_endpoint_copied(&mut self) {
        self.copied_endpoint_at = Some(Instant::now());
    }

    /// Whether the temporary "Copied" feedback next to the endpoint should still be shown.
    #[must_use]
    pub fn endpoint_recently_copied(&self) -> bool {
        self.copied_endpoint_at
            .is_some_and(|at| at.elapsed() < Duration::from_millis(1_500))
    }

    /// Whether `session_id` currently has an attached read-only live monitor.
    #[must_use]
    pub fn is_observing(&self, session_id: SessionId) -> bool {
        self.observed_sessions.contains_key(&session_id)
    }

    /// Whether any live read-only session observer is currently active.
    #[must_use]
    pub fn has_active_observers(&self) -> bool {
        self.observed_sessions
            .values()
            .any(DaemonSessionFeed::is_live)
    }

    /// Attach a read-only live monitor stream for `session_id`.
    pub fn attach_observer(&mut self, session_id: SessionId, stream: DaemonSessionStream) {
        self.observed_sessions
            .insert(session_id, DaemonSessionFeed::new(session_id, stream));
    }

    /// Detach and tear down one live session observer without blocking.
    pub fn detach_observer(&mut self, session_id: SessionId) {
        self.observed_sessions.remove(&session_id);
    }

    /// Cleanly tear down all live session observers (called when leaving the Daemon page).
    pub fn detach_all_observers(&mut self) {
        self.observed_sessions.clear();
    }

    /// Poll all observed session streams non-blockingly and mark departed sessions ended.
    pub fn poll_observers(&mut self, ctx: &Context, active_sessions: &[SessionInfo]) {
        let now = Instant::now();
        let mut any_changed = false;
        let mut any_live = false;
        for (id, feed) in &mut self.observed_sessions {
            if feed.poll(now) {
                any_changed = true;
            }
            let id_str = id.to_string();
            let still_active = active_sessions.iter().any(|s| s.session_id == id_str);
            if !still_active && feed.is_live() {
                feed.mark_ended_if_live("session completed");
                any_changed = true;
            }
            if feed.is_live() {
                any_live = true;
            }
        }
        if any_changed {
            ctx.request_repaint();
        } else if any_live {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }
}
