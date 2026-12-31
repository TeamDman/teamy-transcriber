use super::RecoveryReport;
use super::Results;

// Deliberately neither Debug nor Facet. Only report can cross the IPC
// boundary. A GUI can display the last local result, never enqueue it.
pub(crate) struct RecoveryOutcome {
    pub(crate) report: RecoveryReport,
    pub(crate) local_result: Option<Results>,
    pub(crate) diagnostic: Option<String>,
}
