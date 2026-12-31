use super::CaptureReceipt;
use super::Fault;
use super::Journal;
use super::RecoveryItem;
use super::Results;
use super::SavePhase;
use super::lock;
use crate::capture::LiveAudioSource;
use crate::domain::RecordingId;
use crate::storage::RecordingStore;
use crate::transcript::TranscriptSpeaker;
use chrono::DateTime;
use chrono::Utc;
use eyre::Result;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::TryLockError;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

type JournalBinding = (Arc<Mutex<Journal>>, Option<TranscriptSpeaker>);

/// This owner is registered *before* queue handoff. Model failures, worker
/// cancellation and failed disk calls cannot consume the only copy.
#[expect(
    clippy::struct_excessive_bools,
    reason = "retention, stream selection and source provenance are independent"
)]
pub(crate) struct PendingCapture {
    pub(crate) id: RecordingId,
    pub(crate) store: RecordingStore,
    pub(crate) source: LiveAudioSource,
    pub(crate) at: DateTime<Utc>,
    pub(crate) duration_ms: u64,
    pub(crate) samples: Arc<[f32]>,
    pub(crate) rate: u32,
    pub(crate) keep: bool,
    pub(crate) retained: bool,
    pub(crate) preserve: AtomicBool,
    pub(crate) words: bool,
    pub(crate) phones: bool,
    pub(crate) target: Option<(PathBuf, [String; 2])>,
    pub(crate) results: Mutex<Results>,
    pub(super) session: uuid::Uuid,
    pub(super) fault: Fault,
    pub(super) seq: OnceLock<u64>,
    pub(super) counter: Arc<AtomicU64>,
    pub(super) receipt: Mutex<CaptureReceipt>,
    pub(super) journal: Mutex<Vec<Arc<AtomicBool>>>,
    pub(super) binding: Mutex<Option<JournalBinding>>,
    pub(super) explicit: OnceLock<PathBuf>,
    pub(super) ready: AtomicBool,
    pub(super) local_only: AtomicBool,
    pub(super) released: AtomicBool,
}

impl std::fmt::Debug for PendingCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingCapture")
            .field("id", &self.id)
            .field("duration_ms", &self.duration_ms)
            .finish_non_exhaustive()
    }
}

impl PendingCapture {
    pub(super) fn keep_source(&self) -> bool {
        self.keep || self.preserve.load(Ordering::Acquire)
    }

    pub(crate) fn seq(&self) -> u64 {
        *self
            .seq
            .get_or_init(|| self.counter.fetch_add(1, Ordering::Relaxed))
    }

    pub(crate) fn pcm(&self) -> Result<Arc<[f32]>> {
        if self.rate == 16_000 {
            return Ok(Arc::clone(&self.samples));
        }
        Ok(crate::media::resample_linear(&self.samples, self.rate, 16_000)?.into())
    }

    pub(crate) fn save_source(&self) {
        let mut receipt = lock(&self.receipt);
        if receipt.phase != SavePhase::Released
            && receipt.source_hash.is_none()
            && receipt.issue.is_none()
            && let Err(error) = receipt.save_source(self)
        {
            self.local_only.store(true, Ordering::Release);
            receipt.issue = Some(crate::diagnostic::bounded(
                &format!("audio: {error:#}"),
                480,
            ));
        }
    }

    pub(crate) fn journal_done(&self) -> bool {
        lock(&self.journal)
            .iter()
            .all(|done| done.load(Ordering::Acquire))
    }

    /// Bind before inference, so a partially completed worker still knows
    /// which rotation and projection must receive its results on interruption.
    pub(crate) fn bind(
        &self,
        file: Option<&Arc<Mutex<Journal>>>,
        speaker: Option<TranscriptSpeaker>,
    ) -> Result<()> {
        if let Some(file) = file {
            let mut binding = lock(&self.binding);
            eyre::ensure!(
                !self.ready.load(Ordering::Acquire) && binding.is_none(),
                "capture is already bound or complete"
            );
            let mut journal = lock(file);
            journal.reserve()?;
            if let Some(path) = &journal.explicit {
                let _ = self.explicit.set(path.clone());
            }
            *binding = Some((Arc::clone(file), speaker));
        }
        Ok(())
    }

    pub(crate) fn complete(&self, results: Results) {
        self.finish(Some(results));
    }

    pub(super) fn interrupt(&self) {
        self.finish(None);
    }

