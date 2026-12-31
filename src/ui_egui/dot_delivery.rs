//! Explicit sharing controls. No network work on the UI thread.

mod dot_cursor_writer;
mod manual;
mod receipt;

use crate::dot_bridge::BridgeConfig;
use crate::dot_bridge::ConnectError;
use crate::dot_bridge::{self};
use crate::live_microphone::StudioTranscriptEvent;
use crate::transcript::TranscriptTextMode;
use crate::transcript_batcher::ARM_GUARD;
use crate::transcript_batcher::DeliveryOptions;
use crate::transcript_batcher::DisarmReason;
use crate::transcript_batcher::IpaSharingTransition;
use crate::transcript_batcher::ReplayUtterance;
use crate::transcript_batcher::TranscriptBatcher;
use crate::ui_egui::dot_delivery_cursor::DotDeliveryCursor;
use crate::ui_egui::session::StudioData;
use crate::ui_egui::utterance_dot_state::UtteranceDotState;
use chrono::DateTime;
use chrono::SecondsFormat;
use chrono::Utc;
use eframe::egui::Checkbox;
use eframe::egui::DragValue;
use eframe::egui::Ui;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::SyncSender;
use std::sync::mpsc::TryRecvError;
use std::sync::mpsc::{self};
use std::thread::Builder;
use std::time::Duration;
use std::time::Instant;
use teamy_dot_bridge_protocol::ExcerptState;
use teamy_dot_bridge_protocol::Receipt;
use teamy_dot_bridge_protocol::RelayState;
use teamy_dot_bridge_protocol::SubmitExcerpt;
use teamy_dot_bridge_protocol::WakeState;
use teamy_dot_bridge_protocol::managed::Paired;
use teamy_dot_bridge_protocol::managed::{self};
use tokio::runtime::Builder as RuntimeBuilder;
use tokio::sync::Notify;
use tokio::sync::mpsc as tokio_mpsc;
use tokio::time::sleep;
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Clone, Debug, Default)]
pub(super) struct DotBatcherSnapshot {
    pub popup_only: bool,
    pub queue_full: bool,
    pub unsent_batches: usize,
    pub disarm_reason: Option<DisarmReason>,
    pub cursor: DotDeliveryCursor,
}

