use super::Fault;
use super::HIGH_PCM;
use super::HIGH_WINDOWS;
use super::Journal;
use super::JournalTarget;
use super::MAX_JOURNALS;
use super::MAX_PCM;
use super::MAX_WINDOWS;
use super::PendingCapture;
use super::RecoveryReport;
use super::Results;
use super::lock;
use crate::domain::RecordingId;
use chrono::DateTime;
use chrono::Utc;
use eyre::Result;
use eyre::ensure;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::TryLockError;
use std::sync::atomic::Ordering;

const INTERRUPTED_WRITER: &str = "Transcript writer panicked. Finish capture and flush pending transcripts before opening another file.";

#[derive(Default)]
pub(crate) struct RecoveryQueue {
    rows: Mutex<Vec<Arc<PendingCapture>>>,
    journals: Mutex<Vec<Arc<Mutex<Journal>>>>,
    pub(crate) fault: Fault,
    pub(super) operation: Mutex<()>,
}

impl std::fmt::Debug for RecoveryQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryQueue")
            .field("captures", &lock(&self.rows).len())
            .finish_non_exhaustive()
    }
}

fn same_path(left: &std::path::Path, right: &std::path::Path) -> bool {
    left == right || (cfg!(windows) && left.as_os_str().eq_ignore_ascii_case(right.as_os_str()))
}

fn bytes(rows: &[Arc<PendingCapture>]) -> usize {
    rows.iter()
        .map(|row| std::mem::size_of_val(&*row.samples))
        .sum()
}

impl RecoveryQueue {
    pub(super) fn admit(&self, row: Arc<PendingCapture>) -> Result<()> {
        let mut rows = lock(&self.rows);
        rows.retain(|item| !item.saved());
        ensure!(
            rows.iter().all(|r| r.id != row.id),
            "capture already pending"
        );
        ensure!(
            rows.len() < MAX_WINDOWS
                && bytes(&rows) + std::mem::size_of_val(&*row.samples) <= MAX_PCM,
            "capture stopped at the recovery hard limit. One additional window could not be admitted. Flush saved work before restarting"
        );
        rows.push(row);
        Ok(())
    }

    pub(crate) fn high(&self) -> bool {
        let rows = lock(&self.rows);
        rows.len() >= HIGH_WINDOWS
            || bytes(&rows) >= HIGH_PCM
            || lock(&self.journals).len() >= MAX_JOURNALS - 8
    }

    pub(crate) fn sweep(&self) {
        lock(&self.rows).retain(|item| !item.saved());
        lock(&self.journals).retain(|j| !j.try_lock().is_ok_and(|writer| writer.finished()));
    }

    pub(super) fn open(
        &self,
        pair: Option<JournalTarget>,
        explicit: Option<PathBuf>,
        at: DateTime<Utc>,
        owner: uuid::Uuid,
    ) -> Result<Option<Arc<Mutex<Journal>>>> {
        if pair.is_none() && explicit.is_none() {
            return Ok(None);
        }
        ensure!(
            pair.is_none() || explicit.is_none(),
            "choose one transcript destination"
        );
        self.sweep();
        if let Some(path) = &explicit {
            ensure!(
                !path.try_exists()?,
                "the explicit transcript file already exists. Choose a new path"
            );
        }
        let mut journals = lock(&self.journals);
        if let Some(path) = &explicit {
            let requested = std::path::absolute(path)?;
            for active in &*journals {
                let active = active.try_lock().map_err(|error| match error {
                    TryLockError::WouldBlock => {
                        eyre::eyre!("a transcript is busy. Retry opening the file")
                    }
                    TryLockError::Poisoned(_) => eyre::eyre!(INTERRUPTED_WRITER),
                })?;
                if let Some(existing) = &active.explicit {
                    let existing = std::path::absolute(existing)?;
                    eyre::ensure!(
                        !same_path(&existing, &requested),
                        "a pending transcript owns this path. Flush it or choose a new path"
                    );
                }
            }
        }
        let writer = Arc::new(Mutex::new(Journal::new(
            pair,
            explicit,
            at,
            self.fault.clone(),
            owner,
        )));
        ensure!(
            journals.len() < MAX_JOURNALS,
            "too many pending transcripts. Flush before rotating again"
        );
        journals.push(Arc::clone(&writer));

        Ok(Some(writer))
    }

