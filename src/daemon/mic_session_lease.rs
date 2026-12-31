use super::captured_audio_chunk::CapturedAudioChunk;
use super::mic_device_key::MicDeviceKey;
use super::microphone_multiplexer::MicrophoneMultiplexer;
use super::session_event::SessionEvent;
use super::session_id::SessionId;
use std::sync::Arc;
use teamy_cancellation::CancellationToken;
use tokio::sync::broadcast;

/// RAII lease granting one independent session access to a shared microphone capture stream.
///
/// Dropping the lease ends only this session and decrements the device's lease count;
/// the underlying OS microphone listener stops only when the final lease drops.
pub struct MicSessionLease {
    session_id: SessionId,
    device_key: MicDeviceKey,
    audio_rx: broadcast::Receiver<CapturedAudioChunk>,
    joined_existing: bool,
    event_tx: broadcast::Sender<SessionEvent>,
    session_token: CancellationToken,
    multiplexer: Arc<MicrophoneMultiplexer>,
    released: bool,
}

impl std::fmt::Debug for MicSessionLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MicSessionLease")
            .field("session_id", &self.session_id)
            .field("device_key", &self.device_key)
            .field("released", &self.released)
            .finish_non_exhaustive()
    }
}

impl MicSessionLease {
    pub(super) const fn new(
        session_id: SessionId,
        device_key: MicDeviceKey,
        audio_rx: broadcast::Receiver<CapturedAudioChunk>,
        joined_existing: bool,
        event_tx: broadcast::Sender<SessionEvent>,
        session_token: CancellationToken,
        multiplexer: Arc<MicrophoneMultiplexer>,
    ) -> Self {
        Self {
            session_id,
            device_key,
            audio_rx,
            joined_existing,
            event_tx,
            session_token,
            multiplexer,
            released: false,
        }
    }

    /// Set while acquiring the receiver, under the same device lock.
    pub(crate) const fn joined_existing(&self) -> bool {
        self.joined_existing
    }

    /// Unique identifier for this leased session.
    #[must_use]
    pub const fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Canonical microphone key leased by this session.
    #[must_use]
    pub const fn device_key(&self) -> &MicDeviceKey {
        &self.device_key
    }

    /// Cooperative cancellation token scoped solely to this session.
    #[must_use]
    pub const fn cancellation_token(&self) -> &CancellationToken {
        &self.session_token
    }

    /// Mutable receiver for shared master microphone PCM chunks.
    pub const fn audio_receiver_mut(&mut self) -> &mut broadcast::Receiver<CapturedAudioChunk> {
        &mut self.audio_rx
    }

    /// Publish a live session event to any clients attuned to this session.
    pub fn emit_event(&self, event: SessionEvent) {
        let _ = self.event_tx.send(event);
    }

    /// Whether at least one observer is currently attuned to this session's event stream.
    #[must_use]
    pub fn has_attuned_subscribers(&self) -> bool {
        self.event_tx.receiver_count() > 0
    }

    /// Record optional plain/detailed transcript file paths opened for this session.
    pub fn set_transcript_paths(
        &self,
        plain_transcript_path: Option<String>,
        detailed_transcript_path: Option<String>,
    ) {
        self.multiplexer.set_session_transcript_paths(
            self.session_id,
            plain_transcript_path,
            detailed_transcript_path,
        );
    }

    /// Cloneable sender for publishing [`SessionEvent`]s from external telemetry hooks.
    #[must_use]
    pub fn event_sender(&self) -> broadcast::Sender<SessionEvent> {
        self.event_tx.clone()
    }

    /// Explicitly release this session lease immediately.
    pub fn release(mut self, reason: &str) {
        self.release_inner(reason);
    }

    pub(crate) fn device_stopped(&self) -> eyre::Result<bool> {
        let status = self.multiplexer.device_stopped(&self.device_key);
        // A last callback can land between the empty poll and observing
        // thread completion. A driver failure must not hide its tail.
        if self.audio_rx.is_empty() {
            status
        } else {
            Ok(false)
        }
    }

    fn release_inner(&mut self, reason: &str) {
        if self.released {
            return;
        }
        self.released = true;
        let _ = self.event_tx.send(SessionEvent::Ended {
            session_id: self.session_id.to_string(),
            reason: reason.to_owned(),
        });
        self.multiplexer
            .release_session(self.session_id, &self.device_key);
    }
}

impl Drop for MicSessionLease {
    fn drop(&mut self) {
        self.release_inner("session closed");
    }
}
