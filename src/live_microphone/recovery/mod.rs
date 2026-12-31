//! Live ownership. A capture has an identity and a bounded PCM allocation
//! before any file is opened. Only the owning process can flush the in-memory
//! queue. A saved source can separately be recognized after a restart.
mod capture_plan;
mod capture_receipt;
pub(super) mod disk;
mod fault;
mod journal;
mod journal_row;
mod journal_target;
mod pending_capture;
mod recovery_action;
mod recovery_artifact;
mod recovery_item;
mod recovery_job;
mod recovery_outcome;
mod recovery_queue;
mod recovery_report;
mod release;
mod results;
mod retained;
mod save_phase;
mod stream_state;
#[cfg(test)]
mod tests;

pub(crate) use capture_plan::CapturePlan;
use capture_receipt::CaptureReceipt;
pub(crate) use fault::Fault;
pub(crate) use journal::Journal;
use journal_row::JournalRow;
use journal_target::JournalTarget;
pub(crate) use pending_capture::PendingCapture;
pub use recovery_action::RecoveryAction;
pub use recovery_item::RecoveryItem;
pub(crate) use recovery_job::RecoveryJob;
pub(crate) use recovery_outcome::RecoveryOutcome;
pub(crate) use recovery_queue::RecoveryQueue;
pub use recovery_report::RecoveryReport;
pub(crate) use results::Results;
use save_phase::SavePhase;
pub use stream_state::StreamState;

/// At most two 30-second tails at 192 kHz after a stop request, plus
/// ordinary callback packets. The hard bound always wins over late input.
pub(crate) const HIGH_PCM: usize = 64 * 1024 * 1024;
pub(crate) const MAX_PCM: usize = 128 * 1024 * 1024;
pub(crate) const HIGH_WINDOWS: usize = 96;
pub(crate) const MAX_WINDOWS: usize = 128;
pub(crate) const MAX_RATE: u32 = 192_000;
pub(crate) const MAX_JOURNALS: usize = 40;

fn lock<T>(value: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
