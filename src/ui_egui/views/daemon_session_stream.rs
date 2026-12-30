//! Non-blocking event stream handle for observing one active daemon session.

use super::session_stream_drain::SessionStreamDrain;
use crate::daemon::SessionEvent;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::TryRecvError as MpscTryRecvError;
use teamy_cancellation::CancellationToken;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::TryRecvError as BroadcastTryRecvError;

/// Non-blocking receiver feeding a read-only live session monitor in Studio's Daemon view.
///
/// Works identically for in-process embedded daemons (broadcast receiver) and external
/// resident daemons (background attune thread pushing into a bounded synchronous channel).
/// Dropping this handle cancels any external attune worker without blocking the UI paint thread.
pub enum DaemonSessionStream {
    /// Direct non-blocking broadcast receiver from an in-process embedded daemon.
    InProcess(broadcast::Receiver<SessionEvent>),
    /// Bounded synchronous receiver fed by an off-UI-thread IPC attune worker.
    External {
        rx: Receiver<SessionEvent>,
        cancel: CancellationToken,
    },
}

impl std::fmt::Debug for DaemonSessionStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InProcess(_) => f.write_str("DaemonSessionStream::InProcess"),
            Self::External { .. } => f.write_str("DaemonSessionStream::External"),
        }
    }
}

impl DaemonSessionStream {
    /// Drain all currently queued events without blocking the render thread.
    pub fn try_drain(&mut self) -> SessionStreamDrain {
        let mut drained = SessionStreamDrain::default();
        match self {
            Self::InProcess(rx) => loop {
                match rx.try_recv() {
                    Ok(event) => drained.events.push(event),
                    Err(BroadcastTryRecvError::Lagged(skipped)) => {
                        drained.lagged = drained.lagged.saturating_add(skipped);
                    }
                    Err(BroadcastTryRecvError::Empty) => break,
                    Err(BroadcastTryRecvError::Closed) => {
                        drained.closed = true;
                        break;
                    }
                }
            },
            Self::External { rx, .. } => loop {
                match rx.try_recv() {
                    Ok(event) => drained.events.push(event),
                    Err(MpscTryRecvError::Empty) => break,
                    Err(MpscTryRecvError::Disconnected) => {
                        drained.closed = true;
                        break;
                    }
                }
            },
        }
        drained
    }
}

impl Drop for DaemonSessionStream {
    fn drop(&mut self) {
        if let Self::External { cancel, .. } = self {
            cancel.request_cancel("Studio Daemon session observer closed");
        }
    }
}
