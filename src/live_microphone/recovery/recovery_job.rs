use super::JournalTarget;
use super::PendingCapture;
use super::RecoveryAction;
use super::RecoveryOutcome;
use super::RecoveryQueue;
use super::Results;
use super::lock;
use crate::daemon::LiveWordLease;
use crate::daemon::PriorityInferenceScheduler;
use crate::daemon::SharedModelHost;
use crate::daemon::WindowClient;
use crate::live_microphone::LiveConsumerBackend;
use crate::live_microphone::LiveModelCache;
use crate::live_microphone::PhoneModelWorker;
use crate::live_microphone::Recognition;
use crate::media::AudioProfile;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::PhoneModelDir;
use crate::paths::PhoneModelDirSelection;
use crate::paths::WhisperModelDir;
use crate::phone_runtime::PhoneChunk;
use crate::speech::Profile;
use crate::speech::SpeechEngine;
use crate::storage::RecordingStore;
use crate::workflow::TranscriptionOptions;
use crate::workflow::TranscriptionSession;
use crate::workflow::WindowWords;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use std::sync::Arc;
use teamy_cancellation::CancellationToken;

/// Local-only operation. There is no dependency here on a live output
/// sink, popup, clipboard, delivery queue, or a microphone lease.
pub(crate) struct RecoveryJob {
    pub(crate) queue: Arc<RecoveryQueue>,
    pub(crate) home: AppHome,
    pub(crate) cache: CacheHome,
    pub(crate) private: bool,
    pub(crate) scheduler: Option<Arc<PriorityInferenceScheduler<SharedModelHost>>>,
    pub(crate) local_cache: Option<Arc<LiveModelCache>>,
}

impl RecoveryJob {
    pub(crate) fn run(self, action: RecoveryAction) -> Result<RecoveryOutcome> {
        if action == RecoveryAction::Status {
            return Ok(RecoveryOutcome {
                report: self.queue.snapshot(),
                local_result: None,
                diagnostic: None,
            });
        }
        let _operation = self
            .queue
            .operation
            .try_lock()
            .or_else(|error| match error {
                std::sync::TryLockError::Poisoned(error) => Ok(error.into_inner()),
                std::sync::TryLockError::WouldBlock => {
                    Err(eyre!("a recovery operation is already running"))
                }
            })?;
        let row = match action {
            RecoveryAction::Status => unreachable!(),
            RecoveryAction::Flush { recording_id } => {
                let report = self.queue.flush(recording_id)?;
                let diagnostic = report
                    .pending
                    .iter()
                    .find_map(|item| self.queue.find(item.recording_id)?.diagnostic())
                    .or_else(|| self.queue.journal_issue());
                return Ok(RecoveryOutcome {
                    report,
                    local_result: None,
                    diagnostic,
                });
            }
            RecoveryAction::RetryMissing { recording_id } => {
                let row = self
                    .queue
                    .find(recording_id)
                    .ok_or_else(|| eyre!("no pending window with that ID"))?;
                ensure!(
                    row.status().can_retry,
                    "recognition is already complete or still in progress. Flush retries saving only"
                );
                row
            }
            RecoveryAction::RetryRecording {
                recording_id,
                words,
                phonemes,
            } => {
                let root = if self.private {
                    self.home.join("private")
                } else {
                    self.home.as_ref().to_path_buf()
                };
                self.queue
                    .retained(RecordingStore::new(root), recording_id, words, phonemes)?
            }
        };
        if let Some(cache) = &self.local_cache {
            let _ = cache.unload();
        }
        self.queue.recognize_again(
            &row,
            |pcm| self.words(&row, pcm),
            |pcm| self.phones(&row, pcm),
        )
    }

    fn words(&self, row: &PendingCapture, pcm: Arc<[f32]>) -> Result<WindowWords> {
        let (engine, model, cuda) = Profile::live_words(&self.home, &self.cache, None, None)?;
        let options = TranscriptionOptions {
            engine,
            cuda,
            model_dir: model.to_path_buf(),
            max_decode_tokens: 448,
            chunk_duration_us: None,
            profile: AudioProfile::Original,
        };
        if let Some(shared) = &self.scheduler {
            let lease = LiveWordLease::acquire(shared, options, CancellationToken::new())?;
            return LiveConsumerBackend::Shared(Arc::clone(shared)).words_pcm(
                row.id,
                pcm,
                (*lease.options).clone(),
            );
        }
        if !self.private
            && let Some(result) = CancellationToken::new().with_scope(|scope| -> Result<_> {
                let host = WindowClient::connect(
                    &self.home,
                    None,
                    engine,
                    &model,
                    &Recognition::Words,
                    cuda,
                    &scope,
                )?;
                Ok(host.map(|host| host.words_pcm(row.id, &pcm)))
            })?
        {
            return result;
        }
        TranscriptionSession::for_home(&self.home).recognize_pcm(&pcm, &options, None)
    }

