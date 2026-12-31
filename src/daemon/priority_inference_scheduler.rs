use super::backlog_entry::BacklogEntry;
use super::backlog_job_kind::BacklogJobKind;
use super::backlog_job_state::BacklogJobState;
use super::inference_priority::InferencePriority;
use super::model_residency_summary::ModelResidencySummary;
use super::shared_model_host::SharedModelHost;
use chrono::SecondsFormat;
use chrono::Utc;
use eyre::Result;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::channel;
use std::thread::JoinHandle;
use teamy_cancellation::CancellationScope;
use teamy_cancellation::CancellationToken;

/// Maximum terminal backlog entries retained for UI and CLI inspection.
const MAX_HISTORY_ENTRIES: usize = 128;

type JobReply = Box<dyn FnOnce() + Send + 'static>;
type MaintenanceFn<S> = Box<dyn FnOnce(&mut S) + Send + 'static>;
type JobFn<S> = Box<
    dyn FnOnce(&mut S, &CancellationScope) -> (BacklogJobState, Option<String>, JobReply)
        + Send
        + 'static,
>;

struct QueuedJob<S> {
    id: u64,
    priority: InferencePriority,
    cancel_token: CancellationToken,
    work: JobFn<S>,
}

impl<S> PartialEq for QueuedJob<S> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.priority == other.priority
    }
}

impl<S> Eq for QueuedJob<S> {}

impl<S> PartialOrd for QueuedJob<S> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<S> Ord for QueuedJob<S> {
    fn cmp(&self, other: &Self) -> Ordering {
        // Higher priority (`Live` > `Batch`) wins; within equal priority, lower ID (FIFO) wins.
        self.priority
            .cmp(&other.priority)
            .then_with(|| other.id.cmp(&self.id))
    }
}

struct SchedulerState<S> {
    next_id: u64,
    queue: BinaryHeap<QueuedJob<S>>,
    running: Option<BacklogEntry>,
    queued_entries: Vec<BacklogEntry>,
    history: VecDeque<BacklogEntry>,
    idle_tasks: VecDeque<MaintenanceFn<S>>,
    shutdown: bool,
}

impl<S> Default for SchedulerState<S> {
    fn default() -> Self {
        Self {
            next_id: 1,
            queue: BinaryHeap::new(),
            running: None,
            queued_entries: Vec::new(),
            history: VecDeque::new(),
            idle_tasks: VecDeque::new(),
            shutdown: false,
        }
    }
}

impl<S> SchedulerState<S> {
    fn push_history(&mut self, entry: BacklogEntry) {
        if self.history.len() >= MAX_HISTORY_ENTRIES {
            self.history.pop_front();
        }
        self.history.push_back(entry);
    }
}

/// Priority-ordered single-worker inference scheduler with inspectable backlog state.
///
/// Guarantees that [`InferencePriority::Live`] microphone utterances always run ahead of
/// queued [`InferencePriority::Batch`] file transcriptions while preserving FIFO order
/// within each priority tier.
pub struct PriorityInferenceScheduler<S: Send + 'static = SharedModelHost> {
    shared: Arc<(Mutex<SchedulerState<S>>, Condvar)>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl<S: Send + 'static> std::fmt::Debug for PriorityInferenceScheduler<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (queued, running) = self.counts();
        f.debug_struct("PriorityInferenceScheduler")
            .field("queued", &queued)
            .field("running", &running)
            .finish_non_exhaustive()
    }
}

impl PriorityInferenceScheduler<SharedModelHost> {
    /// Start the production scheduler backed by a resident [`SharedModelHost`].
    ///
    /// # Errors
    ///
    /// Returns an error if the scheduler worker thread cannot be spawned.
    pub fn start_shared(residency: Arc<Mutex<ModelResidencySummary>>) -> Result<Self> {
        Self::start_with_state(SharedModelHost::new(residency))
    }
}