    // Hold the binding lock through journal admission. A concurrent cancellation
    // must either observe the final result or own the incomplete window itself.
    fn finish(&self, completed: Option<Results>) {
        let mut binding = lock(&self.binding);
        if self.ready.load(Ordering::Acquire) {
            return;
        }
        let snapshot = {
            let mut results = lock(&self.results);
            if let Some(completed) = completed {
                *results = completed;
            } else {
                if self.words && results.words.is_none() {
                    results.word_error = Some("Recognition was interrupted".into());
                }
                if self.phones && results.phones.is_none() {
                    results.phone_error = Some("Recognition was interrupted".into());
                }
                self.preserve.store(true, Ordering::Release);
                self.local_only.store(true, Ordering::Release);
            }
            results.clone()
        };
        if let Some((file, speaker)) = binding.take() {
            let mut writer = lock(&file);
            writer.complete_bound(self, &snapshot, speaker);
            if !self.journal_done() {
                self.local_only.store(true, Ordering::Release);
            }
        }
        self.ready.store(true, Ordering::Release);
        drop(binding);
        self.persist(false);
    }

    // Model retries publish only new projections to a supplemental journal.
    // They must never re-enter the original completion or a live send path.
    pub(super) fn finish_retry(&self, result: &Results) {
        self.local_only.store(true, Ordering::Release);
        self.publish(result);
        self.ready.store(true, Ordering::Release);
        self.persist(false);
    }

    pub(crate) fn local_only(&self) -> bool {
        !self.saved() || self.local_only.load(Ordering::Acquire)
    }

    pub(crate) fn source_saved(&self) -> bool {
        lock(&self.receipt).source
    }
    pub(crate) fn publish(&self, result: &Results) {
        *lock(&self.results) = result.clone();
    }
    pub(crate) fn saved(&self) -> bool {
        self.released.load(Ordering::Acquire)
    }

    pub(super) fn persist(&self, retry: bool) {
        if !self.ready.load(Ordering::Acquire) || self.saved() {
            return;
        }
        let mut receipt = lock(&self.receipt);
        if !self.ready.load(Ordering::Acquire) || self.saved() {
            return;
        }
        // Wait for an explicit Flush after a failed write, even when the
        // producer races with the consumer on the first attempt.
        if !retry && receipt.issue.is_some() {
            return;
        }
        let results = lock(&self.results).clone();
        match receipt.save(self, &results, self.journal_done()) {
            Ok(()) => {
                self.receipt.clear_poison();
                self.released
                    .store(receipt.phase == SavePhase::Released, Ordering::Release);
            }
            Err(e) => {
                self.local_only.store(true, Ordering::Release);
                receipt.issue = Some(crate::diagnostic::bounded(&format!("{e:#}"), 480));
            }
        }
    }

    pub(super) fn status(&self) -> RecoveryItem {
        let ready = self.ready.load(Ordering::Acquire);
        let pending = !self.journal_done();
        let results = lock(&self.results);
        let (receipt, interrupted) = match self.receipt.try_lock() {
            Ok(receipt) => (Some(receipt), false),
            Err(TryLockError::WouldBlock) => (None, false),
            Err(TryLockError::Poisoned(_)) => (None, true),
        };
        let source = receipt.as_ref().is_some_and(|r| r.source);
        let metadata = receipt.as_ref().is_some_and(|r| {
            r.source
                && r.issue.is_none()
                && (!self.words || r.manifest.is_some())
                && (!self.phones || r.phones.is_some())
                && (self.retained || !(self.words || self.phones) || r.normalized.is_some())
        });
        let missing_file = receipt.as_ref().is_some_and(|r| {
            !r.source
                || (results.words.is_some() && r.manifest.is_none())
                || (results.phones.is_some() && r.phones.is_none())
                || (!self.retained && (self.words || self.phones) && r.normalized.is_none())
        });
        let io = receipt.as_ref().is_some_and(|r| r.issue.is_some());
        let issue = if interrupted {
            Some("Recording save worker panicked. Flush to recheck this window.".into())
        } else if io {
            Some("Saving failed. Free space or restore the destination, then flush.".into())
        } else if results.failed() {
            Some("Recognition incomplete. Retry the missing stream.".into())
        } else if pending {
            Some("Transcript save pending.".into())
        } else {
            None
        };
        RecoveryItem {
            recording_id: self.id,
            duration_ms: self.duration_ms,
            words: results.state(true, self.words),
            phonemes: results.state(false, self.phones),
            source_saved: source,
            metadata_saved: metadata,
            journal_pending: pending,
            can_retry: ready && !self.saved() && results.failed(),
            can_flush: ready && !self.saved() && (interrupted || io || pending || missing_file),
            retry_id: self.retained.then(|| self.session.to_string()),
            issue,
        }
    }

    pub(crate) fn diagnostic(&self) -> Option<String> {
        let results = lock(&self.results);
        let mut errors = Vec::new();
        if let Some(e) = &results.word_error {
            errors.push(format!("Words: {e}"));
        }
        if let Some(e) = &results.phone_error {
            errors.push(format!("IPA: {e}"));
        }
        drop(results);
        match self.receipt.try_lock() {
            Ok(receipt) => errors.extend(receipt.issue.iter().cloned()),
            Err(TryLockError::Poisoned(_)) => errors.push("Recording save worker panicked".into()),
            Err(TryLockError::WouldBlock) => {}
        }
        (!errors.is_empty()).then(|| errors.join(" / "))
    }
}