    fn phones(&self, row: &PendingCapture, pcm: Arc<[f32]>) -> Result<Vec<PhoneChunk>> {
        let dir = PhoneModelDir::resolve(&self.home, None)?;
        if let Some(shared) = &self.scheduler {
            return LiveConsumerBackend::Shared(Arc::clone(shared)).phones_pcm(row.id, pcm, &dir);
        }
        if !self.private
            && let Some(result) = CancellationToken::new().with_scope(|scope| -> Result<_> {
                let host = WindowClient::connect(
                    &self.home,
                    None,
                    SpeechEngine::Whisper,
                    &WhisperModelDir::from(self.home.as_ref().to_path_buf()),
                    &Recognition::Phonemes(dir.clone()),
                    CudaWhisperOptions::default(),
                    &scope,
                )?;
                Ok(host.map(|host| host.phones_pcm(row.id, &pcm)))
            })?
        {
            return result;
        }
        PhoneModelWorker::load(&dir, None)?.recognize(pcm)
    }
}

// Each retry owns a fresh inference request. A panicking model must
// not unwind past an already completed sibling or its journal reservation.
fn attempt_stream<T>(run: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
        .unwrap_or_else(|_| Err(eyre!("Recognition worker stopped unexpectedly")))
}

impl RecoveryQueue {
    pub(super) fn recognize_again(
        &self,
        row: &Arc<PendingCapture>,
        words: impl FnOnce(Arc<[f32]>) -> Result<WindowWords>,
        phones: impl FnOnce(Arc<[f32]>) -> Result<Vec<PhoneChunk>>,
    ) -> Result<RecoveryOutcome> {
        let mut results = lock(&row.results).clone();
        let need_words = row.words && results.words.is_none();
        let need_phones = row.phones && results.phones.is_none();
        ensure!(
            need_words || need_phones,
            "all requested recognition streams already completed"
        );
        // Retry only the missing projection. A completed or rotated journal
        // is immutable. Use a supplemental pair in the original destination,
        // carrying the same utterance sequence and only newly recognized text.
        // A previous capture session can still be stopping while the user
        // retries a failed stream. Its cancellation cannot close this writer.
        let attempt = uuid::Uuid::new_v4();
        let retry_file = if let Some(target) = &row.target {
            self.open(
                Some(JournalTarget::new(&row.store, target)),
                None,
                row.at,
                attempt,
            )?
        } else if let Some(path) = row.explicit.get() {
            let mut name = path
                .file_name()
                .ok_or_else(|| eyre!("missing transcript name"))?
                .to_owned();
            name.push(format!(".recovered-{}.txt", uuid::Uuid::new_v4()));
            self.open(None, Some(path.with_file_name(name)), row.at, attempt)?
        } else {
            None
        };
        let mut delta = Results::default();
        let pcm = row.pcm();
        if need_words {
            let outcome = match &pcm {
                Ok(data) => attempt_stream(|| words(Arc::clone(data))),
                Err(e) => Err(eyre!("{e:#}")),
            };
            results.set_words(outcome, pcm.as_ref().map_or(0, |v| v.len()));
            delta.words.clone_from(&results.words);
            row.publish(&results);
        }
        if need_phones {
            let outcome = match pcm {
                Ok(data) => attempt_stream(|| phones(data)),
                Err(e) => Err(e),
            };
            results.set_phones(outcome);
            delta.phones.clone_from(&results.phones);
            row.publish(&results);
        }
        if let Some(file) = retry_file {
            let mut writer = lock(&file);
            if delta.words.is_some() || delta.phones.is_some() {
                writer.push(row, &delta, Some(row.source.into()));
                writer.close();
            } else {
                // No successful projection. Discard the empty reservation,
                // leaving the original transcript and all pending rows alone.
                writer.closed = true;
            }
        }
        row.finish_retry(&results);
        self.sweep();
        let mut report = self.snapshot();
        report.attempt = Some(row.status());
        Ok(RecoveryOutcome {
            report,
            local_result: Some(results),
            diagnostic: row.diagnostic().or_else(|| self.journal_issue()),
        })
    }
}
