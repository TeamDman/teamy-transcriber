//! Non-blocking background writer for durable `DotDelivery` cursor events in `.detailed.ndjson`.

use crate::live_microphone::StudioTranscriptEvent;
use crate::live_microphone::append_studio_transcript_event;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::sync::mpsc::channel;
use std::thread;
use std::thread::JoinHandle;
use tracing::warn;

/// Off-thread writer that appends `StudioTranscriptEvent::DotDelivery` lines to
/// `.detailed.ndjson` files without blocking the `egui` render loop.
pub(super) struct DotCursorWriter {
    tx: Option<Sender<(PathBuf, StudioTranscriptEvent)>>,
    error_tx: Sender<String>,
    error_rx: Receiver<String>,
    thread: Option<JoinHandle<()>>,
    last_error: Option<String>,
}

impl Default for DotCursorWriter {
    fn default() -> Self {
        let (error_tx, error_rx) = channel();
        Self {
            tx: None,
            error_tx,
            error_rx,
            thread: None,
            last_error: None,
        }
    }
}

impl DotCursorWriter {
    /// Queue a durable cursor event to be appended off the render thread.
    pub(super) fn enqueue(&mut self, detailed_path: PathBuf, event: StudioTranscriptEvent) {
        if self.tx.is_none() && !self.start_worker() {
            return;
        }
        if let Some(tx) = &self.tx
            && let Err(error) = tx.send((detailed_path, event))
        {
            let message = format!("Could not queue Dot delivery cursor write: {error}");
            warn!("{message}");
            self.last_error = Some(message);
            self.tx = None;
        }
    }

    /// Poll any background write error without blocking.
    pub(super) fn poll(&mut self) {
        while let Ok(error) = self.error_rx.try_recv() {
            self.last_error = Some(error);
        }
    }

    /// Most recent cursor persistence error, if any.
    #[must_use]
    pub(super) fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Flush all queued cursor events synchronously (primarily for shutdown and tests).
    pub(super) fn flush_and_stop(&mut self) {
        self.tx = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.poll();
    }

    fn start_worker(&mut self) -> bool {
        let (tx, rx) = channel::<(PathBuf, StudioTranscriptEvent)>();
        let error_tx = self.error_tx.clone();
        match thread::Builder::new()
            .name("studio-dot-cursor-writer".to_owned())
            .spawn(move || {
                while let Ok((path, event)) = rx.recv() {
                    if let Err(error) = append_studio_transcript_event(&path, &event) {
                        let message = format!(
                            "Could not persist Dot delivery cursor to {}: {error:#}",
                            path.display()
                        );
                        warn!("{message}");
                        let _ = error_tx.send(message);
                    }
                }
            }) {
            Ok(handle) => {
                self.tx = Some(tx);
                self.thread = Some(handle);
                true
            }
            Err(error) => {
                let message = format!("Could not spawn Dot cursor writer thread: {error}");
                warn!("{message}");
                self.last_error = Some(message);
                false
            }
        }
    }
}

impl Drop for DotCursorWriter {
    fn drop(&mut self) {
        self.flush_and_stop();
    }
}
