//! Persistent view state for the Studio Backlog & Daemon Sessions page.

use super::backlog_sort_column::BacklogSortColumn;
use crate::daemon::BacklogEntry;
use crate::daemon::BacklogJobKind;
use crate::daemon::BacklogJobState;
use crate::daemon::SessionEvent;
use crate::daemon::SessionId;
use std::cmp::Ordering;
use std::collections::VecDeque;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::TryRecvError;

/// Maximum attuned live session events kept in the Studio preview buffer.
const MAX_ATTUNED_EVENTS: usize = 200;

/// Persistent state for sorting the backlog table and attuning to an active session.
pub struct BacklogViewState {
    pub sort_column: BacklogSortColumn,
    /// Defaults to `true` so higher priority (`Live` > `Batch`) sorts first.
    pub sort_descending: bool,
    pub attuned_session_id: Option<SessionId>,
    pub attuned_rx: Option<broadcast::Receiver<SessionEvent>>,
    pub attuned_events: VecDeque<String>,
    pub attune_error: Option<String>,
}

impl std::fmt::Debug for BacklogViewState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BacklogViewState")
            .field("sort_column", &self.sort_column)
            .field("sort_descending", &self.sort_descending)
            .field("attuned_session_id", &self.attuned_session_id)
            .field("attuned_events", &self.attuned_events.len())
            .finish_non_exhaustive()
    }
}

impl Default for BacklogViewState {
    fn default() -> Self {
        Self {
            sort_column: BacklogSortColumn::Priority,
            sort_descending: true,
            attuned_session_id: None,
            attuned_rx: None,
            attuned_events: VecDeque::new(),
            attune_error: None,
        }
    }
}

impl BacklogViewState {
    /// Toggle sort direction when clicking the active column, or select a new column.
    pub fn toggle_sort(&mut self, column: BacklogSortColumn) {
        if self.sort_column == column {
            self.sort_descending = !self.sort_descending;
        } else {
            self.sort_column = column;
            self.sort_descending = matches!(
                column,
                BacklogSortColumn::Priority | BacklogSortColumn::Submitted
            );
        }
    }

    /// Sort backlog entries in-place according to the active column and direction.
    pub fn sort_entries(&self, entries: &mut [BacklogEntry]) {
        entries.sort_by(|left, right| {
            let primary = compare_by_column(left, right, self.sort_column);
            let directed = if self.sort_descending {
                primary.reverse()
            } else {
                primary
            };
            directed
                .then_with(|| right.priority.cmp(&left.priority))
                .then_with(|| state_rank(left.state).cmp(&state_rank(right.state)))
                .then_with(|| left.id.cmp(&right.id))
        });
    }

    /// Start attuning to a session using its live broadcast receiver.
    pub fn attach_attune(&mut self, session_id: SessionId, rx: broadcast::Receiver<SessionEvent>) {
        self.attuned_session_id = Some(session_id);
        self.attuned_rx = Some(rx);
        self.attuned_events.clear();
        self.attune_error = None;
    }

    /// Detach any active session attune stream.
    pub fn detach_attune(&mut self) {
        self.attuned_session_id = None;
        self.attuned_rx = None;
        self.attune_error = None;
    }

    fn push_attuned_line(&mut self, line: String) {
        if self.attuned_events.len() >= MAX_ATTUNED_EVENTS {
            self.attuned_events.pop_front();
        }
        self.attuned_events.push_back(line);
    }

    /// Drain any ready attuned [`SessionEvent`]s without blocking the render thread.
    pub fn poll_attuned(&mut self) {
        let mut disconnect = false;
        let mut pending_lines = Vec::new();
        if let Some(rx) = self.attuned_rx.as_mut() {
            loop {
                match rx.try_recv() {
                    Ok(SessionEvent::AudioLevel { .. }) => {}
                    Ok(event) => {
                        let ended = matches!(event, SessionEvent::Ended { .. });
                        pending_lines.push(format_session_event(&event));
                        if ended {
                            disconnect = true;
                            break;
                        }
                    }
                    Err(TryRecvError::Lagged(skipped)) => {
                        pending_lines.push(format!("[lagged] skipped {skipped} events"));
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Closed) => {
                        disconnect = true;
                        break;
                    }
                }
            }
        }
        for line in pending_lines {
            self.push_attuned_line(line);
        }
        if disconnect {
            self.attuned_rx = None;
        }
    }
}

fn compare_by_column(
    left: &BacklogEntry,
    right: &BacklogEntry,
    column: BacklogSortColumn,
) -> Ordering {
    match column {
        BacklogSortColumn::Priority => left.priority.cmp(&right.priority),
        BacklogSortColumn::State => state_rank(left.state).cmp(&state_rank(right.state)),
        BacklogSortColumn::Kind => kind_rank(left.kind).cmp(&kind_rank(right.kind)),
        BacklogSortColumn::Source => left.source_label.cmp(&right.source_label),
        BacklogSortColumn::Submitted => left.submitted_at.cmp(&right.submitted_at),
    }
}

