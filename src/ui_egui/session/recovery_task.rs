//! Recovery runs independently of live worker cancellation. Only the
//! originating Studio can display the local result. IPC replies are metadata.
use super::SessionController;
use crate::daemon::StudioWindowReply;
use crate::live_microphone::recovery::RecoveryAction;
use crate::live_microphone::recovery::RecoveryJob;
use crate::live_microphone::recovery::RecoveryOutcome;
use eframe::egui::Context;
use std::sync::Arc;
use std::thread::JoinHandle;
use tokio::sync::oneshot;

type Outcome = Result<RecoveryOutcome, String>;
type Reply = oneshot::Sender<StudioWindowReply>;

#[derive(Default)]
pub(super) struct RecoveryTask {
    worker: Option<(bool, JoinHandle<Option<Outcome>>)>,
    last: [Option<Outcome>; 2],
}

impl std::fmt::Debug for RecoveryTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryTask")
            .field("running", &self.worker.is_some())
            .finish_non_exhaustive()
    }
}

impl RecoveryTask {
    pub(super) fn poll(&mut self) {
        if self
            .worker
            .as_ref()
            .is_some_and(|(_, job)| job.is_finished())
            && let Some((private, worker)) = self.worker.take()
            && let Some(result) = worker.join().unwrap_or_else(|_| {
                Some(Err(
                    "Recovery worker stopped unexpectedly. Check pending files.".into(),
                ))
            })
        {
            self.last[usize::from(private)] = Some(result);
        }
    }
}

impl SessionController {
    pub(crate) fn recovery_busy(&self) -> bool {
        self.recovery_task.worker.is_some() || self.recovery.iter().any(|q| q.busy())
    }

    pub(crate) fn last_recovery(&self, private: bool) -> Option<&Outcome> {
        self.recovery_task.last[usize::from(private)].as_ref()
    }

    pub(crate) fn clear_recovery_result(&mut self, private: bool) {
        self.recovery_task.last[usize::from(private)] = None;
    }

    pub(crate) fn request_recovery(
        &mut self,
        ctx: &Context,
        private: bool,
        action: RecoveryAction,
        reply: Option<Reply>,
    ) {
        let queue = self.recovery(private);
        if action == RecoveryAction::Status {
            if let Some(reply) = reply {
                let _ = reply.send(StudioWindowReply::Recovery {
                    report: queue.snapshot(),
                });
            }
            return;
        }
        // Serialize with the hotkey before checking for a live session.
        self.revoke_overlay();
        let denied = if self.recovery_busy() {
            Some("A recovery operation is already running. Check status before retrying.")
        } else if action.inference() && self.is_running() {
            Some(
                "Stop and drain this capture before retrying recognition. Flush can run during capture.",
            )
        } else {
            None
        };
        if let Some(message) = denied {
            if let Some(reply) = reply {
                let _ = reply.send(StudioWindowReply::Error {
                    message: message.into(),
                });
            } else {
                self.recovery_task.last[usize::from(private)] = Some(Err(message.into()));
            }
            return;
        }
        let job = RecoveryJob {
            queue,
            home: self.app_home.clone(),
            cache: self.cache_home.clone(),
            private,
            scheduler: self
                .daemon
                .as_ref()
                .map(|host| Arc::clone(host.scheduler())),
            local_cache: Some(Arc::clone(&self.model_cache)),
        };
        let repaint = ctx.clone();
        let worker = std::thread::Builder::new()
            .name("transcriber-recovery".into())
            .spawn(move || {
                let outcome = job.run(action).map_err(|e| format!("{e:#}"));
                repaint.request_repaint();
                if let Some(reply) = reply {
                    let response = match outcome {
                        Ok(done) => StudioWindowReply::Recovery {
                            report: done.report,
                        },
                        Err(message) => StudioWindowReply::Error { message },
                    };
                    let _ = reply.send(response);
                    None
                } else {
                    Some(outcome)
                }
            });
        match worker {
            Ok(handle) => self.recovery_task.worker = Some((private, handle)),
            Err(error) => {
                self.recovery_task.last[usize::from(private)] =
                    Some(Err(format!("Cannot start recovery worker: {error}")));
            }
        }
        ctx.request_repaint();
    }
}
