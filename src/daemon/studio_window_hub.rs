use super::local_window_request::LocalWindowRequest;
use super::studio_window_command::StudioWindowCommand;
use super::studio_window_guard::StudioWindowGuard;
use super::studio_window_reply::StudioWindowReply;
use eyre::Result;
use eyre::eyre;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::sync::oneshot;

type WakeCallback = Arc<dyn Fn() + Send + Sync>;

enum WindowTarget {
    InProcess {
        sender: mpsc::UnboundedSender<LocalWindowRequest>,
        wake: WakeCallback,
    },
    External {
        sender: mpsc::UnboundedSender<(u64, StudioWindowCommand)>,
    },
}

struct WindowRegistration {
    id: u64,
    hwnd: Option<isize>,
    target: WindowTarget,
}

struct PendingExternalReply {
    registration_id: u64,
    reply: oneshot::Sender<StudioWindowReply>,
}

struct HubState {
    next_registration_id: u64,
    next_request_id: u64,
    registrations: Vec<WindowRegistration>,
    pending_external: HashMap<u64, PendingExternalReply>,
}

impl Default for HubState {
    fn default() -> Self {
        Self {
            next_registration_id: 1,
            next_request_id: 1,
            registrations: Vec::new(),
            pending_external: HashMap::new(),
        }
    }
}

/// Registry routing `window page` and `window capture` commands to an in-process or
/// externally attached Studio window without blocking the `egui` render thread.
pub struct StudioWindowHub {
    state: Mutex<HubState>,
}

impl Default for StudioWindowHub {
    fn default() -> Self {
        Self {
            state: Mutex::new(HubState::default()),
        }
    }
}

impl std::fmt::Debug for StudioWindowHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.state.lock().map_or(0, |s| s.registrations.len());
        f.debug_struct("StudioWindowHub")
            .field("registrations", &count)
            .finish_non_exhaustive()
    }
}

