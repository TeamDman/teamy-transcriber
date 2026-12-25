use super::backlog_entry::BacklogEntry;
use super::daemon_status_report::DaemonStatusReport;
use super::session_event::SessionEvent;
use super::studio_window_command::StudioWindowCommand;
use super::studio_window_reply::StudioWindowReply;
use super::window_close_decision::WindowCloseDecision;
use crate::cli::transcribe::TranscribeOutput;
use facet::Facet;

/// Local IPC response frame emitted by [`super::DaemonHost`].
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
#[facet(tag = "kind", rename_all = "snake_case")]
#[repr(u8)]
pub enum DaemonResponse {
    Status {
        report: DaemonStatusReport,
    },
    Backlog {
        entries: Vec<BacklogEntry>,
    },
    Ack {
        message: String,
    },
    StudioWindowAction {
        opened_or_focused: bool,
        message: String,
    },
    StudioWindowControl {
        reply: StudioWindowReply,
    },
    StudioControlAttached {
        registration_id: u64,
    },
    StudioControlRequest {
        request_id: u64,
        command: StudioWindowCommand,
    },
    WindowClosePolicy {
        decision: WindowCloseDecision,
    },
    TranscribeResult {
        output: TranscribeOutput,
    },
    SessionStarted {
        session_id: String,
    },
    SessionEvent {
        event: SessionEvent,
    },
    StreamCompleted,
    Error {
        message: String,
    },
}
