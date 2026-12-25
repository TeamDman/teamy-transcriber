use super::backlog_job_kind::BacklogJobKind;
use super::backlog_job_state::BacklogJobState;
use super::inference_priority::InferencePriority;
use facet::Facet;

/// Inspectable record of one transcription job in the daemon priority queue.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct BacklogEntry {
    pub id: u64,
    pub priority: InferencePriority,
    pub kind: BacklogJobKind,
    pub source_label: String,
    pub state: BacklogJobState,
    pub submitted_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub error: Option<String>,
}