impl<S: Send + 'static> PriorityInferenceScheduler<S> {
    /// Start a scheduler owning `state` on a dedicated inference worker thread.
    ///
    /// # Errors
    ///
    /// Returns an error if the worker thread cannot be spawned.
    pub fn start_with_state(state: S) -> Result<Self> {
        let shared = Arc::new((Mutex::new(SchedulerState::<S>::default()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let handle = std::thread::Builder::new()
            .name("daemon-inference-scheduler".to_owned())
            .spawn(move || run_worker(state, &worker_shared))
            .map_err(|error| eyre::eyre!("could not start inference scheduler thread: {error}"))?;
        Ok(Self {
            shared,
            worker: Mutex::new(Some(handle)),
        })
    }

    /// Enqueue a typed inference job and return `(job_id, result_receiver)`.
    ///
    /// # Errors
    ///
    /// Returns an error if the scheduler has already shut down.
    pub fn submit<T, F>(
        &self,
        priority: InferencePriority,
        kind: BacklogJobKind,
        source_label: impl Into<String>,
        cancel_token: CancellationToken,
        work: F,
    ) -> Result<(u64, Receiver<Result<T>>)>
    where
        T: Send + 'static,
        F: FnOnce(&mut S, &CancellationScope) -> Result<T> + Send + 'static,
    {
        let (reply_tx, reply_rx) = channel();
        let wrapped: JobFn<S> = Box::new(move |state, scope| {
            let outcome = work(state, scope);
            let (final_state, error_text) = match &outcome {
                Ok(_) => (BacklogJobState::Completed, None),
                Err(error)
                    if error
                        .downcast_ref::<teamy_cancellation::CancellationError>()
                        .is_some() =>
                {
                    (BacklogJobState::Cancelled, None)
                }
                Err(error) => (BacklogJobState::Failed, Some(format!("{error:#}"))),
            };
            let reply: JobReply = Box::new(move || {
                let _ = reply_tx.send(outcome);
            });
            (final_state, error_text, reply)
        });
        let (lock, condvar) = &*self.shared;
        let mut guard = lock
            .lock()
            .map_err(|_poisoned| eyre::eyre!("scheduler lock poisoned"))?;
        if guard.shutdown {
            eyre::bail!("inference scheduler is shutting down");
        }
        let id = guard.next_id;
        guard.next_id = guard.next_id.saturating_add(1);
        let entry = BacklogEntry {
            id,
            priority,
            kind,
            source_label: source_label.into(),
            state: BacklogJobState::Queued,
            submitted_at: now_rfc3339(),
            started_at: None,
            completed_at: None,
            error: None,
        };
        guard.queued_entries.push(entry);
        guard.queue.push(QueuedJob {
            id,
            priority,
            cancel_token,
            work: wrapped,
        });
        condvar.notify_one();
        drop(guard);
        Ok((id, reply_rx))
    }

    /// Snapshot all active (`Running`, `Queued`) and recent historical backlog entries.
    #[must_use]
    pub fn snapshot(&self) -> Vec<BacklogEntry> {
        let (lock, _) = &*self.shared;
        let Ok(guard) = lock.lock() else {
            return Vec::new();
        };
        let mut entries = Vec::with_capacity(
            usize::from(guard.running.is_some()) + guard.queued_entries.len() + guard.history.len(),
        );
        if let Some(running) = &guard.running {
            entries.push(running.clone());
        }
        entries.extend(guard.queued_entries.iter().cloned());
        entries.extend(guard.history.iter().rev().cloned());
        entries
    }

    /// Return `(queued_count, running_count)`.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        let (lock, _) = &*self.shared;
        let Ok(guard) = lock.lock() else {
            return (0, 0);
        };
        (
            guard.queued_entries.len(),
            usize::from(guard.running.is_some()),
        )
    }

    /// Total number of pending (`Queued` + `Running`) jobs.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        let (queued, running) = self.counts();
        queued.saturating_add(running)
    }

    /// Execute a maintenance closure on the worker thread only when no jobs are queued or running.
    ///
    /// Returns `Ok(None)` without queueing or creating a backlog entry if the scheduler is busy.
    ///
    /// # Errors
    ///
    /// Returns an error if the scheduler has shut down or its lock is poisoned.
    pub fn run_when_idle<T, F>(&self, work: F) -> Result<Option<T>>
    where
        T: Send + 'static,
        F: FnOnce(&mut S) -> T + Send + 'static,
    {
        let (reply_tx, reply_rx) = channel();
        let (lock, condvar) = &*self.shared;
        let mut guard = lock
            .lock()
            .map_err(|_poisoned| eyre::eyre!("scheduler lock poisoned"))?;
        if guard.shutdown {
            eyre::bail!("inference scheduler is shutting down");
        }
        if guard.running.is_some() || !guard.queue.is_empty() {
            return Ok(None);
        }
        guard.idle_tasks.push_back(Box::new(move |state| {
            let result = work(state);
            let _ = reply_tx.send(result);
        }));
        condvar.notify_one();
        drop(guard);
        let value = reply_rx.recv().map_err(|_disconnected| {
            eyre::eyre!("inference scheduler stopped before completing maintenance")
        })?;
        Ok(Some(value))
    }

    /// Stop accepting new jobs, wake the worker thread, and wait for it to exit cleanly.
    pub fn shutdown(&self) {
        let (lock, condvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            while let Some(job) = guard.queue.pop() {
                job.cancel_token
                    .request_cancel("daemon scheduler shutting down");
                if let Some(pos) = guard
                    .queued_entries
                    .iter()
                    .position(|entry| entry.id == job.id)
                {
                    let mut entry = guard.queued_entries.remove(pos);
                    entry.state = BacklogJobState::Cancelled;
                    entry.completed_at = Some(now_rfc3339());
                    guard.push_history(entry);
                }
            }
            condvar.notify_all();
        }
        if let Ok(mut worker) = self.worker.lock()
            && let Some(handle) = worker.take()
        {
            let _ = handle.join();
        }
    }
}