const fn state_rank(state: BacklogJobState) -> u8 {
    match state {
        BacklogJobState::Running => 0,
        BacklogJobState::Queued => 1,
        BacklogJobState::Failed => 2,
        BacklogJobState::Cancelled => 3,
        BacklogJobState::Completed => 4,
    }
}

const fn kind_rank(kind: BacklogJobKind) -> u8 {
    match kind {
        BacklogJobKind::LiveUtterance => 0,
        BacklogJobKind::FileTranscription => 1,
    }
}

fn format_session_event(event: &SessionEvent) -> String {
    match event {
        SessionEvent::Utterance {
            timestamp,
            text,
            phonemes,
            ..
        } => match (text.is_empty(), phonemes.as_deref()) {
            (false, Some(ipa)) => format!("[{timestamp}] {text}  /{ipa}/"),
            (false, None) => format!("[{timestamp}] {text}"),
            (true, Some(ipa)) => format!("[{timestamp}] /{ipa}/"),
            (true, None) => format!("[{timestamp}] (empty)"),
        },
        SessionEvent::AudioLevel { .. } => String::new(),
        SessionEvent::Status { message, .. } => format!("[status] {message}"),
        SessionEvent::Ended { reason, .. } => format!("[ended] {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::InferencePriority;

    fn entry(id: u64, priority: InferencePriority, source: &str) -> BacklogEntry {
        BacklogEntry {
            id,
            priority,
            kind: if priority == InferencePriority::Live {
                BacklogJobKind::LiveUtterance
            } else {
                BacklogJobKind::FileTranscription
            },
            source_label: source.to_owned(),
            state: BacklogJobState::Queued,
            submitted_at: format!("2026-12-24T00:00:0{id}Z"),
            started_at: None,
            completed_at: None,
            error: None,
        }
    }

    #[test]
    fn priority_sort_puts_live_before_batch_descending_and_reverses_ascending() {
        let mut state = BacklogViewState::default();
        assert_eq!(state.sort_column, BacklogSortColumn::Priority);
        assert!(state.sort_descending);

        let mut rows = vec![
            entry(1, InferencePriority::Batch, "a.wav"),
            entry(2, InferencePriority::Live, "mic-1"),
            entry(3, InferencePriority::Batch, "b.wav"),
            entry(4, InferencePriority::Live, "mic-2"),
        ];
        state.sort_entries(&mut rows);
        let ids_desc: Vec<u64> = rows.iter().map(|row| row.id).collect();
        assert_eq!(ids_desc, vec![2, 4, 1, 3]);

        state.toggle_sort(BacklogSortColumn::Priority);
        assert!(!state.sort_descending);
        state.sort_entries(&mut rows);
        let ids_asc: Vec<u64> = rows.iter().map(|row| row.id).collect();
        assert_eq!(ids_asc, vec![1, 3, 2, 4]);
    }

    #[test]
    fn priority_sort_surfaces_running_and_queued_above_completed_history() {
        let state = BacklogViewState::default();
        let mut completed = entry(1, InferencePriority::Batch, "old-done.wav");
        completed.state = BacklogJobState::Completed;
        let mut cancelled = entry(2, InferencePriority::Batch, "cancelled.wav");
        cancelled.state = BacklogJobState::Cancelled;
        let mut failed = entry(3, InferencePriority::Batch, "failed.wav");
        failed.state = BacklogJobState::Failed;
        let queued = entry(4, InferencePriority::Batch, "queued.wav");
        let mut running = entry(5, InferencePriority::Batch, "running.wav");
        running.state = BacklogJobState::Running;
        let mut live_queued = entry(6, InferencePriority::Live, "mic-live");
        live_queued.state = BacklogJobState::Queued;

        let mut rows = vec![completed, cancelled, failed, queued, running, live_queued];
        state.sort_entries(&mut rows);
        let order: Vec<u64> = rows.iter().map(|row| row.id).collect();
        assert_eq!(order, vec![6, 5, 4, 3, 2, 1]);
    }

    #[test]
    fn poll_attuned_bounds_event_history_including_lag_notices() {
        let mut state = BacklogViewState::default();
        let (tx, rx) = broadcast::channel(2);
        let session_id = SessionId::new();
        state.attach_attune(session_id, rx);

        for round in 0..(MAX_ATTUNED_EVENTS + 40) {
            for seq in 0..5 {
                let _ = tx.send(SessionEvent::Status {
                    session_id: session_id.to_string(),
                    message: format!("round {round} event {seq}"),
                });
            }
            state.poll_attuned();
        }

        assert_eq!(state.attuned_events.len(), MAX_ATTUNED_EVENTS);
        assert!(
            state
                .attuned_events
                .iter()
                .any(|line| line.starts_with("[lagged]")),
            "lagged notices should still be recorded while respecting the capacity cap"
        );
    }
}
