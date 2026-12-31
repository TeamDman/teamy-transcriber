use super::LiveTelemetrySink;
use super::TranscriptRotateSignal;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use crate::native_whisper::cuda::CudaWhisperOptions;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Lock-free signal that asks active capture recorders to immediately flush
/// any buffered speech into the transcription queue without waiting for VAD silence.
#[derive(Debug, Default)]
pub struct SpeechFlushSignal {
    requested_epoch: AtomicU64,
    completed_epoch: AtomicU64,
    recorder_count: AtomicUsize,
    acked_recorders: AtomicUsize,
}

impl SpeechFlushSignal {
    /// Record how many capture recorders are active in the current live session.
    pub(crate) fn set_recorder_count(&self, count: usize) {
        self.recorder_count.store(count, Ordering::Release);
        self.acked_recorders.store(0, Ordering::Release);
    }

    /// Clear active recorder count when a live session ends.
    pub(crate) fn clear_recorders(&self) {
        self.recorder_count.store(0, Ordering::Release);
        self.acked_recorders.store(0, Ordering::Release);
        let requested = self.requested_epoch.load(Ordering::Acquire);
        self.completed_epoch.store(requested, Ordering::Release);
    }

    /// Request all active recorders to flush their buffered speech now.
    ///
    /// Returns the epoch token to poll via [`Self::is_flushed`].
    #[must_use]
    pub fn request_flush(&self) -> u64 {
        self.acked_recorders.store(0, Ordering::Release);
        let target = self.requested_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        if self.recorder_count.load(Ordering::Acquire) == 0 {
            self.completed_epoch.store(target, Ordering::Release);
        }
        target
    }

    /// A completed flush belongs to the previous recorder. A new session must
    /// not split its first audio packet to acknowledge it a second time.
    pub(crate) fn completed_epoch(&self) -> u64 {
        self.completed_epoch.load(Ordering::Acquire)
    }

    /// Returns `Some(target_epoch)` when a flush newer than `seen_epoch` is pending.
    #[must_use]
    pub(crate) fn pending_epoch(&self, seen_epoch: u64) -> Option<u64> {
        let requested = self.requested_epoch.load(Ordering::Acquire);
        (requested > seen_epoch).then_some(requested)
    }

    /// Mark that one capture recorder has flushed up through `epoch`.
    pub(crate) fn ack_recorder(&self, epoch: u64) {
        let count = self.recorder_count.load(Ordering::Acquire).max(1);
        let acked = self.acked_recorders.fetch_add(1, Ordering::AcqRel) + 1;
        if acked >= count {
            self.completed_epoch.fetch_max(epoch, Ordering::AcqRel);
        }
    }

    /// Whether every active recorder has finished flushing `target_epoch`.
    #[must_use]
    pub fn is_flushed(&self, target_epoch: u64) -> bool {
        self.completed_epoch.load(Ordering::Acquire) >= target_epoch
    }
}

pub struct LiveTranscriptionOptions {
    pub(crate) recovery: Option<Arc<super::recovery::RecoveryQueue>>,
    pub(crate) engine: crate::speech::SpeechEngine,
    pub(crate) cuda: CudaWhisperOptions,
    pub(crate) chunk_ms: MicrophoneChunkMilliseconds,
    pub(crate) keep_recording: bool,
    pub(crate) inactivity: Option<Duration>,
    pub(crate) transcript_file: Option<PathBuf>,
    /// Target directory and `[mic_label, playback_label]` for paired Studio transcripts.
    pub(crate) studio_transcript_dir: Option<(PathBuf, [String; 2])>,
    /// Optional UI sink for device, level, model-stage, and window events.
    pub(crate) telemetry: Option<LiveTelemetrySink>,
    /// Optional signal to force immediate flushing of buffered speech windows.
    pub(crate) flush_signal: Option<Arc<SpeechFlushSignal>>,
    /// Optional signal requesting mid-session rotation to a fresh Studio transcript pair.
    pub(crate) rotate_signal: Option<Arc<TranscriptRotateSignal>>,
    /// Optional shared monotonic utterance sequence generator shared with Studio UI.
    pub(crate) utterance_sequence: Option<Arc<AtomicU64>>,
}

impl std::fmt::Debug for LiveTranscriptionOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveTranscriptionOptions")
            .field("recovery", &self.recovery.is_some())
            .field("engine", &self.engine)
            .field("cuda", &self.cuda)
            .field("chunk_ms", &self.chunk_ms)
            .field("keep_recording", &self.keep_recording)
            .field("inactivity", &self.inactivity)
            .field("transcript_file", &self.transcript_file)
            .field("studio_transcript_dir", &self.studio_transcript_dir)
            .field("telemetry", &self.telemetry.is_some())
            .field("flush_signal", &self.flush_signal.is_some())
            .field("rotate_signal", &self.rotate_signal.is_some())
            .field("utterance_sequence", &self.utterance_sequence.is_some())
            .finish()
    }
}