impl StudioWindowHub {
    /// Register an in-process Studio window whose UI thread drains the returned receiver.
    #[must_use]
    pub fn register_in_process(
        self: &Arc<Self>,
        hwnd: Option<isize>,
        wake: WakeCallback,
    ) -> (
        StudioWindowGuard,
        mpsc::UnboundedReceiver<LocalWindowRequest>,
    ) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let registration_id =
            self.push_registration(hwnd, WindowTarget::InProcess { sender, wake });
        (
            StudioWindowGuard::new(Arc::clone(self), registration_id),
            receiver,
        )
    }

    /// Register an externally connected Studio control stream.
    #[must_use]
    pub fn register_external(
        self: &Arc<Self>,
        hwnd: Option<isize>,
    ) -> (
        StudioWindowGuard,
        mpsc::UnboundedReceiver<(u64, StudioWindowCommand)>,
    ) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let registration_id = self.push_registration(hwnd, WindowTarget::External { sender });
        (
            StudioWindowGuard::new(Arc::clone(self), registration_id),
            receiver,
        )
    }

    /// Record the Win32 HWND for an existing registration.
    pub fn set_hwnd(&self, registration_id: u64, hwnd: isize) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(reg) = guard
                .registrations
                .iter_mut()
                .find(|item| item.id == registration_id)
        {
            reg.hwnd = Some(hwnd);
        }
    }

    /// Deliver a reply received from an externally attached Studio window.
    pub fn complete_external_reply(&self, request_id: u64, reply: StudioWindowReply) {
        let pending = self
            .state
            .lock()
            .ok()
            .and_then(|mut guard| guard.pending_external.remove(&request_id));
        if let Some(pending) = pending {
            let _ = pending.reply.send(reply);
        }
    }

    /// Remove a registration and fail any still-pending external requests targeting it.
    pub fn unregister(&self, registration_id: u64) {
        let dropped_replies: Vec<oneshot::Sender<StudioWindowReply>> =
            if let Ok(mut guard) = self.state.lock() {
                guard
                    .registrations
                    .retain(|item| item.id != registration_id);
                let keys: Vec<u64> = guard
                    .pending_external
                    .iter()
                    .filter_map(|(req_id, pending)| {
                        (pending.registration_id == registration_id).then_some(*req_id)
                    })
                    .collect();
                keys.into_iter()
                    .filter_map(|key| guard.pending_external.remove(&key).map(|p| p.reply))
                    .collect()
            } else {
                Vec::new()
            };
        for reply in dropped_replies {
            let _ = reply.send(StudioWindowReply::Error {
                message: "Studio window disconnected before replying".to_owned(),
            });
        }
    }

    /// Dispatch one control command to the matching Studio window (or the latest registered one).
    ///
    /// # Errors
    ///
    /// Returns an error if no matching window is registered, the window disconnects, or `timeout` elapses.
    pub async fn dispatch(
        &self,
        hwnd_filter: Option<isize>,
        command: StudioWindowCommand,
        timeout: Duration,
    ) -> Result<StudioWindowReply> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let (request_id_for_cleanup, wake_after_send) = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_poisoned| eyre!("Studio window hub lock poisoned"))?;
            let index =
                match hwnd_filter {
                    Some(hwnd) => guard
                        .registrations
                        .iter()
                        .rposition(|reg| reg.hwnd == Some(hwnd))
                        .ok_or_else(|| eyre!("no connected Studio window matches hwnd {hwnd}"))?,
                    None => guard.registrations.len().checked_sub(1).ok_or_else(|| {
                        eyre!("no Studio window is attached to the resident daemon")
                    })?,
                };
            match &guard.registrations[index].target {
                WindowTarget::InProcess { sender, wake } => {
                    let wake = Arc::clone(wake);
                    sender
                        .send(LocalWindowRequest {
                            command,
                            reply: reply_tx,
                        })
                        .map_err(|_closed| eyre!("Studio window channel closed"))?;
                    (None, Some(wake))
                }
                WindowTarget::External { sender } => {
                    let registration_id = guard.registrations[index].id;
                    let sender = sender.clone();
                    let request_id = guard.next_request_id;
                    guard.next_request_id = guard.next_request_id.saturating_add(1);
                    sender
                        .send((request_id, command))
                        .map_err(|_closed| eyre!("Studio window control stream closed"))?;
                    guard.pending_external.insert(
                        request_id,
                        PendingExternalReply {
                            registration_id,
                            reply: reply_tx,
                        },
                    );
                    (Some(request_id), None)
                }
            }
        };
        if let Some(wake) = wake_after_send {
            wake();
        }
        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_closed)) => {
                if let Some(req_id) = request_id_for_cleanup
                    && let Ok(mut guard) = self.state.lock()
                {
                    guard.pending_external.remove(&req_id);
                }
                Err(eyre!("Studio window closed before completing command"))
            }
            Err(_elapsed) => {
                if let Some(req_id) = request_id_for_cleanup
                    && let Ok(mut guard) = self.state.lock()
                {
                    guard.pending_external.remove(&req_id);
                }
                Err(eyre!(
                    "timed out after {}s waiting for Studio window response",
                    timeout.as_secs()
                ))
            }
        }
    }

    fn push_registration(&self, hwnd: Option<isize>, target: WindowTarget) -> u64 {
        let Ok(mut guard) = self.state.lock() else {
            return 0;
        };
        let id = guard.next_registration_id;
        guard.next_registration_id = guard.next_registration_id.saturating_add(1);
        guard
            .registrations
            .push(WindowRegistration { id, hwnd, target });
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_egui::nav::PageKind;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;

    #[tokio::test]
    async fn routes_in_process_and_external_window_commands_and_cleans_up_on_drop() -> Result<()> {
        let hub = Arc::new(StudioWindowHub::default());
        let woke = Arc::new(AtomicBool::new(false));
        let woke_flag = Arc::clone(&woke);
        let (in_proc_guard, mut in_proc_rx) = hub.register_in_process(
            Some(101),
            Arc::new(move || {
                woke_flag.store(true, Ordering::Release);
            }),
        );

        let hub_task = Arc::clone(&hub);
        let dispatch_in_proc = tokio::spawn(async move {
            hub_task
                .dispatch(
                    Some(101),
                    StudioWindowCommand::SelectPage {
                        page: PageKind::Backlog,
                    },
                    Duration::from_secs(2),
                )
                .await
        });
        let req = in_proc_rx.recv().await.expect("in-process request");
        assert!(woke.load(Ordering::Acquire));
        assert_eq!(
            req.command,
            StudioWindowCommand::SelectPage {
                page: PageKind::Backlog
            }
        );
        let _ = req.reply.send(StudioWindowReply::PageSelected {
            page: PageKind::Backlog,
            hwnd: Some(101),
        });
        assert_eq!(
            dispatch_in_proc.await??,
            StudioWindowReply::PageSelected {
                page: PageKind::Backlog,
                hwnd: Some(101),
            }
        );

        // External registration with HWND filter mismatch fails cleanly.
        let (ext_guard, mut ext_rx) = hub.register_external(Some(202));
        let _ = hub
            .dispatch(
                Some(999),
                StudioWindowCommand::SelectPage {
                    page: PageKind::Live,
                },
                Duration::from_secs(1),
            )
            .await
            .unwrap_err();

        // Dropping the external guard fails any pending reply cleanly.
        let hub_ext = Arc::clone(&hub);
        let pending = tokio::spawn(async move {
            hub_ext
                .dispatch(
                    Some(202),
                    StudioWindowCommand::SelectPage {
                        page: PageKind::Diagnostics,
                    },
                    Duration::from_secs(2),
                )
                .await
        });
        let (_req_id, _cmd) = ext_rx.recv().await.expect("external request");
        drop(ext_guard);
        assert!(matches!(pending.await??, StudioWindowReply::Error { .. }));

        drop(in_proc_guard);
        let _ = hub
            .dispatch(
                None,
                StudioWindowCommand::SelectPage {
                    page: PageKind::Live,
                },
                Duration::from_secs(1),
            )
            .await
            .unwrap_err();
        Ok(())
    }
}