impl DotBatcherSnapshot {
    pub(super) fn from_studio(studio: &StudioData) -> Self {
        Self {
            popup_only: studio.dot_batches.popup_only(),
            queue_full: studio.dot_batches.queue_full(),
            unsent_batches: studio.dot_batches.unsent_batches(),
            disarm_reason: studio.dot_batches.disarm_reason(),
            cursor: studio.dot_delivery_cursor(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DotUiAction {
    Arm,
    Stop,
    Disconnect,
    ReplayUnsent,
}

struct DotBatchAck {
    acknowledged_at: DateTime<Utc>,
    session_id: String,
    batch_id: String,
    batch_sequence: u32,
    utterance_seqs: Vec<u64>,
    state: ExcerptState,
}

#[derive(Default)]
struct DotTickOutcome {
    start_tracking_after_drop: bool,
    unsent_seqs: Vec<u64>,
    queued_seqs: Vec<u64>,
    in_flight_seqs: Vec<u64>,
    acks: Vec<DotBatchAck>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DeliveryPhase {
    #[default]
    Idle,
    Sending,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum StatusCheckPhase {
    #[default]
    Idle,
    Checking,
    Failed,
}

#[derive(Default)]
pub(super) struct DotDelivery {
    monitor: Option<Monitor>,
    wake_test: Option<Receiver<Option<String>>>,
    wake_result: Option<String>,
    receipt: receipt::Form,
    manual: manual::Form,
    connected: Option<BridgeConfig>,
    problem: Option<ConnectError>,
    session: Option<Session>,
    replay_only: bool,
    replay_backlog: VecDeque<ReplayUtterance>,
    pending_submit: Option<SubmitExcerpt>,
    pending_utterance_seqs: Vec<u64>,
    last_batch_id: Option<String>,
    delivery_phase: DeliveryPhase,
    status_phase: StatusCheckPhase,
    last_state: Option<ExcerptState>,
    disarm_notice: Option<DisarmReason>,
    cursor_writer: dot_cursor_writer::DotCursorWriter,
}

struct MonitorUpdate {
    config: BridgeConfig,
    verification: Option<receipt::Verification>,
}

struct Monitor {
    rx: Receiver<Result<MonitorUpdate, ConnectError>>,
    verify: tokio_mpsc::Sender<Uuid>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.stop_notify.notify_waiters();
    }
}

struct Session {
    ready_at: Instant,
    id: String,
    tx: tokio_mpsc::Sender<Request>,
    rx: Receiver<Reply>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.stop_notify.notify_waiters();
    }
}

enum Request {
    Submit(SubmitExcerpt),
    Status(String),
}

enum Reply {
    Submit(Option<Receipt>),
    Status(Option<Receipt>),
}

impl Session {
    fn start(config: BridgeConfig, armed_at: Instant) -> Option<Self> {
        let (tx, mut requests) = tokio_mpsc::channel(4);
        let (replies, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let stop_notify = Arc::new(Notify::new());
        let stopped_notify = Arc::clone(&stop_notify);
        Builder::new()
            .name("transcriber-dot-vox".into())
            .spawn(move || {
                let runtime = match RuntimeBuilder::new_current_thread().enable_all().build() {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        tracing::warn!(%error, "could not start Dot delivery runtime");
                        return;
                    }
                };
                runtime.block_on(async move {
                    let mut lane: Option<Paired> = None;
                    while let Some(request) = requests.recv().await {
                        if stopped.load(Ordering::Acquire) {
                            break;
                        }
                        let reply = tokio::select! {
                            biased;
                            () = stopped_notify.notified() => break,
                            reply = execute_request(&config, &mut lane, request) => reply,
                        };
                        if replies.send(reply).is_err() {
                            break;
                        }
                    }
                });
            })
            .map_err(|error| {
                tracing::warn!(%error, "could not spawn Dot delivery worker thread");
                error
            })
            .ok()?;
        Some(Self {
            ready_at: armed_at + ARM_GUARD,
            id: Uuid::new_v4().to_string(),
            tx,
            rx,
            stop,
            stop_notify,
        })
    }
}

async fn execute_request(
    config: &BridgeConfig,
    cached_lane: &mut Option<Paired>,
    request: Request,
) -> Reply {
    let is_status = matches!(request, Request::Status(_));
    let receipt = timeout(Duration::from_secs(45), async {
        if cached_lane.is_none() {
            match config.delivery_lane().await {
                Ok(paired) => *cached_lane = Some(paired),
                Err(state) => {
                    tracing::warn!(?state, "could not open Dot delivery lane");
                    return None;
                }
            }
        }
        let lane = cached_lane.as_ref()?;
        let rpc_result = match request {
            Request::Submit(excerpt) => {
                lane.client
                    .submit_excerpt(lane.pairing.clone(), excerpt)
                    .await
            }
            Request::Status(batch_id) => {
                lane.client
                    .get_excerpt_status(lane.pairing.clone(), batch_id)
                    .await
            }
        };
        match rpc_result {
            Ok(receipt) => Some(receipt),
            Err(error) => {
                tracing::warn!(?error, "Dot delivery RPC failed; resetting cached lane");
                *cached_lane = None;
                None
            }
        }
    })
    .await
    .unwrap_or_else(|elapsed| {
        tracing::warn!(%elapsed, "timed out waiting for Dot delivery RPC");
        *cached_lane = None;
        None
    });
    if is_status {
        Reply::Status(receipt)
    } else {
        Reply::Submit(receipt)
    }
}

// This worker handles lifecycle and receipt RPCs. It has no access to the batcher or
// the sending queue. Dropping the Monitor sets the stop flag (terminating any
// pending launcher) and closes the receiver so a late Connect result cannot
// restore a disconnected or Private session.
fn start_monitor() -> Option<Monitor> {
    let (tx, rx) = mpsc::sync_channel(1);
    let (verify, requests) = tokio_mpsc::channel(1);
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    let stop_notify = Arc::new(Notify::new());
    let stopped_notify = Arc::clone(&stop_notify);
    Builder::new()
        .name("transcriber-dot-connect".into())
        .spawn(move || {
            let runtime = match RuntimeBuilder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(error) => {
                    tracing::warn!(%error, "could not start Dot connection monitor runtime");
                    return;
                }
            };
            runtime.block_on(watch_connection(tx, requests, stopped, stopped_notify));
        })
        .map_err(|error| {
            tracing::warn!(%error, "could not spawn Dot connection monitor thread");
            error
        })
        .ok()?;
    Some(Monitor {
        rx,
        verify,
        stop,
        stop_notify,
    })
}

async fn watch_connection(
    tx: SyncSender<Result<MonitorUpdate, ConnectError>>,
    mut requests: tokio_mpsc::Receiver<Uuid>,
    stopped: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
) {
    let paired = match dot_bridge::connect_with_stop(None, Some(&stopped)).await {
        Ok(paired) => paired,
        Err(error) => {
            if !stopped.load(Ordering::Acquire) {
                tracing::warn!(?error, "Dot connection monitor could not connect");
                let _sent = tx.send(Err(error));
            }
            return;
        }
    };
    let mut config = BridgeConfig {
        endpoint: paired.endpoint,
        status: paired.status,
    };
    let mut verification = None;
    while !stopped.load(Ordering::Acquire) {
        if tx
            .send(Ok(MonitorUpdate {
                config: config.clone(),
                verification: verification.take(),
            }))
            .is_err()
        {
            return;
        }
        tokio::select! {
            biased;
            () = stop_notify.notified() => return,
            request = requests.recv() => {
                let Some(marker) = request else { return };
                if stopped.load(Ordering::Acquire) {
                    return;
                }
                // Publish the result together with the *next* validated hello.
                verification = Some(receipt::verify(&config, marker, &stopped).await);
            }
            () = sleep(Duration::from_secs(2)) => {}
        }
        if stopped.load(Ordering::Acquire) {
            return;
        }
        let reply = timeout(Duration::from_secs(2), paired.client.hello()).await;
        if let Ok(Ok(Some(hello))) = &reply {
            if config.ready() && !hello.delivery_ready {
                tracing::warn!("Dot connection lost delivery readiness");
                let _sent = tx.send(Err(ConnectError::Relay(RelayState::Unreachable)));
                return;
            }
            config.status.state = if hello.delivery_ready {
                RelayState::DeliveryReady
            } else {
                RelayState::Paired
            };
            config.status.wake = hello.wake;
        }
        let selection_matches = match managed::selection() {
            Ok(Some(id)) => id.to_string() == config.endpoint.connection,
            Ok(None) => false,
            Err(error) => {
                tracing::warn!(%error, "could not read Dot selection during health check");
                false
            }
        };
        let healthy = matches!(
            reply,
            Ok(Ok(Some(ref hello)))
                if hello.endpoint == config.endpoint && hello.delivery_ready == config.ready()
        ) && selection_matches;
        if !healthy {
            tracing::warn!("Dot connection health check failed");
            let _sent = tx.send(Err(ConnectError::Relay(RelayState::Unreachable)));
            return;
        }
    }
}

// A separate explicit action, with no access to audio or the batcher.
fn start_wake_test(config: BridgeConfig) -> Option<Receiver<Option<String>>> {
    let (tx, rx) = mpsc::channel();
    Builder::new()
        .name("transcriber-test-wake".into())
        .spawn(move || {
            let runtime = match RuntimeBuilder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(error) => {
                    tracing::warn!(%error, "could not start Dot test-wake runtime");
                    return;
                }
            };
            let result = runtime.block_on(async move {
                let paired = dot_bridge::inspect().await.ok()?;
                if paired.endpoint != config.endpoint
                    || !matches!(
                        paired.status.wake,
                        WakeState::Ready | WakeState::PushReady | WakeState::AwaitingApproval
                    )
                {
                    return None;
                }
                let id = timeout(
                    Duration::from_secs(60),
                    paired.client.test_wake(paired.pairing),
                )
                .await
                .ok()?
                .ok()??;
                Uuid::parse_str(&id).ok().map(|value| value.to_string())
            });
            let _sent = tx.send(result);
        })
        .map_err(|error| {
            tracing::warn!(%error, "could not spawn Dot test-wake worker thread");
            error
        })
        .ok()?;
    Some(rx)
}

impl DotDelivery {
    #[cfg(test)]
    pub(super) fn disconnect(&mut self, batcher: &mut TranscriptBatcher) {
        self.stop(batcher);
        self.clear_connection_state();
    }

    pub(super) fn disconnect_studio(&mut self, studio: &mut StudioData) {
        self.stop_studio(studio);
        self.clear_connection_state();
    }

    fn clear_connection_state(&mut self) {
        self.connected = None;
        self.monitor = None;
        self.wake_test = None;
        self.wake_result = None;
        self.receipt.reset();
        self.problem = None;
        self.last_state = None;
        self.last_batch_id = None;
        self.disarm_notice = None;
    }

    fn poll_connection(&mut self, batcher: &mut TranscriptBatcher, outcome: &mut DotTickOutcome) {
        let Some(monitor) = &self.monitor else {
            return;
        };
        let error = match monitor.rx.try_recv() {
            Ok(Ok(MonitorUpdate {
                config,
                verification,
            })) => {
                if self.connected.as_ref().is_some_and(|old| {
                    old.endpoint != config.endpoint || old.status.wake != config.status.wake
                }) {
                    self.receipt.reset();
                    self.manual.reset();
                    self.wake_test = None;
                    self.wake_result = None;
                }
                if let Some(result) = verification {
                    self.wake_result = None;
                    self.receipt.finish(result, &config);
                }
                self.connected = Some(config);
                return;
            }
            Ok(Err(error)) => error,
            Err(TryRecvError::Disconnected) => ConnectError::Relay(RelayState::Unreachable),
            Err(TryRecvError::Empty) => return,
        };
        if self.is_armed() && !batcher.popup_only() {
            outcome.start_tracking_after_drop = true;
        }
        outcome
            .unsent_seqs
            .extend(std::mem::take(&mut self.pending_utterance_seqs));
        outcome
            .unsent_seqs
            .extend(batcher.cancel_returning_utterances());
        outcome
            .unsent_seqs
            .extend(self.replay_backlog.drain(..).map(|item| item.utterance_seq));
        self.manual.reset();
        self.clear_session_state();
        self.clear_connection_state();
        self.problem = Some(error);
    }

    pub(super) const fn is_armed(&self) -> bool {
        self.session.is_some() && !self.replay_only
    }

    pub(super) fn is_active(&self) -> bool {
        self.session.is_some()
            || !self.replay_backlog.is_empty()
            || self.monitor.is_some()
            || self.wake_test.is_some()
            || matches!(self.delivery_phase, DeliveryPhase::Sending)
            || matches!(self.status_phase, StatusCheckPhase::Checking)
    }

    pub(super) fn stop(&mut self, batcher: &mut TranscriptBatcher) {
        self.manual.reset();
        batcher.cancel();
        self.replay_backlog.clear();
        self.clear_session_state();
        self.disarm_notice = None;
    }

    pub(super) fn stop_studio(&mut self, studio: &mut StudioData) {
        studio.set_dot_tracking_after_drop(false);
        let queued = studio.dot_batches.cancel_returning_utterances();
        studio.set_utterances_dot_state(&queued, UtteranceDotState::Discarded);
        if !self.pending_utterance_seqs.is_empty() {
            let pending = std::mem::take(&mut self.pending_utterance_seqs);
            studio.set_utterances_dot_state(&pending, UtteranceDotState::Discarded);
        }
        self.replay_backlog.clear();
        self.manual.reset();
        self.clear_session_state();
        self.disarm_notice = None;
    }

    fn clear_session_state(&mut self) {
        self.session = None;
        self.replay_only = false;
        self.pending_submit = None;
        self.pending_utterance_seqs.clear();
        self.last_batch_id = None;
        self.delivery_phase = DeliveryPhase::Idle;
        self.status_phase = StatusCheckPhase::Idle;
    }

    pub(super) fn apply_studio_action(&mut self, studio: &mut StudioData, action: DotUiAction) {
        match action {
            DotUiAction::Arm => self.arm_studio(studio),
            DotUiAction::Stop => self.stop_studio(studio),
            DotUiAction::Disconnect => self.disconnect_studio(studio),
            DotUiAction::ReplayUnsent => self.replay_unsent(studio),
        }
    }

    pub(super) fn configure_studio(
        &self,
        studio: &mut StudioData,
        options: DeliveryOptions,
    ) -> Option<IpaSharingTransition> {
        let (transition, discarded) = studio.dot_batches.configure_tracked(options);
        if !discarded.is_empty() {
            studio.set_utterances_dot_state(&discarded, UtteranceDotState::Discarded);
        }
        if let Some(transition) = transition {
            self.log_ipa_sharing_transition(transition);
        }
        transition
    }

    #[cfg(test)]
    pub(super) fn configure_batcher(
        &self,
        batcher: &mut TranscriptBatcher,
        options: DeliveryOptions,
    ) -> Option<IpaSharingTransition> {
        let transition = batcher.configure(options);
        if let Some(transition) = transition {
            self.log_ipa_sharing_transition(transition);
        }
        transition
    }

    fn log_ipa_sharing_transition(&self, transition: IpaSharingTransition) {
        let session_id = self
            .session
            .as_ref()
            .map_or("none", |session| session.id.as_str());
        let in_flight_batch_id = self
            .pending_submit
            .as_ref()
            .map_or("none", |batch| batch.batch_id.as_str());
        let in_flight_sequence = self.pending_submit.as_ref().map(|batch| batch.sequence);
        tracing::info!(
            transition = transition.label(),
            previous_text_mode = transition.previous.log_token(),
            text_mode = transition.current.log_token(),
            previous_send_phonemes = transition.previous.includes_ipa(),
            send_phonemes = transition.current.includes_ipa(),
            armed = transition.armed,
            popup_only = transition.popup_only,
            queued_batches = transition.queued_batches,
            pending_bytes = transition.pending_bytes,
            issued_sequence = transition.issued_sequence,
            session_id,
            delivery_phase = ?self.delivery_phase,
            in_flight_batch_id,
            in_flight_sequence = ?in_flight_sequence,
            "Dot IPA sharing changed ({}); subsequent utterances updated and queued payloads preserved verbatim",
            transition.label(),
        );
    }

    #[cfg(test)]
    pub(super) fn tick(&mut self, batcher: &mut TranscriptBatcher, is_private: bool) {
        let _outcome = self.tick_core(batcher, is_private);
    }

    pub(super) fn tick_studio(&mut self, studio: &mut StudioData, is_private: bool) {
        self.cursor_writer.poll();
        if is_private {
            self.disconnect_studio(studio);
            return;
        }
        let outcome = self.tick_core(&mut studio.dot_batches, false);
        if !outcome.unsent_seqs.is_empty() {
            studio.set_utterances_dot_state(&outcome.unsent_seqs, UtteranceDotState::Unsent);
        }
        if !outcome.queued_seqs.is_empty() {
            studio.set_utterances_dot_state(&outcome.queued_seqs, UtteranceDotState::Queued);
        }
        if !outcome.in_flight_seqs.is_empty() {
            studio.set_utterances_dot_state(&outcome.in_flight_seqs, UtteranceDotState::InFlight);
        }
        if outcome.start_tracking_after_drop {
            studio.set_dot_tracking_after_drop(true);
        }
        for ack in outcome.acks {
            let by_file = studio.record_dot_delivered(&ack.utterance_seqs);
            let acknowledged_at = ack
                .acknowledged_at
                .to_rfc3339_opts(SecondsFormat::Millis, true);
            let state = excerpt_state_wire_label(ack.state).to_owned();
            for (detailed_path, file_seqs) in by_file {
                if let Some(&through_utterance_seq) = file_seqs.iter().max() {
                    self.cursor_writer.enqueue(
                        detailed_path,
                        StudioTranscriptEvent::DotDelivery {
                            acknowledged_at: acknowledged_at.clone(),
                            session_id: ack.session_id.clone(),
                            batch_id: ack.batch_id.clone(),
                            batch_sequence: ack.batch_sequence,
                            utterance_seqs: file_seqs,
                            through_utterance_seq,
                            state: state.clone(),
                        },
                    );
                }
            }
        }
    }

    fn tick_core(&mut self, batcher: &mut TranscriptBatcher, is_private: bool) -> DotTickOutcome {
        let mut outcome = DotTickOutcome::default();
        if is_private {
            self.stop(batcher);
            self.clear_connection_state();
            return outcome;
        }
        self.poll_connection(batcher, &mut outcome);
        if self.ready() {
            self.manual.poll();
        } else {
            self.manual.reset();
        }
        self.poll_wake_test();
        if self.session.is_none() {
            return outcome;
        }
        // Clock discontinuity tears down the session immediately so DotDelivery and
        // TranscriptBatcher never disagree about whether sharing is armed.
        if batcher.disarm_reason() == Some(DisarmReason::ClockDiscontinuity) {
            if self.is_armed() && !batcher.popup_only() {
                outcome.start_tracking_after_drop = true;
            }
            outcome
                .unsent_seqs
                .extend(std::mem::take(&mut self.pending_utterance_seqs));
            outcome
                .unsent_seqs
                .extend(batcher.cancel_returning_utterances());
            outcome
                .unsent_seqs
                .extend(self.replay_backlog.drain(..).map(|item| item.utterance_seq));
            self.clear_session_state();
            self.disarm_notice = Some(DisarmReason::ClockDiscontinuity);
            return outcome;
        }
        self.drain_replay_backlog(batcher, &mut outcome);
        batcher.tick(Instant::now());
        self.poll_session_replies(batcher, &mut outcome);
        self.drain_replay_backlog(batcher, &mut outcome);
        self.dispatch_next_batch(batcher, &mut outcome);
        // Reconcile non-clock auto-disarm (such as sequence exhaustion) or completed
        // replay-only sessions once every queued batch has finished draining.
        if !batcher.is_armed()
            && self.delivery_phase != DeliveryPhase::Sending
            && self.pending_submit.is_none()
            && batcher.unsent_batches() == 0
            && self.replay_backlog.is_empty()
        {
            let reason = batcher.disarm_reason();
            if reason == Some(DisarmReason::SequenceExhausted)
                && self.is_armed()
                && !batcher.popup_only()
            {
                outcome.start_tracking_after_drop = true;
            }
            self.clear_session_state();
            if reason.is_some() {
                self.disarm_notice = reason;
            }
        }
        outcome
    }

    fn poll_wake_test(&mut self) {
        let Some(rx) = &self.wake_test else {
            return;
        };
        match rx.try_recv() {
            Ok(Some(id)) => {
                self.wake_result = Some(match self.connected.as_ref().map(|c| c.status.wake) {
                    Some(WakeState::AwaitingApproval) => {
                        "Wake accepted · Receipt still required".into()
                    }
                    Some(WakeState::PushReady) => {
                        "Test accepted · Check your private Dot chat".into()
                    }
                    _ => format!("Wake accepted · {id}"),
                });
                self.wake_test = None;
            }
            Ok(None) | Err(TryRecvError::Disconnected) => {
                self.wake_result = Some("Test unconfirmed · Check Dot or send another test".into());
                self.wake_test = None;
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn dispatch_next_batch(
        &mut self,
        batcher: &mut TranscriptBatcher,
        outcome: &mut DotTickOutcome,
    ) {
        if let Some(session) = &self.session
            && self.delivery_phase == DeliveryPhase::Idle
            && let Some(batch) = batcher.due(Instant::now())
        {
            let includes_ipa = batch.text.contains("\nIPA: ")
                || batch.text.lines().any(|line| {
                    let trimmed = line.trim();
                    trimmed.len() >= 2 && trimmed.starts_with('/') && trimmed.ends_with('/')
                });
            let text_bytes = batch.text.len();
            let request = SubmitExcerpt {
                batch_id: Uuid::new_v4().to_string(),
                session_id: session.id.clone(),
                sequence: batch.sequence,
                text: batch.text,
            };
            let sent = session
                .tx
                .try_send(Request::Submit(request.clone()))
                .is_ok();
            tracing::debug!(
                session_id = %request.session_id,
                batch_id = %request.batch_id,
                sequence = request.sequence,
                utterance_seqs = ?batch.utterance_seqs,
                text_bytes,
                includes_ipa,
                sent,
                "Dispatched Dot transcript batch"
            );
            self.delivery_phase = if sent {
                DeliveryPhase::Sending
            } else {
                DeliveryPhase::Failed
            };
            outcome
                .in_flight_seqs
                .extend_from_slice(&batch.utterance_seqs);
            self.pending_utterance_seqs = batch.utterance_seqs;
            self.pending_submit = Some(request);
        }
    }

    fn drain_replay_backlog(
        &mut self,
        batcher: &mut TranscriptBatcher,
        outcome: &mut DotTickOutcome,
    ) {
        while let Some(front) = self.replay_backlog.front() {
            if !batcher.enqueue_replay_utterance(front) {
                break;
            }
            if let Some(item) = self.replay_backlog.pop_front() {
                outcome.queued_seqs.push(item.utterance_seq);
            }
        }
    }

    fn poll_session_replies(&mut self, batcher: &TranscriptBatcher, outcome: &mut DotTickOutcome) {
        let Some(session) = &self.session else {
            return;
        };
        loop {
            match session.rx.try_recv() {
                Ok(Reply::Submit(Some(Receipt::Accepted(state)))) => {
                    self.delivery_phase = DeliveryPhase::Idle;
                    self.status_phase = StatusCheckPhase::Idle;
                    self.last_state = Some(state);
                    let submitted = self.pending_submit.take();
                    let submitted_seqs = std::mem::take(&mut self.pending_utterance_seqs);
                    self.last_batch_id = submitted.as_ref().map(|batch| batch.batch_id.clone());
                    if state == ExcerptState::DeliveryFailed {
                        outcome.unsent_seqs.extend(submitted_seqs);
                    } else if let Some(submitted) = submitted {
                        let completed: Vec<u64> = submitted_seqs
                            .into_iter()
                            .filter(|&seq| !batcher.contains_utterance(seq))
                            .collect();
                        if !completed.is_empty() {
                            outcome.acks.push(DotBatchAck {
                                acknowledged_at: Utc::now(),
                                session_id: submitted.session_id,
                                batch_id: submitted.batch_id,
                                batch_sequence: submitted.sequence,
                                utterance_seqs: completed,
                                state,
                            });
                        }
                    }
                }
                Ok(Reply::Submit(Some(Receipt::Rejected(_)) | None)) => {
                    self.delivery_phase = DeliveryPhase::Failed;
                }
                Ok(Reply::Status(Some(Receipt::Accepted(state)))) => {
                    self.status_phase = StatusCheckPhase::Idle;
                    self.last_state = Some(state);
                }
                Ok(Reply::Status(Some(Receipt::Rejected(_)) | None)) => {
                    // Status lookup failures never wedge queued batch delivery.
                    self.status_phase = StatusCheckPhase::Failed;
                }
                Err(TryRecvError::Disconnected) => {
                    if self.delivery_phase == DeliveryPhase::Sending {
                        self.delivery_phase = DeliveryPhase::Failed;
                    }
                    if self.status_phase == StatusCheckPhase::Checking {
                        self.status_phase = StatusCheckPhase::Failed;
                    }
                    break;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
    }

    pub(super) fn retry_pending(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        let Some(item) = &self.pending_submit else {
            return;
        };
        if self.delivery_phase == DeliveryPhase::Sending {
            return;
        }
        self.delivery_phase = if session.tx.try_send(Request::Submit(item.clone())).is_ok() {
            DeliveryPhase::Sending
        } else {
            DeliveryPhase::Failed
        };
    }

    pub(super) fn request_latest_status(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        let Some(batch_id) = &self.last_batch_id else {
            return;
        };
        if self.status_phase == StatusCheckPhase::Checking {
            return;
        }
        self.status_phase = if session
            .tx
            .try_send(Request::Status(batch_id.clone()))
            .is_ok()
        {
            StatusCheckPhase::Checking
        } else {
            StatusCheckPhase::Failed
        };
    }

    pub(super) fn ready(&self) -> bool {
        self.connected.as_ref().is_some_and(BridgeConfig::ready)
    }

    pub(super) fn arming(&self) -> bool {
        self.is_armed()
            && self
                .session
                .as_ref()
                .is_some_and(|session| Instant::now() < session.ready_at)
    }

    #[cfg(test)]
    pub(super) fn popup_request(&mut self, batcher: &mut TranscriptBatcher, enable: bool) {
        if !enable {
            self.stop(batcher);
        } else if self.ready() && !self.is_armed() {
            self.arm(batcher);
            if self.is_armed() {
                batcher.restrict_to_popup();
            }
        }
    }

    pub(super) fn popup_request_studio(&mut self, studio: &mut StudioData, enable: bool) {
        if !enable {
            self.stop_studio(studio);
        } else if self.ready() && !self.is_armed() {
            self.arm_studio(studio);
            if self.is_armed() {
                studio.dot_batches.restrict_to_popup();
            }
        }
    }

    /// Explicitly replay all unsent/missed microphone utterances to Dot without
    /// silently enabling ongoing automatic capture when not already armed.
    pub(super) fn replay_unsent(&mut self, studio: &mut StudioData) {
        if studio.is_private() || !self.ready() {
            return;
        }
        let unsent = studio.collect_unsent_dot_utterances();
        if unsent.is_empty() {
            return;
        }
        if self.session.is_none() {
            let Some(config) = self.connected.as_ref().filter(|config| config.ready()) else {
                return;
            };
            let Some(session) = Session::start(config.clone(), Instant::now()) else {
                return;
            };
            self.clear_session_state();
            self.replay_only = true;
            self.last_state = None;
            self.disarm_notice = None;
            self.manual.reset();
            self.session = Some(session);
        }
        for item in unsent {
            if !self
                .replay_backlog
                .iter()
                .any(|existing| existing.utterance_seq == item.utterance_seq)
            {
                self.replay_backlog.push_back(item);
            }
        }
        let mut outcome = DotTickOutcome::default();
        self.drain_replay_backlog(&mut studio.dot_batches, &mut outcome);
        if !outcome.queued_seqs.is_empty() {
            studio.set_utterances_dot_state(&outcome.queued_seqs, UtteranceDotState::Queued);
        }
        if !self.is_armed() {
            studio.set_dot_tracking_after_drop(false);
        }
    }

    /// Flush the background durable cursor writer cleanly on shutdown.
    pub(super) fn flush_cursor_writer(&mut self) {
        self.cursor_writer.flush_and_stop();
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        snapshot: &DotBatcherSnapshot,
        is_private: bool,
        options: &mut DeliveryOptions,
        latest: impl FnOnce(chrono::DateTime<Utc>) -> Option<(String, String)>,
    ) -> Option<DotUiAction> {
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            action = self.controls(ui, snapshot, is_private);
            ui.menu_button("Dictation settings", |ui| {
                ui.checkbox(&mut options.paste_on_close, "Paste on close");
                ui.separator();
                ui.strong("Text to send to Dot");
                for mode in TranscriptTextMode::ALL {
                    let tooltip = match mode {
                        TranscriptTextMode::Words => "Send spoken English words only.",
                        TranscriptTextMode::WordsAndIpa => {
                            "Include IPA from the same microphone window when it fits. Choose Words + Phonemes for recognition."
                        }
                        TranscriptTextMode::IpaOnly => {
                            "Send IPA phonemes only (/{ipa}/), omitting English words. Choose Words + Phonemes or Phonemes for recognition."
                        }
                    };
                    ui.radio_value(&mut options.text_mode, mode, mode.studio_label())
                        .on_hover_text(tooltip);
                }
                ui.weak("Changes apply immediately to subsequent utterances without altering already-queued messages.");
                ui.separator();
                ui.strong("When Send messages to Dot is on");
                ui.radio_value(&mut options.continuous, false, "Send on popup close");
                ui.radio_value(&mut options.continuous, true, "Send continuously");
                ui.label(
                    "Choose continuous before arming in Studio to include speech outside the popup. Switching back to popup-only discards unsent words.",
                );
                ui.separator();
                for (label, value, limit) in [
                    ("Pause before sending", &mut options.quiet_secs, 120),
                    ("Maximum wait", &mut options.maximum_secs, 300),
                    ("Minimum send interval", &mut options.minimum_gap_secs, 120),
                ] {
                    ui.horizontal(|ui| {
                        ui.add(DragValue::new(value).range(1..=limit).suffix(" s"));
                        ui.label(label);
                    });
                }
                *options = options.normalized();
                ui.label("× discards unsent popup text. Sent messages cannot be recalled.");
            });
        });
        if !is_private
            && action.is_none()
            && let (Some(monitor), Some(config)) = (&self.monitor, &self.connected)
        {
            match config.status.wake {
                WakeState::AwaitingApproval => {
                    self.receipt
                        .show(ui, &monitor.verify, self.wake_test.is_some());
                }
                WakeState::WaitingForSubscription => {
                    ui.label("Keep this connection open and ask Dot to resume the existing private voice listener.");
                }
                _ => {}
            }
        }
        if !is_private
            && action.is_none()
            && !self.is_armed()
            && let Some(config) = self.connected.as_ref().filter(|config| config.ready())
        {
            self.manual.show(ui, config, *options, latest);
        } else {
            self.manual.reset();
        }
        action
    }

    fn controls(
        &mut self,
        ui: &mut Ui,
        snapshot: &DotBatcherSnapshot,
        is_private: bool,
    ) -> Option<DotUiAction> {
        if is_private {
            ui.label("Dot sharing is off in Private mode");
            return None;
        }
        let action = self.connection_controls(ui);
        if action.is_some() {
            return action;
        }
        let arm_action = self.arm_checkbox(ui);
        let replay_action = self.status_labels(ui, snapshot);
        arm_action.or(replay_action)
    }

    fn connection_controls(&mut self, ui: &mut Ui) -> Option<DotUiAction> {
        if self.monitor.is_some() {
            if ui.button("Disconnect").clicked() {
                return Some(DotUiAction::Disconnect);
            }
            if let Some(config) = self.connected.as_ref().filter(|config| {
                matches!(
                    config.status.wake,
                    WakeState::Ready | WakeState::PushReady | WakeState::AwaitingApproval
                )
            }) {
                let button = ui
                    .add_enabled(
                        self.wake_test.is_none() && !self.receipt.busy(),
                        eframe::egui::Button::new("Send test wake"),
                    )
                    .on_hover_text("Send a generated routing test only. No microphone text.");
                if button.clicked() {
                    self.receipt.reset();
                    self.wake_test = start_wake_test(config.clone());
                    self.wake_result = self
                        .wake_test
                        .is_none()
                        .then(|| "Couldn’t start the test. Try again.".to_owned());
                }
            }
        } else if ui
            .button("Connect to Dot")
            .on_hover_text("Start or reuse Teamy Broker and Teamy Codex. Sharing stays off.")
            .clicked()
        {
            self.problem = None;
            self.disarm_notice = None;
            self.monitor = start_monitor();
            if self.monitor.is_none() {
                self.problem = Some(ConnectError::Relay(RelayState::Unreachable));
            }
        }
        None
    }

    pub(super) fn arm_checkbox(&self, ui: &mut Ui) -> Option<DotUiAction> {
        let mut enabled = self.is_armed();
        if ui
            .add_enabled(
                self.ready() || enabled,
                Checkbox::new(&mut enabled, "Send messages to Dot"),
            )
            .on_hover_text(
                "Share new finalized microphone words with Dot. Turn off to stop and discard unsent text.",
            )
            .on_disabled_hover_text("Connect and verify the private Dot destination first.")
            .changed()
        {
            return Some(if enabled {
                DotUiAction::Arm
            } else {
                DotUiAction::Stop
            });
        }
        None
    }

    fn status_labels(&mut self, ui: &mut Ui, snapshot: &DotBatcherSnapshot) -> Option<DotUiAction> {
        let mut replay_action = None;
        if self.monitor.is_some() {
            if self.ready() && self.receipt.verified_here() {
                ui.label("Receipt verified · Dot ready");
            } else {
                ui.label(connection_status_text(self.connected.as_ref()));
            }
            if self.wake_test.is_some() {
                ui.label("Testing wake…");
            } else if let Some(result) = &self.wake_result {
                ui.label(result);
            }
        } else if let Some(problem) = &self.problem {
            ui.label(connection_problem_text(problem));
        }

        if snapshot.cursor.is_visible(self.is_armed()) {
            ui.label(snapshot.cursor.summary_text())
                .on_hover_text(snapshot.cursor.detail_tooltip());
        }
        if snapshot.cursor.has_unsent() {
            let replay_button = ui
                .add_enabled(
                    self.ready(),
                    eframe::egui::Button::new("Replay unsent to Dot"),
                )
                .on_hover_text("Send missed/unsent microphone utterances to Dot in order")
                .on_disabled_hover_text("Reconnect and verify Dot to replay unsent utterances");
            if replay_button.clicked() {
                replay_action = Some(DotUiAction::ReplayUnsent);
            }
        }
        if let Some(error) = self.cursor_writer.last_error() {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }

        let Some(session) = &self.session else {
            if let Some(reason) = self.disarm_notice.or(snapshot.disarm_reason) {
                ui.label(disarm_reason_text(reason));
            }
            return replay_action;
        };

        match self.delivery_phase {
            DeliveryPhase::Sending => {
                ui.label(if self.replay_only {
                    "Replaying unsent…"
                } else {
                    "Sending…"
                });
            }
            DeliveryPhase::Failed => {
                ui.label("Not confirmed sent");
                if ui.button("Retry").clicked() {
                    self.retry_pending();
                }
            }
            DeliveryPhase::Idle => {
                if let Some(state) = self.last_state {
                    ui.label(excerpt_state_text(state));
                } else if self.replay_only {
                    ui.label("Replaying unsent utterances to Dot");
                } else if Instant::now() < session.ready_at {
                    ui.label("Arming… Wait to speak.");
                } else {
                    ui.label("Sharing finalized microphone speech");
                }
            }
        }

        if self.last_batch_id.is_some() && self.delivery_phase != DeliveryPhase::Failed {
            match self.status_phase {
                StatusCheckPhase::Checking => {
                    ui.label("Checking status…");
                }
                StatusCheckPhase::Idle | StatusCheckPhase::Failed => {
                    if ui.button("Check latest status").clicked() {
                        self.request_latest_status();
                    }
                    if self.status_phase == StatusCheckPhase::Failed {
                        ui.label("Status unavailable");
                    }
                }
            }
        }

        if !self.replay_only {
            if snapshot.popup_only {
                ui.label("Popup only").on_hover_text(
                    "To include speech outside the popup, turn sharing off, choose continuous delivery, then enable sharing here in Studio.",
                );
            } else {
                ui.label("Includes speech outside the popup");
            }
        }
        if snapshot.queue_full {
            ui.label("Unsent queue full — delivery stalled")
                .on_hover_text(format!(
                    "{} unsent batches queued. Retry delivery or turn sharing off to discard queued text.",
                    snapshot.unsent_batches
                ));
        }
        replay_action
    }

    fn arm(&mut self, batcher: &mut TranscriptBatcher) {
        let Some(config) = self.connected.as_ref().filter(|config| config.ready()) else {
            return;
        };
        let armed_at = Instant::now();
        let wall = Utc::now().timestamp_micros();
        // Validate batcher eligibility before spawning the delivery worker thread.
        if !batcher.arm(armed_at, wall) {
            return;
        }
        let Some(session) = Session::start(config.clone(), armed_at) else {
            batcher.cancel();
            return;
        };
        self.clear_session_state();
        self.last_state = None;
        self.disarm_notice = None;
        self.manual.reset();
        self.session = Some(session);
    }

    fn arm_studio(&mut self, studio: &mut StudioData) {
        if self.session.is_some() && self.replay_only {
            let armed_at = Instant::now();
            let wall = Utc::now().timestamp_micros();
            if studio.dot_batches.arm_preserving_replay(armed_at, wall) {
                self.replay_only = false;
                if let Some(session) = &mut self.session {
                    session.ready_at = armed_at + ARM_GUARD;
                }
                studio.set_dot_tracking_after_drop(false);
            }
            return;
        }
        self.arm(&mut studio.dot_batches);
        if self.is_armed() {
            studio.set_dot_tracking_after_drop(false);
        }
    }
}

const fn excerpt_state_wire_label(state: ExcerptState) -> &'static str {
    match state {
        ExcerptState::Queued => "queued",
        ExcerptState::Delivered => "delivered",
        ExcerptState::Fetched => "fetched",
        ExcerptState::DeliveryFailed => "delivery_failed",
    }
}

const fn connection_status_text(connected: Option<&BridgeConfig>) -> &'static str {
    match connected {
        None => "Connecting to Teamy Codex…",
        Some(config) if config.ready() => "Dot ready · Saved destination verified",
        Some(config) => match config.status.wake {
            WakeState::Disabled => "Connected locally · Wake off",
            WakeState::Starting => "Starting Dot connection · Check Teamy Broker",
            WakeState::WaitingForSubscription => "Waiting for Dot listener",
            WakeState::Ready => "Connected · Voice sharing unavailable",
            WakeState::PushReady => "Checking Dot readiness…",
            WakeState::AwaitingApproval => "Verify your private Dot chat",
            WakeState::Unavailable => "Dot connection unavailable · Reconnect to retry",
        },
    }
}

fn connection_problem_text(problem: &ConnectError) -> Cow<'static, str> {
    match problem {
        ConnectError::Relay(RelayState::NotConfigured) => {
            Cow::Borrowed("Run teamy-codex dot-jobs config set first.")
        }
        ConnectError::Relay(RelayState::Incompatible) => {
            Cow::Borrowed("Version or identity mismatch. Check both installations.")
        }
        ConnectError::Relay(RelayState::PairingRejected) => {
            Cow::Borrowed("Local pairing rejected. Reconnect as the same user.")
        }
        ConnectError::Relay(_) => Cow::Borrowed("Could not reach Teamy Codex. Reconnect to retry."),
        ConnectError::BrokerStart(detail) => {
            Cow::Owned(format!("Could not start Teamy Broker: {detail}"))
        }
    }
}

const fn excerpt_state_text(state: ExcerptState) -> &'static str {
    match state {
        ExcerptState::Queued => "Queued locally",
        ExcerptState::Delivered => "Message accepted by Dot",
        ExcerptState::Fetched => "Dot fetched excerpt",
        ExcerptState::DeliveryFailed => "Event delivery failed",
    }
}

const fn disarm_reason_text(reason: DisarmReason) -> &'static str {
    match reason {
        DisarmReason::ClockDiscontinuity => {
            "Sharing stopped after a system clock jump. Re-enable to continue."
        }
        DisarmReason::SequenceExhausted => {
            "Session limit reached. Re-enable to start a new session."
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::collections::HashSet;
    use teamy_dot_bridge_protocol::RelayStatus;
    use teamy_dot_bridge_protocol::managed::Endpoint;

    pub(super) fn fixture(state: RelayState) -> BridgeConfig {
        BridgeConfig {
            endpoint: Endpoint::new(Uuid::new_v4()),
            status: {
                let mut status = RelayStatus::new(state, Some(std::process::id()));
                if state == RelayState::DeliveryReady {
                    status.wake = WakeState::PushReady;
                }
                status
            },
        }
    }

    pub(super) fn test_monitor() -> (mpsc::Sender<Result<MonitorUpdate, ConnectError>>, Monitor) {
        let (tx, rx) = mpsc::channel();
        (
            tx,
            Monitor {
                rx,
                verify: tokio_mpsc::channel(1).0,
                stop: Arc::new(AtomicBool::new(false)),
                stop_notify: Arc::new(Notify::new()),
            },
        )
    }

    pub(super) struct MockSessionHarness {
        requests: tokio_mpsc::Receiver<Request>,
        replies: mpsc::Sender<Reply>,
    }

    pub(super) fn arm_mock_session_for_ui_test(
        delivery: &mut DotDelivery,
        batcher: &mut TranscriptBatcher,
        armed_at: Instant,
        wall_micros: i64,
    ) -> MockSessionHarness {
        arm_mock_session(delivery, batcher, armed_at, wall_micros)
    }

    fn arm_mock_session(
        delivery: &mut DotDelivery,
        batcher: &mut TranscriptBatcher,
        armed_at: Instant,
        wall_micros: i64,
    ) -> MockSessionHarness {
        assert!(batcher.arm(armed_at, wall_micros));
        let (tx, requests) = tokio_mpsc::channel(8);
        let (replies, rx) = mpsc::channel();
        delivery.connected = Some(fixture(RelayState::DeliveryReady));
        delivery.clear_session_state();
        delivery.last_state = None;
        delivery.disarm_notice = None;
        delivery.session = Some(Session {
            ready_at: armed_at + ARM_GUARD,
            id: Uuid::new_v4().to_string(),
            tx,
            rx,
            stop: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new(Notify::new()),
        });
        MockSessionHarness { requests, replies }
    }

    // Run only by explicit request with this test binary next to the installed
    // relay. There is no recorder, file input, or caller-provided message.
    #[cfg(windows)]
    #[test]
    #[ignore = "sends one generated synthetic dictation to the verified private Dot recipient"]
    fn synthetic_popup_to_verified_dot() {
        let runtime = RuntimeBuilder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let paired = runtime
            .block_on(dot_bridge::inspect())
            .expect("installed relay");
        assert_eq!(paired.status.state, RelayState::DeliveryReady);
        assert_eq!(paired.status.wake, WakeState::PushReady);
        let mut delivery = DotDelivery {
            connected: Some(BridgeConfig {
                endpoint: paired.endpoint,
                status: paired.status,
            }),
            ..Default::default()
        };
        let mut batcher = TranscriptBatcher::default();
        batcher.configure(DeliveryOptions::default());
        delivery.tick(&mut batcher, false);
        assert!(delivery.ready() && !delivery.is_armed());
        batcher.open_popup(Utc::now().timestamp_micros());
        delivery.popup_request(&mut batcher, true);
        assert!(delivery.is_armed());
        std::thread::sleep(ARM_GUARD + Duration::from_millis(200));
        let marker = Uuid::new_v4();
        let sentence = format!(
            "Synthetic dictation test. The violet kite landed in the garden. Reference {marker}."
        );
        let wall = Utc::now().timestamp_micros();
        assert!(batcher.captured_microphone_words(
            Instant::now(),
            wall,
            Some(wall - 100_000),
            100,
            &sentence,
        ));
        delivery.tick(&mut batcher, false);
        assert!(
            delivery.pending_submit.is_none() && delivery.delivery_phase == DeliveryPhase::Idle
        );
        let _discarded = batcher.finish_popup(true);
        let deadline = Instant::now() + Duration::from_secs(50);
        loop {
            delivery.tick(&mut batcher, false);
            assert!(delivery.delivery_phase != DeliveryPhase::Failed && Instant::now() < deadline);
            if delivery.last_state.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(delivery.last_state, Some(ExcerptState::Delivered));
        assert!(delivery.pending_submit.is_none());
        assert!(delivery.last_batch_id.is_some());
        assert!(batcher.next_batch().is_none());
        delivery.disconnect(&mut batcher);
        assert!(!delivery.is_armed());
        tracing::info!(%marker, "Synthetic fixture reference");
    }

    #[test]
    fn wake_ready_still_requires_transcript_authorization_and_never_sends_a_test() {
        let mut delivery = DotDelivery::default();
        let mut batcher = TranscriptBatcher::default();
        let mut config = fixture(RelayState::Paired);
        config.status.wake = WakeState::Ready;
        delivery.connected = Some(config);
        delivery.tick(&mut batcher, false);
        delivery.arm(&mut batcher);
        assert!(!delivery.is_armed() && delivery.wake_test.is_none());
        assert!(batcher.next_batch().is_none());
    }

    #[test]
    fn pairing_only_never_arms_even_if_arm_is_requested() {
        let mut delivery = DotDelivery::default();
        let mut batcher = TranscriptBatcher::default();
        let (tx, monitor) = test_monitor();
        delivery.monitor = Some(monitor);
        tx.send(Ok(MonitorUpdate {
            config: fixture(RelayState::Paired),
            verification: None,
        }))
        .unwrap();
        delivery.tick(&mut batcher, false);
        assert!(delivery.connected.is_some());
        assert!(!delivery.is_armed());
        delivery.arm(&mut batcher);
        assert!(!delivery.is_armed());
        assert!(batcher.next_batch().is_none() && delivery.pending_submit.is_none());
        delivery.disconnect(&mut batcher);
        assert!(delivery.connected.is_none());
        let _closed = tx
            .send(Ok(MonitorUpdate {
                config: fixture(RelayState::DeliveryReady),
                verification: None,
            }))
            .unwrap_err();
    }

    #[test]
    fn delivery_requires_separate_arm_and_loses_consent_on_disconnect_or_private() {
        for private in [false, true] {
            let mut delivery = DotDelivery::default();
            let mut batcher = TranscriptBatcher::default();
            let (tx, monitor) = test_monitor();
            delivery.monitor = Some(monitor);
            tx.send(Ok(MonitorUpdate {
                config: fixture(RelayState::DeliveryReady),
                verification: None,
            }))
            .unwrap();
            delivery.tick(&mut batcher, false);
            assert!(!delivery.is_armed() && delivery.pending_submit.is_none());
            delivery.arm(&mut batcher);
            assert!(delivery.is_armed());
            if !private {
                tx.send(Err(ConnectError::Relay(RelayState::Unreachable)))
                    .unwrap();
            }
            delivery.tick(&mut batcher, private);
            assert!(!delivery.is_armed());
            assert!(delivery.monitor.is_none() && delivery.connected.is_none());
            assert!(batcher.next_batch().is_none() && delivery.pending_submit.is_none());
        }
    }

    #[test]
    fn single_opt_in_delivers_twenty_five_messages_with_monotonic_sequences() {
        let mut delivery = DotDelivery::default();
        let mut batcher = TranscriptBatcher::default();
        let now = Instant::now();
        let armed_at = now.checked_sub(Duration::from_secs(600)).unwrap_or(now);
        let armed_wall = 1_000_000_i64;
        let mut harness = arm_mock_session(&mut delivery, &mut batcher, armed_at, armed_wall);
        let session_id = delivery.session.as_ref().unwrap().id.clone();

        let mut seen_batch_ids = HashSet::new();
        for expected_seq in 1..=25_u32 {
            let wall = armed_wall
                + i64::try_from(
                    Instant::now()
                        .saturating_duration_since(armed_at)
                        .as_micros(),
                )
                .unwrap();
            let text = format!("continuous message {expected_seq}");
            assert!(batcher.captured_microphone_words(
                Instant::now(),
                wall,
                Some(wall - 200_000),
                150,
                &text,
            ));
            batcher.flush();
            delivery.tick(&mut batcher, false);
            let Request::Submit(submitted) = harness.requests.try_recv().unwrap() else {
                panic!("expected Submit request");
            };
            assert_eq!(submitted.session_id, session_id);
            assert_eq!(submitted.sequence, expected_seq);
            assert_eq!(submitted.text, text);
            assert!(seen_batch_ids.insert(submitted.batch_id.clone()));

            harness
                .replies
                .send(Reply::Submit(Some(Receipt::Accepted(
                    ExcerptState::Delivered,
                ))))
                .unwrap();
            delivery.tick(&mut batcher, false);
            assert_eq!(delivery.delivery_phase, DeliveryPhase::Idle);
            assert!(delivery.pending_submit.is_none());
            assert_eq!(delivery.last_state, Some(ExcerptState::Delivered));
            assert_eq!(
                delivery.last_batch_id.as_deref(),
                Some(submitted.batch_id.as_str())
            );
            assert!(delivery.is_armed());
        }
    }

    #[test]
    fn failed_status_check_does_not_wedge_subsequent_batch_delivery() {
        let mut delivery = DotDelivery::default();
        let mut batcher = TranscriptBatcher::default();
        let now = Instant::now();
        let armed_at = now.checked_sub(Duration::from_secs(60)).unwrap_or(now);
        let armed_wall = 1_000_000_i64;
        let mut harness = arm_mock_session(&mut delivery, &mut batcher, armed_at, armed_wall);

        // Deliver batch 1 cleanly.
        let wall = armed_wall
            + i64::try_from(
                Instant::now()
                    .saturating_duration_since(armed_at)
                    .as_micros(),
            )
            .unwrap();
        assert!(batcher.captured_microphone_words(
            Instant::now(),
            wall,
            Some(wall - 200_000),
            150,
            "first message",
        ));
        batcher.flush();
        delivery.tick(&mut batcher, false);
        let Request::Submit(first) = harness.requests.try_recv().unwrap() else {
            panic!("expected Submit request");
        };
        harness
            .replies
            .send(Reply::Submit(Some(Receipt::Accepted(
                ExcerptState::Delivered,
            ))))
            .unwrap();
        delivery.tick(&mut batcher, false);

        // Request latest status and simulate a status lookup failure.
        delivery.request_latest_status();
        assert_eq!(delivery.status_phase, StatusCheckPhase::Checking);
        let Request::Status(checked_id) = harness.requests.try_recv().unwrap() else {
            panic!("expected Status request");
        };
        assert_eq!(checked_id, first.batch_id);
        harness.replies.send(Reply::Status(None)).unwrap();
        delivery.tick(&mut batcher, false);
        assert_eq!(delivery.status_phase, StatusCheckPhase::Failed);
        assert_eq!(delivery.delivery_phase, DeliveryPhase::Idle);

        // Batch 2 must still dispatch and succeed without needing manual Retry.
        let wall = armed_wall
            + i64::try_from(
                Instant::now()
                    .saturating_duration_since(armed_at)
                    .as_micros(),
            )
            .unwrap();
        assert!(batcher.captured_microphone_words(
            Instant::now(),
            wall,
            Some(wall - 200_000),
            150,
            "second message",
        ));
        batcher.flush();
        delivery.tick(&mut batcher, false);
        let Request::Submit(second) = harness.requests.try_recv().unwrap() else {
            panic!("expected second Submit request");
        };
        assert_eq!(second.sequence, 2);
        assert_eq!(second.text, "second message");
        harness
            .replies
            .send(Reply::Submit(Some(Receipt::Accepted(
                ExcerptState::Delivered,
            ))))
            .unwrap();
        delivery.tick(&mut batcher, false);
        assert_eq!(delivery.status_phase, StatusCheckPhase::Idle);
        assert_eq!(delivery.delivery_phase, DeliveryPhase::Idle);
        assert_eq!(delivery.last_state, Some(ExcerptState::Delivered));
    }

    #[test]
    fn failed_submit_retries_with_identical_batch_id_and_sequence() {
        let mut delivery = DotDelivery::default();
        let mut batcher = TranscriptBatcher::default();
        let now = Instant::now();
        let armed_at = now.checked_sub(Duration::from_secs(60)).unwrap_or(now);
        let armed_wall = 1_000_000_i64;
        let mut harness = arm_mock_session(&mut delivery, &mut batcher, armed_at, armed_wall);

        let wall = armed_wall
            + i64::try_from(
                Instant::now()
                    .saturating_duration_since(armed_at)
                    .as_micros(),
            )
            .unwrap();
        batcher.configure(DeliveryOptions {
            continuous: true,
            text_mode: TranscriptTextMode::WordsAndIpa,
            ..Default::default()
        });
        assert!(batcher.captured_microphone_window(
            Instant::now(),
            wall,
            Some(wall - 200_000),
            150,
            ("retry me", "ɹiː"),
        ));
        batcher.flush();
        delivery.tick(&mut batcher, false);
        let Request::Submit(attempt_one) = harness.requests.try_recv().unwrap() else {
            panic!("expected Submit request");
        };
        harness.replies.send(Reply::Submit(None)).unwrap();
        delivery.tick(&mut batcher, false);
        assert_eq!(delivery.delivery_phase, DeliveryPhase::Failed);

        delivery.retry_pending();
        assert_eq!(delivery.delivery_phase, DeliveryPhase::Sending);
        let Request::Submit(attempt_two) = harness.requests.try_recv().unwrap() else {
            panic!("expected retry Submit request");
        };
        assert_eq!(attempt_one.batch_id, attempt_two.batch_id);
        assert_eq!(attempt_one.sequence, attempt_two.sequence);
        assert_eq!(attempt_one.text, "retry me\nIPA: ɹiː");
        assert_eq!(attempt_one.session_id, attempt_two.session_id);
        assert_eq!(attempt_one.text, attempt_two.text);

        harness
            .replies
            .send(Reply::Submit(Some(Receipt::Accepted(
                ExcerptState::Delivered,
            ))))
            .unwrap();
        delivery.tick(&mut batcher, false);
        assert_eq!(delivery.delivery_phase, DeliveryPhase::Idle);
        assert!(delivery.pending_submit.is_none());
    }

    #[test]
    fn clock_discontinuity_disarms_delivery_without_split_brain() {
        let mut delivery = DotDelivery::default();
        let mut batcher = TranscriptBatcher::default();
        let now = Instant::now();
        let _harness = arm_mock_session(&mut delivery, &mut batcher, now, 1_000_000);
        assert!(delivery.is_armed());
        assert!(batcher.is_armed());

        // Trigger a 25-second wall-clock discontinuity in the batcher.
        assert!(!batcher.captured_microphone_words(
            now + Duration::from_secs(5),
            31_000_000,
            Some(25_000_000),
            100,
            "after jump",
        ));
        assert!(!batcher.is_armed());
        delivery.tick(&mut batcher, false);
        assert!(!delivery.is_armed());
        assert_eq!(
            delivery.disarm_notice,
            Some(DisarmReason::ClockDiscontinuity)
        );
    }

    fn log_field<'a>(record: &'a teamy_tracing::capture::LogRecord, key: &str) -> Option<&'a str> {
        use teamy_tracing::capture::LogValue;
        record
            .fields
            .iter()
            .find(|(name, _)| name.as_str() == key)
            .and_then(|(_, value)| match value {
                LogValue::Text(text) => Some(text.as_str()),
                LogValue::Report(_) => None,
            })
    }

    fn capture_and_flush(
        batcher: &mut TranscriptBatcher,
        armed_at: Instant,
        armed_wall: i64,
        words: &str,
        ipa: &str,
    ) {
        let now = Instant::now();
        let wall = armed_wall
            + i64::try_from(now.saturating_duration_since(armed_at).as_micros()).unwrap();
        assert!(batcher.captured_microphone_window(
            now,
            wall,
            Some(wall - 200_000),
            150,
            (words, ipa),
        ));
        batcher.flush();
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "a single trace subscriber observes the complete mock delivery and retry sequence"
    )]
    fn live_ipa_off_to_on_preserves_in_flight_and_queued_payloads_and_logs_transition() {
        use teamy_tracing::capture::CaptureLayer;
        use teamy_tracing::capture::LogBuffer;
        use teamy_tracing::capture::LogLevel;
        use tracing_subscriber::Registry;
        use tracing_subscriber::prelude::*;

        let log_buffer = LogBuffer::new();
        let subscriber =
            Registry::default().with(CaptureLayer::new(&log_buffer, Arc::new(|| true), |_| {}));

        tracing::subscriber::with_default(subscriber, || {
            let mut delivery = DotDelivery::default();
            let mut batcher = TranscriptBatcher::default();
            let mut options = DeliveryOptions {
                continuous: true,
                text_mode: TranscriptTextMode::Words,
                minimum_gap_secs: 1,
                ..Default::default()
            };
            assert_eq!(delivery.configure_batcher(&mut batcher, options), None);

            let armed_at = Instant::now()
                .checked_sub(Duration::from_secs(600))
                .unwrap();
            let armed_wall = 1_000_000_i64;
            let mut harness = arm_mock_session(&mut delivery, &mut batcher, armed_at, armed_wall);
            let session_id = delivery.session.as_ref().unwrap().id.clone();

            // Batch 1 (plain) fails in-flight and waits for retry; batch 2 (plain) waits in ready.
            capture_and_flush(
                &mut batcher,
                armed_at,
                armed_wall,
                "in flight plain",
                "pleɪn",
            );
            delivery.tick(&mut batcher, false);
            let Request::Submit(attempt_one) = harness.requests.try_recv().unwrap() else {
                panic!("expected Submit request for batch 1");
            };
            assert_eq!(attempt_one.text, "in flight plain");
            harness.replies.send(Reply::Submit(None)).unwrap();
            delivery.tick(&mut batcher, false);
            assert_eq!(delivery.delivery_phase, DeliveryPhase::Failed);

            capture_and_flush(
                &mut batcher,
                armed_at,
                armed_wall,
                "already queued plain",
                "kjuːd",
            );

            // Switch Words -> WordsAndIpa live while armed; no capture stop or reconnect.
            options.text_mode = TranscriptTextMode::WordsAndIpa;
            let transition = delivery
                .configure_batcher(&mut batcher, options)
                .expect("words->words+ipa transition should be logged");
            assert_eq!(transition.label(), "words->words+ipa");
            assert!(delivery.is_armed());
            assert_eq!(delivery.session.as_ref().unwrap().id, session_id);

            // Subsequent utterance immediately carries IPA; in-flight retry and queued batch stay plain.
            capture_and_flush(
                &mut batcher,
                armed_at,
                armed_wall,
                "live with ipa",
                "aɪpiːeɪ",
            );

            // Switch WordsAndIpa -> IpaOnly live while armed; queued batches stay verbatim.
            options.text_mode = TranscriptTextMode::IpaOnly;
            let to_ipa_only = delivery
                .configure_batcher(&mut batcher, options)
                .expect("words+ipa->ipa transition should be logged");
            assert_eq!(to_ipa_only.label(), "words+ipa->ipa");
            assert!(delivery.is_armed());
            assert_eq!(delivery.session.as_ref().unwrap().id, session_id);

            capture_and_flush(
                &mut batcher,
                armed_at,
                armed_wall,
                "do not send english",
                "oʊnli",
            );

            delivery.retry_pending();
            let Request::Submit(retry_one) = harness.requests.try_recv().unwrap() else {
                panic!("expected retry Submit for batch 1");
            };
            assert_eq!(retry_one.batch_id, attempt_one.batch_id);
            assert_eq!(retry_one.text, "in flight plain");

            let batch_two = batcher.next_batch().unwrap();
            assert_eq!(
                (batch_two.sequence, batch_two.text.as_str()),
                (2, "already queued plain")
            );
            let batch_three = batcher.next_batch().unwrap();
            assert_eq!(
                (batch_three.sequence, batch_three.text.as_str()),
                (3, "live with ipa\nIPA: aɪpiːeɪ")
            );
            let batch_four = batcher.next_batch().unwrap();
            assert_eq!(
                (batch_four.sequence, batch_four.text.as_str()),
                (4, "/oʊnli/")
            );
        });

        let mut cursor = 0;
        let records = log_buffer.records_since(&mut cursor);
        let logs: Vec<_> = records
            .iter()
            .filter(|r| r.level == LogLevel::Info && r.message.contains("Dot IPA sharing changed"))
            .collect();
        assert_eq!(logs.len(), 2);
        assert_eq!(log_field(logs[0], "transition"), Some("words->words+ipa"));
        assert_eq!(log_field(logs[0], "previous_text_mode"), Some("words"));
        assert_eq!(log_field(logs[0], "text_mode"), Some("words+ipa"));
        assert_eq!(log_field(logs[0], "previous_send_phonemes"), Some("false"));
        assert_eq!(log_field(logs[0], "send_phonemes"), Some("true"));
        assert_eq!(log_field(logs[0], "armed"), Some("true"));
        assert_eq!(log_field(logs[0], "queued_batches"), Some("1"));
        assert_ne!(log_field(logs[0], "in_flight_batch_id"), Some("none"));

        assert_eq!(log_field(logs[1], "transition"), Some("words+ipa->ipa"));
        assert_eq!(log_field(logs[1], "previous_text_mode"), Some("words+ipa"));
        assert_eq!(log_field(logs[1], "text_mode"), Some("ipa"));
    }

    #[test]
    fn live_ipa_on_to_off_preserves_queued_ipa_and_logs_transition() {
        use teamy_tracing::capture::CaptureLayer;
        use teamy_tracing::capture::LogBuffer;
        use teamy_tracing::capture::LogLevel;
        use tracing_subscriber::Registry;
        use tracing_subscriber::prelude::*;

        let log_buffer = LogBuffer::new();
        let subscriber =
            Registry::default().with(CaptureLayer::new(&log_buffer, Arc::new(|| true), |_| {}));

        tracing::subscriber::with_default(subscriber, || {
            let mut delivery = DotDelivery::default();
            let mut batcher = TranscriptBatcher::default();
            let mut options = DeliveryOptions {
                continuous: true,
                text_mode: TranscriptTextMode::WordsAndIpa,
                minimum_gap_secs: 1,
                ..Default::default()
            };
            assert_eq!(delivery.configure_batcher(&mut batcher, options), None);

            let armed_at = Instant::now()
                .checked_sub(Duration::from_secs(600))
                .unwrap();
            let armed_wall = 1_000_000_i64;
            let _harness = arm_mock_session(&mut delivery, &mut batcher, armed_at, armed_wall);
            let session_id = delivery.session.as_ref().unwrap().id.clone();

            capture_and_flush(
                &mut batcher,
                armed_at,
                armed_wall,
                "already queued ipa",
                "stɪl",
            );

            // Switch WordsAndIpa -> Words while still armed.
            options.text_mode = TranscriptTextMode::Words;
            let transition = delivery
                .configure_batcher(&mut batcher, options)
                .expect("words+ipa->words transition should be logged");
            assert_eq!(transition.label(), "words+ipa->words");
            assert!(delivery.is_armed());
            assert_eq!(delivery.session.as_ref().unwrap().id, session_id);

            capture_and_flush(
                &mut batcher,
                armed_at,
                armed_wall,
                "live plain again",
                "əɡɛn",
            );

            let batch_one = batcher.next_batch().unwrap();
            assert_eq!(
                (batch_one.sequence, batch_one.text.as_str()),
                (1, "already queued ipa\nIPA: stɪl")
            );
            let batch_two = batcher.next_batch().unwrap();
            assert_eq!(
                (batch_two.sequence, batch_two.text.as_str()),
                (2, "live plain again")
            );
        });

        let mut cursor = 0;
        let records = log_buffer.records_since(&mut cursor);
        let logs: Vec<_> = records
            .iter()
            .filter(|r| r.level == LogLevel::Info && r.message.contains("Dot IPA sharing changed"))
            .collect();
        assert_eq!(logs.len(), 1);
        assert_eq!(log_field(logs[0], "transition"), Some("words+ipa->words"));
        assert_eq!(log_field(logs[0], "previous_send_phonemes"), Some("true"));
        assert_eq!(log_field(logs[0], "send_phonemes"), Some("false"));
        assert_eq!(log_field(logs[0], "armed"), Some("true"));
        assert_eq!(log_field(logs[0], "queued_batches"), Some("1"));
    }

    #[test]
    fn ipa_sharing_setting_persists_across_disconnect_and_reconnect() {
        let mut delivery = DotDelivery::default();
        let mut batcher = TranscriptBatcher::default();
        let mut options = DeliveryOptions {
            continuous: true,
            text_mode: TranscriptTextMode::Words,
            minimum_gap_secs: 1,
            ..Default::default()
        };
        assert_eq!(delivery.configure_batcher(&mut batcher, options), None);

        let armed_at = Instant::now()
            .checked_sub(Duration::from_secs(600))
            .unwrap();
        let armed_wall = 1_000_000_i64;
        let _initial = arm_mock_session(&mut delivery, &mut batcher, armed_at, armed_wall);

        // Enable IPA-only live while armed, then simulate a relay drop + fresh reconnect.
        options.text_mode = TranscriptTextMode::IpaOnly;
        assert!(delivery.configure_batcher(&mut batcher, options).is_some());

        let (tx_drop, monitor_drop) = test_monitor();
        delivery.monitor = Some(monitor_drop);
        tx_drop
            .send(Err(ConnectError::Relay(RelayState::Unreachable)))
            .unwrap();
        delivery.tick(&mut batcher, false);
        assert!(!delivery.is_armed() && delivery.connected.is_none());

        let (tx_reconnected, monitor_reconnected) = test_monitor();
        delivery.monitor = Some(monitor_reconnected);
        tx_reconnected
            .send(Ok(MonitorUpdate {
                config: fixture(RelayState::DeliveryReady),
                verification: None,
            }))
            .unwrap();
        assert_eq!(delivery.configure_batcher(&mut batcher, options), None);
        delivery.tick(&mut batcher, false);
        assert!(delivery.ready());

        // Re-arm and confirm IPA-only mode applies immediately after reconnect.
        let _rearmed = arm_mock_session(&mut delivery, &mut batcher, armed_at, armed_wall);
        capture_and_flush(
            &mut batcher,
            armed_at,
            armed_wall,
            "after reconnect",
            "ɹiːkənɛkt",
        );
        let post_reconnect = batcher.next_batch().unwrap();
        assert_eq!(
            (post_reconnect.sequence, post_reconnect.text.as_str()),
            (1, "/ɹiːkənɛkt/")
        );

        // Manual disconnect + reconnect also retains switching back to Words.
        options.text_mode = TranscriptTextMode::Words;
        assert!(delivery.configure_batcher(&mut batcher, options).is_some());
        delivery.disconnect(&mut batcher);
        assert!(!delivery.is_armed());
        assert_eq!(delivery.configure_batcher(&mut batcher, options), None);
        let _rearmed_plain = arm_mock_session(&mut delivery, &mut batcher, armed_at, armed_wall);
        capture_and_flush(
            &mut batcher,
            armed_at,
            armed_wall,
            "plain after manual reconnect",
            "pleɪn",
        );
        let post_manual = batcher.next_batch().unwrap();
        assert_eq!(
            (post_manual.sequence, post_manual.text.as_str()),
            (1, "plain after manual reconnect")
        );
    }

    fn emit_studio_mic_utterance(
        studio: &mut StudioData,
        seq: u64,
        started_at: DateTime<Utc>,
        words: &str,
        phonemes: &str,
    ) {
        use crate::capture::LiveAudioSource;
        use crate::domain::RecordingId;
        use crate::live_microphone::LiveTelemetryEvent;
        use chrono::TimeDelta;
        use std::path::PathBuf;

        studio.apply(LiveTelemetryEvent::WindowTranscribed {
            local_only: false,
            recording_id: RecordingId::new(),
            utterance_seq: Some(seq),
            source: LiveAudioSource::Microphone,
            started_at,
            duration_ms: 200,
            phones_ms: Some(5),
            whisper_ms: Some(10),
            words: vec![(TimeDelta::zero(), words.to_owned())],
            phonemes: vec![(TimeDelta::zero(), phonemes.to_owned())],
            wav_path: PathBuf::from("synthetic.wav"),
            retained: false,
            queued_windows: 0,
            unprocessed_secs: 0.0,
        });
    }

    fn attach_mock_replay_session(delivery: &mut DotDelivery) -> MockSessionHarness {
        let (tx, requests) = tokio_mpsc::channel(8);
        let (replies, rx) = mpsc::channel();
        delivery.session = Some(Session {
            ready_at: Instant::now(),
            id: Uuid::new_v4().to_string(),
            tx,
            rx,
            stop: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new(Notify::new()),
        });
        delivery.replay_only = true;
        MockSessionHarness { requests, replies }
    }

    fn read_dot_delivery_cursors(path: &std::path::Path) -> Vec<u64> {
        let ndjson = std::fs::read_to_string(path).unwrap();
        ndjson
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(
                |line| match facet_json::from_str::<StudioTranscriptEvent>(line).unwrap() {
                    StudioTranscriptEvent::DotDelivery {
                        through_utterance_seq,
                        ..
                    } => Some(through_utterance_seq),
                    _ => None,
                },
            )
            .collect()
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end disconnect and replay scenario verifies durable cursor progression"
    )]
    fn drop_tracks_unsent_utterances_and_explicit_replay_persists_durable_ndjson_cursors() {
        use crate::live_microphone::LiveTelemetryEvent;
        use crate::live_microphone::StudioTranscriptPaths;
        use chrono::TimeDelta;

        let dir = std::env::temp_dir().join(format!("dot-cursor-replay-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (paths, _plain_file, _detailed_file) =
            StudioTranscriptPaths::create_pair_in_dir(&dir, Utc::now()).unwrap();

        let mut studio = StudioData::default();
        studio.apply(LiveTelemetryEvent::StudioTranscriptOpened {
            plain_path: paths.plain.clone(),
            detailed_path: paths.detailed.clone(),
        });
        let mut delivery = DotDelivery::default();
        delivery.configure_studio(
            &mut studio,
            DeliveryOptions {
                continuous: true,
                text_mode: TranscriptTextMode::WordsAndIpa,
                minimum_gap_secs: 1,
                quiet_secs: 1,
                maximum_secs: 5,
                paste_on_close: false,
            },
        );
        let armed_at = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        let armed_wall = (Utc::now() - TimeDelta::seconds(60)).timestamp_micros();
        let mut harness =
            arm_mock_session(&mut delivery, &mut studio.dot_batches, armed_at, armed_wall);
        let (tx_monitor, monitor) = test_monitor();
        delivery.monitor = Some(monitor);

        // Utterance #1 delivers and persists cursor #1.
        emit_studio_mic_utterance(
            &mut studio,
            1,
            Utc::now() - TimeDelta::milliseconds(500),
            "first live utterance",
            "fɜːst",
        );
        studio.dot_batches.flush();
        delivery.tick_studio(&mut studio, false);
        let Request::Submit(first_req) = harness.requests.try_recv().unwrap() else {
            panic!("expected Submit for utterance 1");
        };
        assert_eq!(first_req.text, "first live utterance\nIPA: fɜːst");
        harness
            .replies
            .send(Reply::Submit(Some(Receipt::Accepted(
                ExcerptState::Delivered,
            ))))
            .unwrap();
        delivery.tick_studio(&mut studio, false);
        assert_eq!(studio.dot_delivery_cursor().delivered_through_seq, Some(1));

        // Utterance #2 is queued when Dot drops; #3 arrives while disconnected.
        emit_studio_mic_utterance(
            &mut studio,
            2,
            Utc::now() - TimeDelta::milliseconds(400),
            "in flight during drop",
            "dɹɒp",
        );
        studio.dot_batches.flush();
        tx_monitor
            .send(Err(ConnectError::Relay(RelayState::Unreachable)))
            .unwrap();
        delivery.tick_studio(&mut studio, false);
        emit_studio_mic_utterance(
            &mut studio,
            3,
            Utc::now() - TimeDelta::milliseconds(300),
            "spoken while disconnected",
            "mɪst",
        );
        let after_drop = studio.dot_delivery_cursor();
        assert_eq!(after_drop.unsent_count, 2);
        assert_eq!(after_drop.unsent_range, Some((2, 3)));

        // Reconnect stays disarmed; explicit Replay drains #2 and #3 cleanly without auto-arming.
        let (tx_reconnected, monitor_reconnected) = test_monitor();
        delivery.monitor = Some(monitor_reconnected);
        tx_reconnected
            .send(Ok(MonitorUpdate {
                config: fixture(RelayState::DeliveryReady),
                verification: None,
            }))
            .unwrap();
        delivery.tick_studio(&mut studio, false);
        assert!(delivery.ready() && !delivery.is_armed());

        let mut replay = attach_mock_replay_session(&mut delivery);
        delivery.replay_unsent(&mut studio);
        assert!(!delivery.is_armed());
        for expected_text in [
            "in flight during drop\nIPA: dɹɒp",
            "spoken while disconnected\nIPA: mɪst",
        ] {
            std::thread::sleep(Duration::from_millis(1_050));
            delivery.tick_studio(&mut studio, false);
            let Request::Submit(req) = replay.requests.try_recv().unwrap() else {
                panic!("expected replay Submit");
            };
            assert_eq!(req.text, expected_text);
            replay
                .replies
                .send(Reply::Submit(Some(Receipt::Accepted(
                    ExcerptState::Delivered,
                ))))
                .unwrap();
            delivery.tick_studio(&mut studio, false);
        }
        let caught_up = studio.dot_delivery_cursor();
        assert_eq!(caught_up.delivered_through_seq, Some(3));
        assert_eq!(caught_up.delivered_count, 3);
        assert_eq!(caught_up.unsent_count, 0);
        assert!(delivery.session.is_none() && !delivery.is_armed());

        delivery.flush_cursor_writer();
        assert_eq!(read_dot_delivery_cursors(&paths.detailed), vec![1, 2, 3]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn voluntary_stop_discards_queued_utterances_without_tracking_post_stop_speech() {
        use chrono::TimeDelta;

        let mut studio = StudioData::default();
        let mut delivery = DotDelivery::default();
        let options = DeliveryOptions {
            continuous: true,
            ..Default::default()
        };
        delivery.configure_studio(&mut studio, options);

        let armed_at = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        let armed_wall = (Utc::now() - TimeDelta::seconds(60)).timestamp_micros();
        let _harness =
            arm_mock_session(&mut delivery, &mut studio.dot_batches, armed_at, armed_wall);

        emit_studio_mic_utterance(
            &mut studio,
            1,
            Utc::now() - TimeDelta::milliseconds(400),
            "queued before manual stop",
            "",
        );
        assert_eq!(studio.dot_delivery_cursor().queued_count, 1);

        delivery.stop_studio(&mut studio);
        assert!(!delivery.is_armed());
        assert_eq!(studio.dot_delivery_cursor().unsent_count, 0);
        assert!(!studio.dot_delivery_cursor().tracking_after_drop);

        emit_studio_mic_utterance(
            &mut studio,
            2,
            Utc::now() - TimeDelta::milliseconds(200),
            "spoken after manual stop",
            "",
        );
        assert_eq!(studio.dot_delivery_cursor().unsent_count, 0);
    }
}
