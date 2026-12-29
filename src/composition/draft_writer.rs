use super::SavedMessage;
use crate::history::TranscriptFolder;
use crate::ui_egui::session::TranscriptDocument;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc;
use std::thread;
use uuid::Uuid;

type Pending = HashMap<Uuid, (TranscriptFolder, SavedMessage)>;

/// Coalesce quick edits per document. File I/O never holds the Studio or queue
/// lock. Normal shutdown drains the last edits. A crash leaves the last atomic file.
#[derive(Default)]
pub(crate) struct DraftWriter {
    pending: Arc<Mutex<Pending>>,
    progress: Arc<Mutex<HashMap<Uuid, &'static str>>>,
    signal: Option<mpsc::SyncSender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl std::fmt::Debug for DraftWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DraftWriter").finish_non_exhaustive()
    }
}

impl DraftWriter {
    pub fn status(&self, id: Uuid) -> &'static str {
        self.progress
            .lock()
            .ok()
            .and_then(|map| map.get(&id).copied())
            .unwrap_or("empty")
    }

    pub fn submit(&mut self, doc: &TranscriptDocument) {
        let Some(root) = &doc.appendix.folder else {
            return;
        };
        let id = doc.appendix.id;
        let copy = SavedMessage::snapshot(doc, &root.path);
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(id, (root.clone(), copy));
            if let Ok(mut progress) = self.progress.lock() {
                progress.insert(id, "saving");
            }
        }
        if self.signal.is_none() {
            let (tx, rx) = mpsc::sync_channel(1);
            let pending = Arc::clone(&self.pending);
            let progress = Arc::clone(&self.progress);
            let worker = thread::Builder::new()
                .name("studio-appendix".into())
                .spawn(move || {
                    while rx.recv().is_ok() {
                        let Ok(mut queue) = pending.lock() else {
                            return;
                        };
                        let work = std::mem::take(&mut *queue);
                        drop(queue);
                        for (id, (root, message)) in work {
                            let state =
                                match root.validate(true).and_then(|()| message.save(&root.path)) {
                                    Err(_) => "failed",
                                    Ok(()) if message.typed.is_empty() => "empty",
                                    Ok(()) if message.unavailable > 0 => "partial",
                                    Ok(()) => "saved",
                                };
                            if let Ok(queue) = pending.lock()
                                && !queue.contains_key(&id)
                                && let Ok(mut map) = progress.lock()
                            {
                                map.insert(id, state);
                            }
                        }
                    }
                });
            if let Ok(worker) = worker {
                self.worker = Some(worker);
                self.signal = Some(tx);
            }
        }
        if self
            .signal
            .as_ref()
            .is_none_or(|tx| matches!(tx.try_send(()), Err(mpsc::TrySendError::Disconnected(()))))
            && let Ok(mut progress) = self.progress.lock()
        {
            progress.insert(id, "failed");
        }
    }
}

impl Drop for DraftWriter {
    fn drop(&mut self) {
        drop(self.signal.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