impl<S: Send + 'static> Drop for PriorityInferenceScheduler<S> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum WorkerItem<S> {
    Job(QueuedJob<S>),
    IdleTask(MaintenanceFn<S>),
}

fn run_worker<S>(mut state: S, shared: &Arc<(Mutex<SchedulerState<S>>, Condvar)>) {
    let (lock, condvar) = &**shared;
    loop {
        let next_item = {
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            loop {
                if let Some(job) = guard.queue.pop() {
                    let mut entry = guard
                        .queued_entries
                        .iter()
                        .position(|item| item.id == job.id)
                        .map(|pos| guard.queued_entries.remove(pos));
                    if job.cancel_token.is_cancelled() {
                        if let Some(mut cancelled) = entry.take() {
                            cancelled.state = BacklogJobState::Cancelled;
                            cancelled.completed_at = Some(now_rfc3339());
                            guard.push_history(cancelled);
                        }
                        continue;
                    }
                    if let Some(ref mut running) = entry {
                        running.state = BacklogJobState::Running;
                        running.started_at = Some(now_rfc3339());
                    }
                    guard.running = entry;
                    break Some(WorkerItem::Job(job));
                }
                if let Some(task) = guard.idle_tasks.pop_front() {
                    break Some(WorkerItem::IdleTask(task));
                }
                if guard.shutdown {
                    break None;
                }
                let Ok(waited) = condvar.wait(guard) else {
                    return;
                };
                guard = waited;
            }
        };

        let Some(item) = next_item else {
            return;
        };
        let job = match item {
            WorkerItem::IdleTask(task) => {
                task(&mut state);
                continue;
            }
            WorkerItem::Job(job) => job,
        };
        let (final_state, error_text, send_reply) = match job.cancel_token.with_scope(|scope| {
            Ok::<_, teamy_cancellation::CancellationError>((job.work)(&mut state, &scope))
        }) {
            Ok((state, err, reply)) => (state, err, Some(reply)),
            Err(_) => (BacklogJobState::Cancelled, None, None),
        };
        if let Ok(mut guard) = lock.lock()
            && let Some(mut finished) = guard.running.take()
        {
            finished.completed_at = Some(now_rfc3339());
            finished.state = final_state;
            finished.error = error_text;
            guard.push_history(finished);
        }
        if let Some(send_reply) = send_reply {
            send_reply();
        }
    }
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn live_utterance_preempts_queued_batch_file_transcriptions() -> Result<()> {
        let execution_order = Arc::new(Mutex::new(Vec::<String>::new()));
        let scheduler = PriorityInferenceScheduler::start_with_state(Arc::clone(&execution_order))?;

        // Hold job 1 (`batch-1`) on a barrier so `batch-2`, `batch-3`, and `live-1` all queue behind it.
        let started_barrier = Arc::new(Barrier::new(2));
        let release_barrier = Arc::new(Barrier::new(2));
        let b1_started = Arc::clone(&started_barrier);
        let b1_release = Arc::clone(&release_barrier);

        let (_, rx_b1) = scheduler.submit(
            InferencePriority::Batch,
            BacklogJobKind::FileTranscription,
            "batch-1.wav",
            CancellationToken::new(),
            move |log, _scope| {
                b1_started.wait();
                b1_release.wait();
                log.lock().unwrap().push("batch-1".into());
                Ok("batch-1")
            },
        )?;
        started_barrier.wait();

        let (_, rx_b2) = scheduler.submit(
            InferencePriority::Batch,
            BacklogJobKind::FileTranscription,
            "batch-2.wav",
            CancellationToken::new(),
            |log, _scope| {
                log.lock().unwrap().push("batch-2".into());
                Ok("batch-2")
            },
        )?;
        let (_, rx_b3) = scheduler.submit(
            InferencePriority::Batch,
            BacklogJobKind::FileTranscription,
            "batch-3.wav",
            CancellationToken::new(),
            |log, _scope| {
                log.lock().unwrap().push("batch-3".into());
                Ok("batch-3")
            },
        )?;
        // Submit live utterances AFTER batch-2 and batch-3: they MUST run BEFORE batch-2 & batch-3!
        let (_, rx_l1) = scheduler.submit(
            InferencePriority::Live,
            BacklogJobKind::LiveUtterance,
            "mic-live-1",
            CancellationToken::new(),
            |log, _scope| {
                log.lock().unwrap().push("live-1".into());
                Ok("live-1")
            },
        )?;
        let (_, rx_l2) = scheduler.submit(
            InferencePriority::Live,
            BacklogJobKind::LiveUtterance,
            "mic-live-2",
            CancellationToken::new(),
            |log, _scope| {
                log.lock().unwrap().push("live-2".into());
                Ok("live-2")
            },
        )?;

        let mid_snapshot = scheduler.snapshot();
        assert_eq!(scheduler.counts(), (4, 1));
        assert!(mid_snapshot.iter().any(|entry| {
            entry.source_label == "batch-1.wav"
                && entry.state == BacklogJobState::Running
                && entry.started_at.is_some()
        }));

        // Unblock batch-1 and wait for all jobs to drain.
        release_barrier.wait();
        assert_eq!(rx_b1.recv()??, "batch-1");
        assert_eq!(rx_l1.recv()??, "live-1");
        assert_eq!(rx_l2.recv()??, "live-2");
        assert_eq!(rx_b2.recv()??, "batch-2");
        assert_eq!(rx_b3.recv()??, "batch-3");

        assert_eq!(
            *execution_order.lock().unwrap(),
            vec!["batch-1", "live-1", "live-2", "batch-2", "batch-3"]
        );

        let final_snapshot = scheduler.snapshot();
        assert_eq!(scheduler.pending_count(), 0);
        assert_eq!(final_snapshot.len(), 5);
        assert!(
            final_snapshot
                .iter()
                .all(|entry| entry.state == BacklogJobState::Completed)
        );
        scheduler.shutdown();
        Ok(())
    }

    #[test]
    fn cancelled_queued_job_is_skipped_and_recorded_as_cancelled() -> Result<()> {
        let executed = Arc::new(Mutex::new(Vec::<String>::new()));
        let scheduler = PriorityInferenceScheduler::start_with_state(Arc::clone(&executed))?;
        let started_barrier = Arc::new(Barrier::new(2));
        let release_barrier = Arc::new(Barrier::new(2));
        let b1_started = Arc::clone(&started_barrier);
        let b1_release = Arc::clone(&release_barrier);

        let (_, rx1) = scheduler.submit(
            InferencePriority::Batch,
            BacklogJobKind::FileTranscription,
            "blocker.wav",
            CancellationToken::new(),
            move |log, _scope| {
                b1_started.wait();
                b1_release.wait();
                log.lock().unwrap().push("blocker".into());
                Ok(())
            },
        )?;
        started_barrier.wait();

        let cancel_token = CancellationToken::new();
        let (cancelled_id, _rx_cancelled) = scheduler.submit(
            InferencePriority::Batch,
            BacklogJobKind::FileTranscription,
            "cancelled.wav",
            cancel_token.clone(),
            |log, _scope| {
                log.lock().unwrap().push("cancelled".into());
                Ok(())
            },
        )?;
        cancel_token.request_cancel("user cancelled batch item");
        release_barrier.wait();
        rx1.recv()??;

        // Enqueue a sentinel to ensure the cancelled job has been processed past the queue.
        let (_, rx_done) = scheduler.submit(
            InferencePriority::Batch,
            BacklogJobKind::FileTranscription,
            "after.wav",
            CancellationToken::new(),
            |log, _scope| {
                log.lock().unwrap().push("after".into());
                Ok(())
            },
        )?;
        rx_done.recv()??;

        assert_eq!(*executed.lock().unwrap(), vec!["blocker", "after"]);
        let entry = scheduler
            .snapshot()
            .into_iter()
            .find(|item| item.id == cancelled_id)
            .expect("cancelled job should appear in backlog history");
        assert_eq!(entry.state, BacklogJobState::Cancelled);
        scheduler.shutdown();
        Ok(())
    }

    #[test]
    fn run_when_idle_executes_without_polluting_backlog_and_skips_when_busy() -> Result<()> {
        let scheduler = PriorityInferenceScheduler::start_with_state(10_u32)?;
        let value = scheduler.run_when_idle(|state| {
            *state += 5;
            *state
        })?;
        assert_eq!(value, Some(15));
        assert_eq!(scheduler.snapshot().len(), 0);

        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let s = Arc::clone(&started);
        let r = Arc::clone(&release);
        let (_, rx) = scheduler.submit(
            InferencePriority::Batch,
            BacklogJobKind::FileTranscription,
            "busy.wav",
            CancellationToken::new(),
            move |_state, _scope| {
                s.wait();
                r.wait();
                Ok(())
            },
        )?;
        started.wait();
        assert_eq!(scheduler.run_when_idle(|state| *state)?, None);
        release.wait();
        rx.recv()??;
        scheduler.shutdown();
        Ok(())
    }
}