    /// Cheap conservative check for close and idle paths. Don't mistake a
    /// writer holding the final journal lock for an empty queue.
    pub(crate) fn unsaved(&self) -> bool {
        lock(&self.rows).iter().any(|row| !row.saved())
            || lock(&self.journals)
                .iter()
                .any(|file| !file.try_lock().is_ok_and(|journal| !journal.pending()))
    }

    pub(crate) fn snapshot(&self) -> RecoveryReport {
        let rows = lock(&self.rows).clone();
        let journals = lock(&self.journals).clone();
        // Don't block a render frame on disk I/O or claim that a final
        // journal is saved while its owner still holds the write lock.
        let mut pending_journals = 0;
        let mut needs_flush = false;
        let mut interrupted = false;
        for file in journals {
            match file.try_lock() {
                Ok(writer) if !writer.pending() => continue,
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Poisoned(_)) => interrupted = true,
                Ok(_) => needs_flush = true,
            }
            pending_journals += 1;
        }
        RecoveryReport {
            attempt: None,
            pending: rows
                .iter()
                .filter(|row| !row.saved())
                .map(|row| row.status())
                .collect(),
            pcm_bytes: bytes(&rows),
            high_water: self.high(),
            pending_journals,
            issue: if interrupted {
                Some(INTERRUPTED_WRITER.into())
            } else {
                needs_flush.then(|| {
                    "A transcript is waiting to be saved. Check the destination and flush.".into()
                })
            },
        }
    }

    pub(crate) fn pending_session(&self, session: uuid::Uuid) -> bool {
        lock(&self.rows)
            .iter()
            .any(|item| item.session == session && !item.saved())
    }

    pub(crate) fn find(&self, id: RecordingId) -> Option<Arc<PendingCapture>> {
        lock(&self.rows)
            .iter()
            .find(|row| row.id == id && !row.saved())
            .cloned()
    }

    pub(super) fn interrupted(&self, session: uuid::Uuid) {
        let rows = lock(&self.rows).clone();
        for row in rows
            .iter()
            .filter(|r| r.session == session && !r.ready.load(Ordering::Acquire))
        {
            row.interrupt();
        }
        // Stop or unwind can precede the regular close path.
        let journals = lock(&self.journals).clone();
        for file in journals {
            let mut journal = lock(&file);
            if journal.owner == session {
                journal.close();
            }
        }
        self.sweep();
    }

    /// Flush is a storage operation only. It never runs a model or emits
    /// live telemetry, IPC utterances, clipboard actions or Dot messages.
    pub(crate) fn flush(&self, selected: Option<RecordingId>) -> Result<RecoveryReport> {
        if let Some(id) = selected {
            ensure!(self.find(id).is_some(), "no pending capture with that ID");
        }
        let rows = lock(&self.rows).clone();
        let waiting = rows
            .iter()
            .map(|row| !row.journal_done())
            .collect::<Vec<_>>();
        let journals = lock(&self.journals).clone();
        for j in journals {
            let mut journal = lock(&j);
            if selected.is_none_or(|id| journal.contains(id)) {
                journal.flush_through(selected);
                // A prior unwind is recoverable only once this writer has
                // reconciled every queued row and its closing marker.
                if journal.finished() && journal.issue.is_none() {
                    j.clear_poison();
                }
            }
        }
        for (row, was_pending) in rows.into_iter().zip(waiting) {
            if selected.is_none_or(|id| row.id == id) {
                row.persist(true);
            } else if was_pending && row.journal_done() {
                row.persist(false);
            }
        }
        self.sweep();
        Ok(self.snapshot())
    }

    pub(crate) fn busy(&self) -> bool {
        matches!(self.operation.try_lock(), Err(TryLockError::WouldBlock))
    }

    pub(crate) fn journal_issue(&self) -> Option<String> {
        lock(&self.journals)
            .iter()
            .find_map(|journal| match journal.try_lock() {
                Ok(writer) => writer.issue.clone(),
                Err(TryLockError::Poisoned(_)) => Some(INTERRUPTED_WRITER.into()),
                Err(TryLockError::WouldBlock) => None,
            })
    }

    pub(crate) fn local_detail(&self, id: RecordingId) -> Option<(Results, Option<String>)> {
        let row = self.find(id)?;
        let results = lock(&row.results).clone();
        Some((results, row.diagnostic()))
    }
}
