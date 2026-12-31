use super::Journal;
use super::JournalTarget;
use super::MAX_RATE;
use super::PendingCapture;
use super::RecoveryQueue;
use super::lock;
use crate::capture::LiveAudioSource;
use crate::domain::RecordingId;
use crate::storage::RecordingStore;
use chrono::DateTime;
use chrono::Utc;
use eyre::Result;
use eyre::ensure;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;

/// Immutable capture policy, including the session's original privacy root.
/// No recovery job consults the *current* output folder for old data.
pub(crate) struct CapturePlan {
    pub(crate) queue: Arc<RecoveryQueue>,
    pub(crate) store: RecordingStore,
    pub(crate) keep: bool,
    pub(crate) words: bool,
    pub(crate) phones: bool,
    pub(crate) target: Option<(PathBuf, [String; 2])>,
    pub(crate) sequence: Arc<AtomicU64>,
    pub(crate) session: uuid::Uuid,
}

impl CapturePlan {
    pub(crate) fn admit(
        &self,
        source: LiveAudioSource,
        at: DateTime<Utc>,
        rate: u32,
        raw: Vec<f32>,
    ) -> Result<Arc<PendingCapture>> {
        ensure!(
            (1..=MAX_RATE).contains(&rate)
                && !raw.is_empty()
                && raw.len() as u64 <= u64::from(rate) * 30
                && raw.iter().all(|s| s.is_finite()),
            "rejected invalid capture window (maximum 30 seconds at 192 kHz)"
        );
        let row = Arc::new(PendingCapture {
            id: RecordingId::new(),
            store: self.store.clone(),
            source,
            at,
            duration_ms: raw.len() as u64 * 1000 / u64::from(rate),
            samples: raw.into(),
            rate,
            keep: self.keep,
            words: self.words,
            phones: self.phones,
            retained: false,
            preserve: AtomicBool::default(),
            target: self.target.clone(),
            session: self.session,
            fault: self.queue.fault.clone(),
            counter: Arc::clone(&self.sequence),
            seq: OnceLock::default(),
            results: Mutex::default(),
            receipt: Mutex::default(),
            journal: Mutex::default(),
            binding: Mutex::default(),
            explicit: OnceLock::new(),
            ready: AtomicBool::default(),
            local_only: AtomicBool::default(),
            released: AtomicBool::default(),
        });
        self.queue.admit(Arc::clone(&row))?;
        Ok(row)
    }

    pub(crate) fn open(
        &self,
        at: DateTime<Utc>,
        explicit: Option<&std::path::Path>,
    ) -> Result<Option<Arc<Mutex<Journal>>>> {
        let pair = self
            .target
            .as_ref()
            .map(|target| JournalTarget::new(&self.store, target));
        let journal = self.queue.open(
            pair,
            explicit.map(std::path::Path::to_owned),
            at,
            self.session,
        )?;
        if let Some(file) = &journal {
            lock(file).flush();
        }
        Ok(journal)
    }

    pub(crate) fn close(&self, journal: Option<&Arc<Mutex<Journal>>>) {
        if let Some(journal) = journal {
            lock(journal).close();
        }
        self.queue.sweep();
    }
}

impl Drop for CapturePlan {
    fn drop(&mut self) {
        self.queue.interrupted(self.session);
    }
}
