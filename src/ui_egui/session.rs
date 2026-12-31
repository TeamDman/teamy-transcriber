//! Shared live studio store and the background capture/transcription controller.
//!
//! The controller owns cancellation and the worker thread; `StudioData` is the
//! bounded, lock-protected projection that views read every frame.

use crate::capture::LiveAudioSource;
use crate::capture::list_audio_input_devices;
use crate::capture::list_audio_output_devices;
use crate::daemon::DaemonHost;
use crate::daemon::MicDeviceKey;
use crate::daemon::MicSessionKind;
use crate::daemon::SessionEvent;
use crate::live_microphone::CaptureInput;
use crate::live_microphone::LiveModelCache;
use crate::live_microphone::LiveTelemetryEvent;
use crate::live_microphone::LiveTelemetrySink;
use crate::live_microphone::LiveTranscriptionOptions;
use crate::live_microphone::ModelComponent;
use crate::live_microphone::ModelLoadProgress;
use crate::live_microphone::ModelLoadStage;
use crate::live_microphone::Recognition;
use crate::live_microphone::SpeechFlushSignal;
use crate::live_microphone::TranscriptRotateSignal;
use crate::live_microphone::recovery::RecoveryQueue;
use crate::live_microphone::run_live_session_with_cache;
use crate::live_microphone::run_live_session_with_shared_scheduler;
use crate::live_microphone::telemetry::WAVEFORM_BIN_DURATION;
use crate::logging_init::shared_log_buffer;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::native_whisper::speech::DIRECTORY as SPEECH_MODEL_DIRECTORY;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::PhoneModelDir;
use crate::paths::PhoneModelDirSelection;
use crate::paths::WhisperModelDir;
use crate::speech::Profile;
use crate::speech::SpeechEngine;
use crate::storage::RecordingStore;
#[cfg(feature = "dot")]
use crate::transcript_batcher::CaptureOutcome;
use crate::transcript_batcher::DeliveryOptions;
#[cfg(feature = "dot")]
use crate::transcript_batcher::DisarmReason;
#[cfg(feature = "dot")]
use crate::transcript_batcher::ReplayUtterance;
#[cfg(feature = "dot")]
use crate::transcript_batcher::TranscriptBatcher;
use crate::ui_egui::dot_delivery_cursor::DotDeliveryCursor;
use crate::ui_egui::transcript_directory::TranscriptDirectory;
use crate::ui_egui::utterance_dot_state::UtteranceDotState;
use chrono::DateTime;
use chrono::Local;
use chrono::SecondsFormat;
use chrono::TimeDelta;
use chrono::Utc;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationToken;
use teamy_tracing::capture::LogBuffer;
use teamy_tracing::capture::LogLevel;
use teamy_tracing::capture::LogRecord;
use tokio::sync::broadcast::Sender as BroadcastSender;

/// Maximum timeline entries retained by the studio.
pub const TIMELINE_CAPACITY: usize = 10_000;
/// Seconds of level history displayed by the waveform view.
pub const LEVEL_HISTORY_SECS: i64 = 15;
/// Retained waveform history span (1 second margin beyond the visible window).
const WAVEFORM_RETENTION_SECS: i64 = LEVEL_HISTORY_SECS + 1;
/// Hard safety cap on retained waveform bins.
const WAVEFORM_MAX_BINS: usize = 4_096;
/// Hard safety cap on retained audio-level samples even if wall-clock timestamps jump backward.
const LEVEL_MAX_SAMPLES: usize = 2_048;
/// Clock error above which the waveform PLL snaps forward across a genuine pause.
const WAVEFORM_PLL_SNAP_THRESHOLD: Duration = Duration::from_millis(150);
/// Default idle time before resident live models are unloaded.
pub const DEFAULT_MODEL_IDLE_UNLOAD_MINUTES: u32 = 15;

/// Audio source as a comparable studio value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StudioSource {
    Microphone,
    Playback,
}

impl StudioSource {
    fn from_live(source: LiveAudioSource) -> Self {
        match source {
            LiveAudioSource::Microphone => Self::Microphone,
            LiveAudioSource::Playback => Self::Playback,
        }
    }

    /// Short label for pills and tables.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Microphone => "Mic",
            Self::Playback => "System",
        }
    }
}

/// Lifecycle of the live session.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SessionStatus {
    #[default]
    Idle,
    Starting,
    Live,
    Draining,
}

impl SessionStatus {
    /// Whether capture is active or draining.
    #[must_use]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

/// Model component readiness.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ModelStatus {
    #[default]
    Unknown,
    Loading(ModelLoadProgress),
    Ready {
        elapsed_ms: u64,
    },
    Transcribing,
    Idle,
    Failed(String),
}

impl ModelStatus {
    /// Compact badge text for the diagnostics view.
    #[must_use]
    pub fn badge(&self, name: &str) -> String {
        let state = self.state_label();
        if name.is_empty() {
            state
        } else {
            format!("{name} {state}")
        }
    }

    /// Short status word without a model prefix.
    #[must_use]
    pub fn state_label(&self) -> String {
        match self {
            Self::Unknown => "standby".to_owned(),
            Self::Loading(progress) => {
                if progress.stage().is_empty() {
                    format!("loading {:>3}%", progress.percent())
                } else {
                    format!("loading {:>3}% ({})", progress.percent(), progress.stage())
                }
            }
            Self::Ready { elapsed_ms } => {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "status shows sub-second load time"
                )]
                let secs = *elapsed_ms as f32 / 1000.0;
                format!("ready ({secs:.1}s)")
            }
            Self::Transcribing => "transcribing".to_owned(),
            Self::Idle => "ready".to_owned(),
            Self::Failed(error) => format!("failed: {error}"),
        }
    }

    /// Compact fixed-length state token suitable for fixed-width status readouts.
    #[must_use]
    pub const fn compact_state(&self) -> &'static str {
        match self {
            Self::Unknown => "standby",
            Self::Loading(_) => "loading",
            Self::Ready { .. } | Self::Idle => "ready",
            Self::Transcribing => "busy",
            Self::Failed(_) => "failed",
        }
    }

    /// Whether this component is actively loading.
    #[must_use]
    pub const fn is_loading(&self) -> bool {
        matches!(self, Self::Loading(_))
    }
}

/// Aggregate model-loading progress across all active components in a session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverallModelLoadProgress {
    pub permille: u16,
    pub stage_label: String,
}

impl OverallModelLoadProgress {
    /// Whole-number percentage (`0..=100`).
    #[must_use]
    pub const fn percent(&self) -> u8 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "permille <= 1000 so permille / 10 fits in 0..=100 u8"
        )]
        let percent = (self.permille / 10) as u8;
        percent
    }

    /// Normalized `0.0..=1.0` progress bar fill.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        f32::from(self.permille) / 1000.0
    }
}

/// Device metadata reported by live capture.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceInfo {
    pub source: StudioSource,
    pub name: String,
    pub endpoint_id: Option<String>,
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub format_label: String,
}

/// Exact unprocessed-audio backlog.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QueueStatus {
    pub unprocessed_audio_secs: f32,
    pub queued_windows: usize,
    pub queued_capture_secs: f32,
    pub draining: bool,
    pub remaining_windows: usize,
}

/// One fixed-duration peak sample in the smooth rolling waveform history.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaveformBin {
    pub id: u64,
    pub at: Instant,
    pub peak: f32,
}

/// One level-history sample.
#[derive(Clone, Debug)]
pub struct LevelSample {
    pub at: DateTime<Utc>,
    pub monotonic_at: Instant,
    pub peak_dbfs: f32,
    pub rms_dbfs: f32,
    pub vad_probability: Option<f32>,
    pub speech_active: bool,
    pub silent_secs: f32,
}

/// Status of a captured audio window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AudioWindowStatus {
    Queued,
    Transcribing,
    Done,
    Failed(String),
}

impl AudioWindowStatus {
    /// Compact status pill.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Queued => "Queued",
            Self::Transcribing => "Transcribing",
            Self::Done => "Done",
            Self::Failed(_) => "Failed",
        }
    }
}

/// Captured window shown in the timeline and waveform queue.
#[derive(Clone, Debug)]
pub struct AudioWindowEntry {
    pub window: crate::domain::RecordingId,
    pub source: StudioSource,
    pub wav_path: Option<PathBuf>,
    pub duration_secs: f32,
    pub peak_dbfs: f32,
    pub rms_dbfs: Option<f32>,
    pub status: AudioWindowStatus,
    pub snippet: String,
}

/// One chronological event in the unified studio timeline.
#[derive(Clone, Debug)]
pub struct TimelineEntry {
    pub at: DateTime<Utc>,
    pub kind: TimelineKind,
}

/// Kinds of entries merged into the timeline.
#[derive(Clone, Debug)]
pub enum TimelineKind {
    MicWords {
        window: crate::domain::RecordingId,
        text: String,
        finalized: bool,
    },
    MicPhonemes {
        window: crate::domain::RecordingId,
        text: String,
    },
    SystemAudio {
        window: crate::domain::RecordingId,
        text: String,
    },
    AudioWindow(AudioWindowEntry),
    Log {
        level: LogLevel,
        target: String,
        message: String,
    },
}

impl TimelineKind {
    /// Whether this entry is a log record.
    #[must_use]
    pub const fn is_log(&self) -> bool {
        matches!(self, Self::Log { .. })
    }

    /// One-line text used by search, copy, and tables.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::MicWords { text, .. }
            | Self::MicPhonemes { text, .. }
            | Self::SystemAudio { text, .. } => text.clone(),
            Self::AudioWindow(window) => {
                if window.snippet.is_empty() {
                    format!(
                        "{} window {:.2}s · {:.1} dBFS",
                        window.source.label(),
                        window.duration_secs,
                        window.peak_dbfs
                    )
                } else {
                    window.snippet.clone()
                }
            }
            Self::Log {
                level,
                target,
                message,
            } => format!("{level:?} {target}: {message}"),
        }
    }
}

/// One transcribed speech utterance retained for the Live transcript area.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptUtterance {
    pub utterance_seq: u64,
    pub speaker: Option<String>,
    pub at: DateTime<Utc>,
    pub source: StudioSource,
    pub words: String,
    pub phonemes: String,
    pub dot_state: UtteranceDotState,
    pub detailed_transcript_path: Option<PathBuf>,
}

/// Unique identifier for one transcript document in studio session history.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TranscriptDocumentId(u64);

impl TranscriptDocumentId {
    /// Stable numeric sequence value for ID salts and diagnostics.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// One preserved transcript document in studio history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptDocument {
    pub id: TranscriptDocumentId,
    pub sequence: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub utterances: Vec<TranscriptUtterance>,
    pub(crate) appendix: crate::composition::Appendix,
}

impl TranscriptDocument {
    fn new(sequence: u64, created_at: DateTime<Utc>) -> Self {
        Self {
            id: TranscriptDocumentId(sequence),
            sequence,
            created_at,
            updated_at: created_at,
            utterances: Vec::new(),
            appendix: crate::composition::Appendix::default(),
        }
    }

    /// Whether this document has any transcribed or typed content.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.utterances.is_empty() && self.appendix.is_empty()
    }

    /// Number of utterances in this document.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.utterances.len()
    }

    /// Compact opening snippet for history dropdown rows.
    #[must_use]
    pub fn preview_snippet(&self, max_chars: usize) -> Option<String> {
        let first_text = self.utterances.iter().find_map(|utterance| {
            let words = utterance.words.trim();
            if !words.is_empty() {
                return Some(words);
            }
            let phonemes = utterance.phonemes.trim();
            (!phonemes.is_empty()).then_some(phonemes)
        })?;
        let collapsed = first_text.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            return None;
        }
        let mut chars = collapsed.chars();
        let prefix: String = chars.by_ref().take(max_chars).collect();
        if chars.next().is_some() {
            Some(format!("{prefix}…"))
        } else {
            Some(prefix)
        }
    }

    /// Compact fixed-shape label for the closed document picker button.
    #[must_use]
    pub fn selector_label(&self, is_live: bool) -> String {
        if is_live {
            format!("Doc {} · Live", self.sequence)
        } else {
            let time = self.created_at.with_timezone(&Local).format("%H:%M");
            format!("Doc {} · {time}", self.sequence)
        }
    }

    /// Descriptive row label shown inside the document history dropdown.
    #[must_use]
    pub fn history_label(&self, is_live: bool) -> String {
        let time = self.created_at.with_timezone(&Local).format("%H:%M");
        let mut count_suffix = match self.utterances.len() {
            0 if !self.appendix.is_empty() => "typed appendix".to_owned(),
            0 => "empty".to_owned(),
            1 => "1 line".to_owned(),
            count => format!("{count} lines"),
        };
        if !self.utterances.is_empty() && !self.appendix.is_empty() {
            count_suffix.push_str(" + appendix");
        }
        match (is_live, self.preview_snippet(32)) {
            (true, Some(snippet)) => {
                format!("Doc {} · Live · {snippet} ({count_suffix})", self.sequence)
            }
            (true, None) => format!("Doc {} · Live ({count_suffix})", self.sequence),
            (false, Some(snippet)) => {
                format!(
                    "Doc {} · {time} · {snippet} ({count_suffix})",
                    self.sequence
                )
            }
            (false, None) => format!("Doc {} · {time} ({count_suffix})", self.sequence),
        }
    }
}

/// Bounded shared state written by the worker and read by every view.
#[derive(Debug)]
#[cfg_attr(
    feature = "dot",
    expect(
        clippy::struct_excessive_bools,
        reason = "capture, delivery, privacy and draft availability change independently"
    )
)]
pub struct StudioData {
    pub(crate) active_transcript: Option<PathBuf>,
    pub(crate) composer_folder: Option<crate::history::TranscriptFolder>,
    appendix_writer: crate::composition::DraftWriter,
    pub(crate) active_detailed_transcript: Option<PathBuf>,
    pub(crate) playback_notice: Option<String>,
    #[cfg(feature = "dot")]
    pub(super) dot_batches: TranscriptBatcher,
    dot_tracking_after_drop: bool,
    dot_delivered_through_seq: Option<u64>,
    next_utterance_seq: u64,
    labels: Option<[String; 2]>,
    private: bool,
    pub device: Option<DeviceInfo>,
    pub whisper: ModelStatus,
    pub(crate) word_engine: SpeechEngine,
    pub(crate) remote_finals: bool,
    /// Replaceable on-screen drafts only. Never inserted into a document,
    /// utterance, appendix, local log, IPC broadcast, or delivery queue.
    pub(crate) word_previews: [String; 2],
    pub(crate) saving_text: Option<(crate::domain::RecordingId, String)>,
    pub phone: ModelStatus,
    pub vad: ModelStatus,
    pub levels: VecDeque<LevelSample>,
    pub waveform_bins: VecDeque<WaveformBin>,
    waveform_clock_head: Option<Instant>,
    next_waveform_bin_id: u64,
    pub vad_probability: Option<f32>,
    pub speech_active: bool,
    pub silent_secs: f32,
    pub queue: QueueStatus,
    pub timeline: VecDeque<TimelineEntry>,
    pub documents: Vec<TranscriptDocument>,
    pub active_document_id: TranscriptDocumentId,
    pub viewing_document_id: TranscriptDocumentId,
    next_document_sequence: u64,
    pub session: SessionStatus,
    pub startup_notice: Option<String>,
    pub last_error: Option<String>,
}

impl Default for StudioData {
    fn default() -> Self {
        let first = TranscriptDocument::new(1, Utc::now());
        let first_id = first.id;
        Self {
            active_transcript: None,
            composer_folder: None,
            appendix_writer: crate::composition::DraftWriter::default(),
            active_detailed_transcript: None,
            playback_notice: None,
            #[cfg(feature = "dot")]
            dot_batches: TranscriptBatcher::default(),
            dot_tracking_after_drop: false,
            dot_delivered_through_seq: None,
            next_utterance_seq: 1,
            device: None,
            whisper: ModelStatus::Unknown,
            word_engine: SpeechEngine::Whisper,
            remote_finals: false,
            word_previews: Default::default(),
            saving_text: None,
            phone: ModelStatus::Unknown,
            vad: ModelStatus::Unknown,
            levels: VecDeque::new(),
            waveform_bins: VecDeque::new(),
            waveform_clock_head: None,
            next_waveform_bin_id: 0,
            vad_probability: None,
            speech_active: false,
            silent_secs: 0.0,
            queue: QueueStatus::default(),
            timeline: VecDeque::new(),
            labels: None,
            private: false,
            documents: vec![first],
            active_document_id: first_id,
            viewing_document_id: first_id,
            next_document_sequence: 2,
            session: SessionStatus::Idle,
            startup_notice: None,
            last_error: None,
        }
    }
}

impl StudioData {
    /// Model status for a component.
    #[must_use]
    pub fn model(&self, component: ModelComponent) -> &ModelStatus {
        match component {
            ModelComponent::Whisper => &self.whisper,
            ModelComponent::Phone => &self.phone,
            ModelComponent::Vad => &self.vad,
        }
    }

    fn model_mut(&mut self, component: ModelComponent) -> &mut ModelStatus {
        match component {
            ModelComponent::Whisper => &mut self.whisper,
            ModelComponent::Phone => &mut self.phone,
            ModelComponent::Vad => &mut self.vad,
        }
    }

    /// Combined loading progress while any model component is loading, or `None` once ready.
    #[must_use]
    pub fn overall_loading_progress(&self) -> Option<OverallModelLoadProgress> {
        let components = [
            (&self.whisper, self.word_engine.label(), 50_u32),
            (&self.phone, "PhoneticXeus", 45_u32),
            (&self.vad, "Silero VAD", 5_u32),
        ];
        let mut any_loading = false;
        let mut total_weight = 0_u32;
        let mut weighted_permille = 0_u32;
        let mut loading_names = Vec::new();
        let mut primary_stage: Option<&str> = None;

        for (status, name, weight) in components {
            match status {
                ModelStatus::Loading(progress) => {
                    any_loading = true;
                    total_weight = total_weight.saturating_add(weight);
                    weighted_permille = weighted_permille
                        .saturating_add(weight.saturating_mul(u32::from(progress.permille())));
                    loading_names.push(name);
                    if primary_stage.is_none() && !progress.stage().is_empty() {
                        primary_stage = Some(progress.stage());
                    }
                }
                ModelStatus::Ready { .. } | ModelStatus::Idle | ModelStatus::Transcribing => {
                    total_weight = total_weight.saturating_add(weight);
                    weighted_permille =
                        weighted_permille.saturating_add(weight.saturating_mul(1_000));
                }
                ModelStatus::Unknown | ModelStatus::Failed(_) => {}
            }
        }

        if !any_loading || total_weight == 0 {
            return None;
        }
        let permille =
            u16::try_from(((weighted_permille + total_weight / 2) / total_weight).min(1_000))
                .unwrap_or(1_000);
        let models_text = loading_names.join(", ");
        let stage_label = match primary_stage {
            Some(stage) if stage != "starting" && stage != "ready" => {
                format!("Loading {models_text} ({stage})")
            }
            _ => format!("Loading {models_text}"),
        };
        Some(OverallModelLoadProgress {
            permille,
            stage_label,
        })
    }

    /// Whether any active model component is currently transcribing.
    #[must_use]
    pub const fn is_transcribing(&self) -> bool {
        matches!(self.whisper, ModelStatus::Transcribing)
            || matches!(self.phone, ModelStatus::Transcribing)
    }

    /// Whether the microphone has been silent long enough to warn.
    #[must_use]
    pub fn mic_silent(&self) -> bool {
        self.silent_secs >= 3.0
    }

    /// Drop every timeline entry.
    pub fn clear_timeline(&mut self) {
        self.timeline.clear();
    }

    /// Document receiving live speech utterances.
    ///
    /// # Panics
    ///
    /// Panics only if internal document invariants are broken (empty document list).
    #[must_use]
    pub fn active_document(&self) -> &TranscriptDocument {
        self.documents
            .iter()
            .find(|doc| doc.id == self.active_document_id)
            .or_else(|| self.documents.last())
            .expect("studio always holds at least one transcript document")
    }

    /// Document currently shown in the Live transcript view.
    ///
    /// # Panics
    ///
    /// Panics only if internal document invariants are broken (empty document list).
    #[must_use]
    pub fn viewing_document(&self) -> &TranscriptDocument {
        self.documents
            .iter()
            .find(|doc| doc.id == self.viewing_document_id)
            .unwrap_or_else(|| self.active_document())
    }

    /// Whether the Live transcript view is currently showing the live dictation document.
    #[must_use]
    pub fn is_viewing_active_document(&self) -> bool {
        self.viewing_document_id == self.active_document_id
    }

    /// Whether Private mode is active for this Studio store.
    #[must_use]
    pub(crate) const fn is_private(&self) -> bool {
        self.private
    }

    #[cfg(feature = "dot")]
    /// Control whether newly captured microphone utterances are marked `Unsent`
    /// after an unexpected Dot drop so the user can replay them on reconnect.
    pub(crate) fn set_dot_tracking_after_drop(&mut self, active: bool) {
        self.dot_tracking_after_drop = active && !self.private;
    }

    #[cfg(feature = "dot")]
    /// Update the Dot delivery status of one tracked utterance sequence.
    pub(crate) fn set_utterance_dot_state(&mut self, utterance_seq: u64, state: UtteranceDotState) {
        for doc in &mut self.documents {
            if let Some(utterance) = doc
                .utterances
                .iter_mut()
                .find(|item| item.utterance_seq == utterance_seq)
            {
                if utterance.dot_state != UtteranceDotState::Delivered {
                    utterance.dot_state = state;
                }
                return;
            }
        }
    }

    #[cfg(feature = "dot")]
    /// Update the Dot delivery status of multiple tracked utterance sequences.
    pub(crate) fn set_utterances_dot_state(
        &mut self,
        utterance_seqs: &[u64],
        state: UtteranceDotState,
    ) {
        for &seq in utterance_seqs {
            self.set_utterance_dot_state(seq, state);
        }
    }

    #[cfg(feature = "dot")]
    /// Mark acknowledged utterances as `Delivered`, advance the monotonic delivery
    /// cursor, and group them by their owning `.detailed.ndjson` file path.
    pub(crate) fn record_dot_delivered(
        &mut self,
        utterance_seqs: &[u64],
    ) -> Vec<(PathBuf, Vec<u64>)> {
        let mut by_file: Vec<(PathBuf, Vec<u64>)> = Vec::new();
        for &seq in utterance_seqs {
            self.dot_delivered_through_seq = Some(
                self.dot_delivered_through_seq
                    .map_or(seq, |prev| prev.max(seq)),
            );
            let mut owning_path: Option<PathBuf> = None;
            'docs: for doc in &mut self.documents {
                for utterance in &mut doc.utterances {
                    if utterance.utterance_seq == seq {
                        utterance.dot_state = UtteranceDotState::Delivered;
                        owning_path.clone_from(&utterance.detailed_transcript_path);
                        break 'docs;
                    }
                }
            }
            if let Some(path) = owning_path {
                if let Some((_, list)) = by_file.iter_mut().find(|(existing, _)| *existing == path)
                {
                    if !list.contains(&seq) {
                        list.push(seq);
                    }
                } else {
                    by_file.push((path, vec![seq]));
                }
            }
        }
        by_file
    }

    #[cfg(feature = "dot")]
    /// Collect all eligible unsent/missed microphone utterances in monotonic order
    /// for explicit user-approved replay to Dot.
    #[must_use]
    pub(crate) fn collect_unsent_dot_utterances(&self) -> Vec<ReplayUtterance> {
        if self.private {
            return Vec::new();
        }
        let mut unsent: Vec<ReplayUtterance> = self
            .documents
            .iter()
            .flat_map(|doc| doc.utterances.iter())
            .filter(|utterance| {
                utterance.source == StudioSource::Microphone
                    && utterance.dot_state == UtteranceDotState::Unsent
                    && self
                        .dot_batches
                        .has_shareable_content(&utterance.words, &utterance.phonemes)
            })
            .map(|utterance| ReplayUtterance {
                utterance_seq: utterance.utterance_seq,
                words: utterance.words.clone(),
                phonemes: utterance.phonemes.clone(),
            })
            .collect();
        unsent.sort_by_key(|item| item.utterance_seq);
        unsent
    }

    /// State reported by the headless safety checks. Standalone has no delivery queue.
    pub(super) fn sharing_status(&self) -> (bool, usize) {
        #[cfg(feature = "dot")]
        {
            (
                self.dot_batches.is_armed(),
                self.dot_batches.unsent_batches(),
            )
        }
        #[cfg(not(feature = "dot"))]
        {
            debug_assert_eq!(self.dot_delivery_cursor(), DotDeliveryCursor::default());
            (false, 0)
        }
    }

    /// Project the current per-utterance Dot delivery cursor summary for Studio UI.
    #[must_use]
    pub fn dot_delivery_cursor(&self) -> DotDeliveryCursor {
        let mut cursor = DotDeliveryCursor {
            delivered_through_seq: self.dot_delivered_through_seq,
            tracking_after_drop: self.dot_tracking_after_drop,
            ..DotDeliveryCursor::default()
        };
        for doc in &self.documents {
            for utterance in &doc.utterances {
                match utterance.dot_state {
                    UtteranceDotState::NotTargeted => continue,
                    UtteranceDotState::Delivered => {
                        cursor.delivered_count = cursor.delivered_count.saturating_add(1);
                        cursor.delivered_through_seq = Some(
                            cursor
                                .delivered_through_seq
                                .map_or(utterance.utterance_seq, |prev| {
                                    prev.max(utterance.utterance_seq)
                                }),
                        );
                    }
                    UtteranceDotState::Queued => {
                        cursor.queued_count = cursor.queued_count.saturating_add(1);
                    }
                    UtteranceDotState::InFlight => {
                        cursor.in_flight_count = cursor.in_flight_count.saturating_add(1);
                    }
                    UtteranceDotState::Unsent => {
                        cursor.unsent_count = cursor.unsent_count.saturating_add(1);
                        cursor.unsent_range = Some(match cursor.unsent_range {
                            Some((lo, hi)) => (
                                lo.min(utterance.utterance_seq),
                                hi.max(utterance.utterance_seq),
                            ),
                            None => (utterance.utterance_seq, utterance.utterance_seq),
                        });
                    }
                    UtteranceDotState::Discarded => {}
                }
                cursor
                    .tracked_utterances
                    .push((utterance.utterance_seq, utterance.dot_state));
            }
        }
        cursor.tracked_utterances.sort_by_key(|(seq, _)| *seq);
        cursor
    }

    #[cfg(feature = "dot")]
    /// Finish the current Dot popup window and mark any discarded utterances accurately.
    pub(crate) fn finish_dot_popup(&mut self, commit: bool) -> bool {
        let (discarded_any, discarded_seqs) = self.dot_batches.finish_popup_tracked(commit);
        if !discarded_seqs.is_empty() {
            self.set_utterances_dot_state(&discarded_seqs, UtteranceDotState::Discarded);
        }
        discarded_any
    }

    fn allocate_utterance_seq(&mut self, hint: Option<u64>) -> u64 {
        if let Some(seq) = hint {
            self.next_utterance_seq = self.next_utterance_seq.max(seq.saturating_add(1));
            seq
        } else {
            let seq = self.next_utterance_seq;
            self.next_utterance_seq = self.next_utterance_seq.saturating_add(1);
            seq
        }
    }

    #[cfg(feature = "dot")]
    /// Read only the current finalized entry on explicit request. Never search
    /// older documents, playback or pre-connection history for a fallback.
    pub(super) fn latest_dot_words(&self, since: DateTime<Utc>) -> Option<(String, String)> {
        if self.private || !self.is_viewing_active_document() {
            return None;
        }
        let last = self.active_document().utterances.last()?;
        (last.source == StudioSource::Microphone
            && last.at >= since
            && self
                .dot_batches
                .has_shareable_content(&last.words, &last.phonemes))
        .then(|| (last.words.clone(), last.phonemes.clone()))
    }

    /// Whether any captured audio window is still queued or actively transcribing.
    #[must_use]
    pub fn has_pending_transcription(&self) -> bool {
        self.queue.queued_windows > 0
            || self.is_transcribing()
            || self.timeline.iter().rev().take(32).any(|entry| {
                matches!(
                    &entry.kind,
                    TimelineKind::AudioWindow(window)
                        if matches!(
                            window.status,
                            AudioWindowStatus::Queued | AudioWindowStatus::Transcribing
                        )
                )
            })
    }

    pub(crate) fn viewed_appendix_storage(&self) -> Option<&'static str> {
        if self.private || self.composer_folder.is_none() {
            return None;
        }
        Some(
            self.appendix_writer
                .status(self.viewing_document().appendix.id),
        )
    }

    /// Apply a local command using the owner's current settings and capture privacy.
    ///
    /// # Errors
    /// Rejects a private destination, stale edits, or invalid text. Never starts capture.
    pub fn handle_composer(
        &mut self,
        home: &AppHome,
        settings: &SessionSettings,
        command: crate::composition::ComposerCommand,
    ) -> Result<crate::composition::ComposerStatus, String> {
        self.composer_folder = crate::history::TranscriptFolder::resolve(
            home,
            &settings.transcript_directory,
            settings.private || self.private,
        )
        .ok();
        self.composer(command)
    }

    /// Called with the same current, non-private folder as History. Never
    /// silently transfer an existing appendix to a different destination.
    pub(crate) fn composer(
        &mut self,
        command: crate::composition::ComposerCommand,
    ) -> Result<crate::composition::ComposerStatus, String> {
        use crate::composition::ComposerStatus;
        if self.private || self.composer_folder.is_none() {
            return Err(
                "Appendices are unavailable in Private mode or without a transcript folder.".into(),
            );
        }
        let doc = self
            .documents
            .iter_mut()
            .find(|d| d.id == self.active_document_id)
            .ok_or("No live document")?;
        if self.viewing_document_id != self.active_document_id {
            return Err("Return to the live document to use its appendix.".into());
        }
        if doc.appendix.folder.is_some() && doc.appendix.folder != self.composer_folder {
            if !doc.appendix.is_empty() {
                return Err(
                    "Transcript folder changed. Start a new document to add text here.".into(),
                );
            }
            // Finish the old deletion before reusing this document's ID in a new root.
            if self.appendix_writer.status(doc.appendix.id) != "empty" {
                return Err(
                    "Previous appendix removal has not completed. Check the original folder."
                        .into(),
                );
            }
            doc.appendix.folder = None;
        }
        let now = Utc::now();
        if doc.appendix.apply_command(command, now)? {
            doc.appendix.folder.clone_from(&self.composer_folder);
            doc.updated_at = now;
            self.appendix_writer.submit(doc);
        }
        let appendix = &doc.appendix;
        Ok(ComposerStatus {
            document: appendix.id,
            revision: appendix.revision,
            typed_bytes: appendix.text().len(),
            storage: self.appendix_writer.status(appendix.id).into(),
            history_id: (!appendix.is_empty()).then(|| format!("message:{}", appendix.id)),
        })
    }

    /// A dismissed or paste-disabled overlay must not attach its typed note
    /// to subsequent dictation. Retain it in Live history for explicit recovery.
    pub(crate) fn close_typed_document(&mut self) {
        if !self.active_document().appendix.is_empty() {
            self.new_document();
        }
    }

    /// Start a fresh live transcript document while preserving earlier documents in history.
    ///
    /// If the current live document is already empty, focuses it instead of creating
    /// duplicate blank documents.
    pub fn new_document(&mut self) -> TranscriptDocumentId {
        self.word_previews = Default::default();
        if self.active_document().is_empty() {
            self.viewing_document_id = self.active_document_id;
            return self.active_document_id;
        }
        let previous_lines = self.active_document().line_count();
        let sequence = self.next_document_sequence;
        self.next_document_sequence = self.next_document_sequence.saturating_add(1);
        let doc = TranscriptDocument::new(sequence, Utc::now());
        let id = doc.id;
        self.documents.push(doc);
        self.active_document_id = id;
        self.viewing_document_id = id;
        tracing::info!(
            document = sequence,
            previous_lines,
            "Started a new transcript document; previous document preserved in history"
        );
        id
    }

    /// Switch the Live view to inspect or copy an existing document without interrupting live capture.
    pub fn select_document(&mut self, id: TranscriptDocumentId) -> bool {
        if self.documents.iter().any(|doc| doc.id == id) {
            self.viewing_document_id = id;
            true
        } else {
            false
        }
    }

    /// Switch the Live view back to the active dictation document.
    pub fn return_to_live_document(&mut self) {
        self.viewing_document_id = self.active_document_id;
    }

    /// Permanently delete a document after explicit user confirmation.
    ///
    /// Deleting the live document always creates a fresh empty live document so
    /// new speech never gets appended onto an earlier archived document.
    pub fn delete_document(&mut self, id: TranscriptDocumentId) -> bool {
        let Some(position) = self.documents.iter().position(|doc| doc.id == id) else {
            return false;
        };
        let was_active = id == self.active_document_id;
        let removed = self.documents.remove(position);
        if was_active || self.documents.is_empty() {
            let sequence = self.next_document_sequence;
            self.next_document_sequence = self.next_document_sequence.saturating_add(1);
            let fresh = TranscriptDocument::new(sequence, Utc::now());
            let fresh_id = fresh.id;
            self.documents.push(fresh);
            self.active_document_id = fresh_id;
            self.viewing_document_id = fresh_id;
        } else if self.viewing_document_id == id {
            self.viewing_document_id = self.active_document_id;
        }
        tracing::info!(
            document = removed.sequence,
            lines = removed.line_count(),
            "Deleted transcript document"
        );
        true
    }

    fn append_utterance(&mut self, utterance: TranscriptUtterance) {
        let active_id = self.active_document_id;
        let updated_at = utterance.at;
        if let Some(doc) = self.documents.iter_mut().find(|doc| doc.id == active_id) {
            doc.updated_at = updated_at;
            doc.utterances.push(utterance);
            if !self.private
                && !doc.appendix.is_empty()
                && doc.appendix.folder == self.composer_folder
            {
                self.appendix_writer.submit(doc);
            }
        }
    }

    pub(crate) fn push_waveform_peaks_at(&mut self, peaks: &[f32], now: Instant) -> Instant {
        if peaks.is_empty() {
            return self.waveform_clock_head.unwrap_or(now);
        }
        let count = u32::try_from(peaks.len()).unwrap_or(u32::MAX);
        let batch_span = WAVEFORM_BIN_DURATION.saturating_mul(count);
        let head = advance_waveform_clock(self.waveform_clock_head, now, batch_span);
        self.waveform_clock_head = Some(head);
        let last_index = peaks.len() - 1;
        for (index, &peak) in peaks.iter().enumerate() {
            let steps_back = u32::try_from(last_index - index).unwrap_or(u32::MAX);
            let offset = WAVEFORM_BIN_DURATION.saturating_mul(steps_back);
            let at = head.checked_sub(offset).unwrap_or(head);
            let id = self.next_waveform_bin_id;
            self.next_waveform_bin_id = self.next_waveform_bin_id.saturating_add(1);
            let sanitized_peak = if peak.is_finite() {
                peak.abs().clamp(0.0, 1.0)
            } else {
                0.0
            };
            self.waveform_bins.push_back(WaveformBin {
                id,
                at,
                peak: sanitized_peak,
            });
        }
        let retention = Duration::from_secs(u64::try_from(WAVEFORM_RETENTION_SECS).unwrap_or(16));
        if let Some(cutoff) = head.checked_sub(retention) {
            while self
                .waveform_bins
                .front()
                .is_some_and(|bin| bin.at < cutoff)
            {
                self.waveform_bins.pop_front();
            }
        }
        while self.waveform_bins.len() > WAVEFORM_MAX_BINS {
            self.waveform_bins.pop_front();
        }
        head
    }

    fn mark_starting(&mut self, mode: StudioMode) {
        self.session = SessionStatus::Starting;
        self.word_previews = Default::default();
        self.startup_notice = None;
        self.last_error = None;
        self.vad_probability = None;
        self.speech_active = false;
        let initial = ModelLoadProgress::from_fraction(0.0, "starting");
        self.whisper = if mode.includes_words() {
            ModelStatus::Loading(initial.clone())
        } else {
            ModelStatus::Unknown
        };
        self.phone = if matches!(mode, StudioMode::Phonemes | StudioMode::WordsAndPhonemes) {
            ModelStatus::Loading(initial.clone())
        } else {
            ModelStatus::Unknown
        };
        self.vad = ModelStatus::Loading(initial);
    }

    fn settle_model_statuses(&mut self, models_cached: bool) {
        for status in [&mut self.whisper, &mut self.phone, &mut self.vad] {
            match status {
                ModelStatus::Loading(_) | ModelStatus::Transcribing => {
                    *status = if models_cached {
                        ModelStatus::Idle
                    } else {
                        ModelStatus::Unknown
                    };
                }
                ModelStatus::Ready { .. } if !models_cached => {
                    *status = ModelStatus::Unknown;
                }
                _ => {}
            }
        }
    }

    fn push_timeline(&mut self, entry: TimelineEntry) {
        if self.timeline.len() >= TIMELINE_CAPACITY {
            self.timeline.pop_front();
        }
        if self.timeline.back().is_none_or(|last| last.at <= entry.at) {
            self.timeline.push_back(entry);
            return;
        }
        // Events mostly arrive in order; search from the newest end otherwise.
        let index = self
            .timeline
            .iter()
            .rposition(|existing| existing.at <= entry.at)
            .map_or(0, |position| position + 1);
        self.timeline.insert(index, entry);
    }

    /// Merge retained tracing records into the timeline in timestamp order.
    pub fn ingest_logs(&mut self, buffer: &LogBuffer, cursor: &mut usize) {
        for record in buffer.records_since(cursor) {
            self.push_log_record(&record);
        }
    }

    fn push_log_record(&mut self, record: &LogRecord) {
        self.push_timeline(TimelineEntry {
            at: DateTime::from(record.timestamp),
            kind: TimelineKind::Log {
                level: record.level,
                target: record.target.to_string(),
                message: record.message.to_string(),
            },
        });
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the telemetry projection keeps every live event variant visible in one match"
    )]
    pub(super) fn apply(&mut self, event: LiveTelemetryEvent) {
        match event {
            LiveTelemetryEvent::RemoteFinals => self.remote_finals = true,
            LiveTelemetryEvent::WindowRecognized { recording_id, text } => {
                self.saving_text = Some((recording_id, text));
            }
            LiveTelemetryEvent::JournalUnavailable => {
                self.active_transcript = None;
                self.active_detailed_transcript = None;
            }
            LiveTelemetryEvent::RecoveryPressure => {
                self.last_error = Some(
                    "Capture paused to protect pending audio. Flush in Recovery before restarting."
                        .into(),
                );
            }
            LiveTelemetryEvent::WordPreview { source, text } => {
                if matches!(self.session, SessionStatus::Starting | SessionStatus::Live) {
                    let index = usize::from(matches!(source, LiveAudioSource::Playback));
                    self.word_previews[index] = text;
                }
            }
            LiveTelemetryEvent::DeviceConnected {
                source,
                device_name,
                endpoint_id,
                sample_rate_hz,
                channels,
                format_label,
            } => {
                self.device = Some(DeviceInfo {
                    source: StudioSource::from_live(source),
                    name: device_name,
                    endpoint_id,
                    sample_rate_hz,
                    channels,
                    format_label,
                });
                self.session = SessionStatus::Live;
            }
            LiveTelemetryEvent::ModelStage { component, stage } => {
                let status = self.model_mut(component);
                *status = match stage {
                    ModelLoadStage::Loading(progress) => ModelStatus::Loading(progress),
                    ModelLoadStage::Ready { elapsed_ms } => ModelStatus::Ready { elapsed_ms },
                    ModelLoadStage::Transcribing { .. } => ModelStatus::Transcribing,
                    ModelLoadStage::Idle => ModelStatus::Idle,
                    ModelLoadStage::Failed(error) => ModelStatus::Failed(error),
                };
            }
            LiveTelemetryEvent::AudioLevel {
                captured_at,
                peak_dbfs,
                rms_dbfs,
                vad_probability,
                speech_active,
                waveform_peaks,
                queued_capture_secs,
                silent_secs,
                ..
            } => {
                self.vad_probability = vad_probability;
                self.speech_active = speech_active;
                self.silent_secs = silent_secs;
                self.queue.queued_capture_secs = queued_capture_secs;
                let monotonic_at = self.push_waveform_peaks_at(&waveform_peaks, Instant::now());
                self.levels.push_back(LevelSample {
                    at: captured_at,
                    monotonic_at,
                    peak_dbfs,
                    rms_dbfs,
                    vad_probability,
                    speech_active,
                    silent_secs,
                });
                let wall_cutoff = captured_at - TimeDelta::seconds(WAVEFORM_RETENTION_SECS);
                let monotonic_retention =
                    Duration::from_secs(u64::try_from(WAVEFORM_RETENTION_SECS).unwrap_or(16));
                let monotonic_cutoff = monotonic_at.checked_sub(monotonic_retention);
                while self.levels.front().is_some_and(|sample| {
                    sample.at < wall_cutoff
                        || monotonic_cutoff.is_some_and(|cutoff| sample.monotonic_at < cutoff)
                }) {
                    self.levels.pop_front();
                }
                while self.levels.len() > LEVEL_MAX_SAMPLES {
                    self.levels.pop_front();
                }
            }
            LiveTelemetryEvent::WindowQueued {
                recording_id,
                source,
                started_at,
                duration_ms,
                peak_dbfs,
                queued_windows,
                unprocessed_secs,
                ..
            } => {
                self.queue.queued_windows = queued_windows;
                self.queue.unprocessed_audio_secs = unprocessed_secs;
                self.push_timeline(TimelineEntry {
                    at: started_at,
                    kind: TimelineKind::AudioWindow(AudioWindowEntry {
                        window: recording_id,
                        source: StudioSource::from_live(source),
                        // A queued ID is not proof that its file was published.
                        wav_path: None,
                        duration_secs: millis_to_secs(duration_ms),
                        peak_dbfs,
                        rms_dbfs: None,
                        status: AudioWindowStatus::Queued,
                        snippet: String::new(),
                    }),
                });
            }
            LiveTelemetryEvent::WindowTranscribing {
                recording_id,
                queued_windows,
                unprocessed_secs,
                ..
            } => {
                self.queue.queued_windows = queued_windows;
                self.queue.unprocessed_audio_secs = unprocessed_secs;
                self.update_window(recording_id, |window| {
                    window.status = AudioWindowStatus::Transcribing;
                });
            }
            LiveTelemetryEvent::WindowTranscribed {
                local_only,
                recording_id,
                utterance_seq,
                source,
                started_at,
                duration_ms,
                words,
                phonemes,
                wav_path,
                retained,
                queued_windows,
                unprocessed_secs,
                ..
            } => {
                self.queue.queued_windows = queued_windows;
                self.queue.unprocessed_audio_secs = unprocessed_secs;
                if self.queue.draining {
                    self.queue.remaining_windows = queued_windows;
                }
                self.saving_text = None;
                let snippet = words
                    .iter()
                    .map(|(_, text)| text.as_str().trim())
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let phoneme_snippet = phonemes
                    .iter()
                    .map(|(_, text)| text.as_str().trim())
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let utterance_at = words
                    .first()
                    .or_else(|| phonemes.first())
                    .and_then(|(elapsed, _)| started_at.checked_add_signed(*elapsed))
                    .unwrap_or(started_at);
                self.update_window(recording_id, |window| {
                    window.status = AudioWindowStatus::Done;
                    window.duration_secs = millis_to_secs(duration_ms);
                    window.snippet = if snippet.is_empty() {
                        phoneme_snippet.clone()
                    } else {
                        snippet.clone()
                    };
                    window.wav_path = retained.then_some(wav_path);
                });
                let source = StudioSource::from_live(source);
                let has_text = !snippet.is_empty() || !phoneme_snippet.is_empty();
                let assigned_seq = has_text.then(|| self.allocate_utterance_seq(utterance_seq));
                #[cfg(feature = "dot")]
                let dot_state = if !local_only
                    && !self.private
                    && source == StudioSource::Microphone
                    && self
                        .dot_batches
                        .has_shareable_content(&snippet, &phoneme_snippet)
                {
                    if self.dot_batches.is_armed() {
                        let was_popup_only = self.dot_batches.popup_only();
                        let prior_queued = self.dot_batches.queued_utterance_seqs();
                        match self.dot_batches.captured_microphone_window_tracked(
                            Instant::now(),
                            Utc::now().timestamp_micros(),
                            Some(started_at.timestamp_micros()),
                            duration_ms,
                            (&snippet, &phoneme_snippet),
                            assigned_seq,
                        ) {
                            CaptureOutcome::Accepted => UtteranceDotState::Queued,
                            CaptureOutcome::OutsideWindow => UtteranceDotState::NotTargeted,
                            CaptureOutcome::QueueFull => UtteranceDotState::Unsent,
                            CaptureOutcome::Disarmed(reason) => {
                                if reason == DisarmReason::ClockDiscontinuity {
                                    self.set_utterances_dot_state(
                                        &prior_queued,
                                        UtteranceDotState::Unsent,
                                    );
                                }
                                if !was_popup_only {
                                    self.dot_tracking_after_drop = true;
                                }
                                UtteranceDotState::Unsent
                            }
                        }
                    } else if self.dot_tracking_after_drop {
                        UtteranceDotState::Unsent
                    } else {
                        UtteranceDotState::NotTargeted
                    }
                } else {
                    UtteranceDotState::NotTargeted
                };
                #[cfg(not(feature = "dot"))]
                let dot_state = UtteranceDotState::NotTargeted;
                if let Some(seq) = assigned_seq {
                    let detailed_transcript_path = (!local_only)
                        .then(|| self.active_detailed_transcript.clone())
                        .flatten();
                    self.append_utterance(TranscriptUtterance {
                        utterance_seq: seq,
                        speaker: self.labels.as_ref().map(|labels| {
                            labels[usize::from(source == StudioSource::Playback)].clone()
                        }),
                        at: utterance_at,
                        source,
                        words: snippet,
                        phonemes: phoneme_snippet,
                        dot_state,
                        detailed_transcript_path,
                    });
                }
                for (elapsed, text) in words {
                    if text.trim().is_empty() {
                        continue;
                    }
                    let at = started_at.checked_add_signed(elapsed).unwrap_or(started_at);
                    let kind = match source {
                        StudioSource::Microphone => TimelineKind::MicWords {
                            window: recording_id,
                            text,
                            finalized: true,
                        },
                        StudioSource::Playback => TimelineKind::SystemAudio {
                            window: recording_id,
                            text,
                        },
                    };
                    self.push_timeline(TimelineEntry { at, kind });
                }
                for (elapsed, text) in phonemes {
                    if text.trim().is_empty() {
                        continue;
                    }
                    let at = started_at.checked_add_signed(elapsed).unwrap_or(started_at);
                    let kind = match source {
                        StudioSource::Microphone => TimelineKind::MicPhonemes {
                            window: recording_id,
                            text,
                        },
                        StudioSource::Playback => TimelineKind::SystemAudio {
                            window: recording_id,
                            text: format!("IPA {text}"),
                        },
                    };
                    self.push_timeline(TimelineEntry { at, kind });
                }
            }
            LiveTelemetryEvent::WindowFailed {
                recording_id,
                error,
                ..
            } => {
                self.update_window(recording_id, |window| {
                    window.status = AudioWindowStatus::Failed(error.clone());
                });
                self.last_error = Some(error);
            }
            LiveTelemetryEvent::SessionDraining {
                queued_windows,
                unprocessed_secs,
            } => {
                self.session = SessionStatus::Draining;
                self.queue.draining = true;
                self.queue.queued_windows = queued_windows;
                self.queue.remaining_windows = queued_windows;
                self.queue.unprocessed_audio_secs = unprocessed_secs;
            }
            LiveTelemetryEvent::StudioTranscriptOpened {
                plain_path,
                detailed_path,
            } => {
                self.active_transcript = Some(plain_path);
                self.active_detailed_transcript = Some(detailed_path);
            }
            LiveTelemetryEvent::StudioPlaybackUnavailable { message } => {
                self.playback_notice = Some(message);
            }
            LiveTelemetryEvent::SessionStopped => {
                self.saving_text = None;
                self.remote_finals = false;
                self.word_previews = Default::default();
                self.active_transcript = None;
                self.active_detailed_transcript = None;
                self.session = SessionStatus::Idle;
                self.speech_active = false;
                self.vad_probability = None;
                self.queue.draining = false;
                self.queue.remaining_windows = 0;
            }
        }
    }

    fn update_window(
        &mut self,
        recording_id: crate::domain::RecordingId,
        update: impl FnOnce(&mut AudioWindowEntry),
    ) {
        for entry in self.timeline.iter_mut().rev() {
            if let TimelineKind::AudioWindow(window) = &mut entry.kind
                && window.window == recording_id
            {
                update(window);
                return;
            }
        }
    }
}

fn millis_to_secs(millis: u64) -> f32 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "window durations are displayed with sub-second precision"
    )]
    let secs = millis as f32 / 1000.0;
    secs
}

/// Phase-locked monotonic clock for incoming audio waveform batches.
///
/// Advances smoothly by exact sample duration (`batch_span`), gently slews 5%
/// toward wall-clock `now` to absorb OS callback jitter without micro-stutters,
/// and snaps forward across real pauses longer than `WAVEFORM_PLL_SNAP_THRESHOLD`.
pub(crate) fn advance_waveform_clock(
    prev_head: Option<Instant>,
    now: Instant,
    batch_span: Duration,
) -> Instant {
    let Some(prev) = prev_head else {
        return now;
    };
    let expected = prev + batch_span;
    if now >= expected {
        let lag = now.duration_since(expected);
        if lag > WAVEFORM_PLL_SNAP_THRESHOLD {
            now
        } else {
            expected + lag / 20
        }
    } else {
        let lead = expected.duration_since(now);
        let max_pullback = WAVEFORM_BIN_DURATION / 2;
        let pullback = (lead / 20).min(max_pullback);
        expected.checked_sub(pullback).unwrap_or(prev)
    }
}

/// A microphone or loopback endpoint available to the studio.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InputDevice {
    pub id: Option<String>,
    pub name: String,
    pub is_default: bool,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u16>,
}

/// Enumerated devices for the control bar and diagnostics view.
#[derive(Clone, Debug, Default)]
pub struct DeviceInventory {
    pub microphones: Vec<InputDevice>,
    pub playback: Vec<InputDevice>,
    pub error: Option<String>,
}

impl DeviceInventory {
    /// Enumerate WASAPI endpoints, falling back to CPAL input names.
    #[must_use]
    pub fn refresh() -> Self {
        let mut inventory = Self::default();
        match list_audio_input_devices() {
            Ok(devices) => {
                inventory.microphones = devices
                    .into_iter()
                    .map(|device| InputDevice {
                        id: Some(device.id),
                        name: device.name,
                        is_default: device.is_default,
                        sample_rate_hz: device.sample_rate_hz,
                        channels: None,
                    })
                    .collect();
            }
            Err(error) => {
                inventory.error = Some(format!("microphone inventory: {error:#}"));
                inventory.microphones = cpal_microphones();
            }
        }
        match list_audio_output_devices() {
            Ok(devices) => {
                inventory.playback = devices
                    .into_iter()
                    .map(|device| InputDevice {
                        id: Some(device.id),
                        name: device.name,
                        is_default: device.is_default,
                        sample_rate_hz: device.sample_rate_hz,
                        channels: None,
                    })
                    .collect();
            }
            Err(error) => {
                inventory.error = Some(match inventory.error.take() {
                    Some(previous) => format!("{previous}; playback inventory: {error:#}"),
                    None => format!("playback inventory: {error:#}"),
                });
            }
        }
        inventory
    }

    /// Microphone name for an endpoint, falling back to "Default microphone".
    #[must_use]
    pub fn microphone_name(&self, id: Option<&str>) -> String {
        id.and_then(|id| {
            self.microphones
                .iter()
                .find(|device| device.id.as_deref() == Some(id))
        })
        .map_or_else(
            || {
                self.microphones
                    .iter()
                    .find(|device| device.is_default)
                    .map_or_else(
                        || "Default microphone".to_owned(),
                        |device| device.name.clone(),
                    )
            },
            |device| device.name.clone(),
        )
    }

    /// Playback name for an endpoint, falling back to "Default output".
    #[must_use]
    pub fn playback_name(&self, id: Option<&str>) -> String {
        id.and_then(|id| {
            self.playback
                .iter()
                .find(|device| device.id.as_deref() == Some(id))
        })
        .map_or_else(
            || {
                self.playback
                    .iter()
                    .find(|device| device.is_default)
                    .map_or_else(|| "Default output".to_owned(), |device| device.name.clone())
            },
            |device| device.name.clone(),
        )
    }
}

#[cfg(windows)]
fn cpal_microphones() -> Vec<InputDevice> {
    use cpal::traits::DeviceTrait;
    use cpal::traits::HostTrait;

    let host = cpal::default_host();
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    devices
        .filter_map(|device| {
            let name = device.name().ok()?;
            let config = device.default_input_config().ok();
            Some(InputDevice {
                id: None,
                name,
                is_default: false,
                sample_rate_hz: config.as_ref().map(|config| config.sample_rate().0),
                channels: config.map(|config| config.channels()),
            })
        })
        .collect()
}

#[cfg(not(windows))]
fn cpal_microphones() -> Vec<InputDevice> {
    Vec::new()
}

/// Recognition mode selected in the control bar.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StudioMode {
    #[default]
    WordsAndPhonemes,
    Words,
    Phonemes,
    MonitorOnly,
}

impl StudioMode {
    /// Every mode in menu order.
    pub const ALL: [Self; 4] = [
        Self::WordsAndPhonemes,
        Self::Words,
        Self::Phonemes,
        Self::MonitorOnly,
    ];

    /// Compact label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::WordsAndPhonemes => "Words + Phonemes",
            Self::Words => "Words",
            Self::Phonemes => "Phonemes",
            Self::MonitorOnly => "Monitor Only",
        }
    }

    const fn includes_words(self) -> bool {
        matches!(self, Self::WordsAndPhonemes | Self::Words)
    }
}

/// User choices for the next live session.
#[derive(Clone, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "session settings map directly to independent Studio toggles"
)]
pub struct SessionSettings {
    pub delivery: DeliveryOptions,
    pub private: bool,
    pub mic_label: String,
    pub system_label: String,
    pub microphone: Option<String>,
    pub computer_audio: bool,
    pub playback: Option<String>,
    pub mode: StudioMode,
    pub keep_recording: bool,
    pub keep_transcripts: bool,
    pub transcript_directory: TranscriptDirectory,
    pub chunk_ms: MicrophoneChunkMilliseconds,
    pub minimize_to_tray: bool,
    pub theme: super::theme::StudioThemePreference,
    pub listen_only_in_overlay: bool,
    pub model_idle_unload_minutes: u32,
}

impl SessionSettings {
    pub(crate) fn destination(&self, home: &AppHome) -> (AppHome, TranscriptDirectory) {
        if self.private {
            (AppHome(home.join("private")), TranscriptDirectory::Default)
        } else {
            (home.clone(), self.transcript_directory.clone())
        }
    }
    fn labels(&self) -> [String; 2] {
        let clean = |s: &str, default: &str| {
            let s = s.trim();
            if s.is_empty() || s.contains(char::is_control) {
                default.to_owned()
            } else {
                s.to_owned()
            }
        };
        [
            clean(&self.mic_label, "Mic"),
            clean(&self.system_label, "System"),
        ]
    }
}
impl Default for SessionSettings {
    fn default() -> Self {
        Self {
            delivery: DeliveryOptions::default(),
            microphone: None,
            computer_audio: false,
            private: false,
            mic_label: String::new(),
            system_label: String::new(),
            playback: None,
            mode: StudioMode::default(),
            keep_recording: false,
            keep_transcripts: false,
            transcript_directory: TranscriptDirectory::default(),
            chunk_ms: MicrophoneChunkMilliseconds::default(),
            minimize_to_tray: super::studio_settings::DEFAULT_MINIMIZE_TO_TRAY,
            theme: super::theme::StudioThemePreference::default(),
            listen_only_in_overlay: false,
            model_idle_unload_minutes: DEFAULT_MODEL_IDLE_UNLOAD_MINUTES,
        }
    }
}

mod recovery_task;

/// Owns the live worker thread and cancellation token.
#[derive(Debug)]
pub struct SessionController {
    capture_disabled: bool,
    recovery_task: recovery_task::RecoveryTask,
    recovery: [Arc<RecoveryQueue>; 2],
    studio: Arc<Mutex<StudioData>>,
    playback: Arc<crate::live_microphone::PlaybackControl>,
    flush_signal: Arc<SpeechFlushSignal>,
    rotate_signal: Arc<TranscriptRotateSignal>,
    utterance_sequence: Arc<AtomicU64>,
    token: Option<CancellationToken>,
    thread: Option<JoinHandle<()>>,
    app_home: AppHome,
    cache_home: CacheHome,
    cuda: CudaWhisperOptions,
    model_cache: Arc<LiveModelCache>,
    last_activity_at: Option<Instant>,
    daemon: Option<Arc<DaemonHost>>,
}

impl SessionController {
    pub(crate) fn recovery(&self, private: bool) -> Arc<RecoveryQueue> {
        Arc::clone(&self.recovery[usize::from(private)])
    }

    pub(crate) fn unsaved(&self) -> bool {
        self.recovery.iter().any(|owner| owner.unsaved())
    }
    pub(crate) fn speech_homes(&self) -> (AppHome, CacheHome) {
        (self.app_home.clone(), self.cache_home.clone())
    }

    pub(crate) fn transcript_destination(
        &self,
        settings: &SessionSettings,
    ) -> (AppHome, TranscriptDirectory) {
        settings.destination(&self.app_home)
    }

    pub(crate) fn apply_playback(&self, settings: &SessionSettings) {
        use crate::live_microphone::PlaybackSelection;
        let selection = if settings.computer_audio {
            PlaybackSelection::Device(settings.playback.clone())
        } else {
            PlaybackSelection::Off
        };
        self.playback.select(selection);
        let mut data = self.lock();
        data.playback_notice = None;
        if !settings.computer_audio {
            data.word_previews[1].clear();
        }
        data.labels = settings.computer_audio.then(|| settings.labels());
    }

    /// Create a controller with no running session.
    #[must_use]
    pub fn new(app_home: AppHome, cache_home: CacheHome, cuda: CudaWhisperOptions) -> Self {
        Self::new_inner(app_home, cache_home, cuda, None)
    }

    /// Create a controller whose microphone sessions share capture leases through `daemon`.
    #[must_use]
    pub fn with_daemon(
        app_home: AppHome,
        cache_home: CacheHome,
        cuda: CudaWhisperOptions,
        daemon: Arc<DaemonHost>,
    ) -> Self {
        Self::new_inner(app_home, cache_home, cuda, Some(daemon))
    }

    fn new_inner(
        app_home: AppHome,
        cache_home: CacheHome,
        cuda: CudaWhisperOptions,
        daemon: Option<Arc<DaemonHost>>,
    ) -> Self {
        Self {
            capture_disabled: false,
            recovery_task: recovery_task::RecoveryTask::default(),
            recovery: [
                daemon
                    .as_ref()
                    .map_or_else(Arc::default, |host| Arc::clone(host.recovery())),
                Arc::default(),
            ],
            studio: Arc::new(Mutex::new(StudioData::default())),
            playback: Arc::default(),
            flush_signal: Arc::new(SpeechFlushSignal::default()),
            rotate_signal: Arc::new(TranscriptRotateSignal::default()),
            utterance_sequence: Arc::new(AtomicU64::new(1)),
            token: None,
            thread: None,
            model_cache: Arc::new(LiveModelCache::for_home(&app_home)),
            app_home,
            cache_home,
            cuda,
            last_activity_at: None,
            daemon,
        }
    }

    pub(super) fn disable_capture(&mut self) {
        self.capture_disabled = true;
        self.lock().startup_notice = Some("Capture disabled for this launch.".into());
    }

    /// Shared studio projection.
    #[must_use]
    pub fn studio(&self) -> &Arc<Mutex<StudioData>> {
        &self.studio
    }

    /// Shared lock-free flush signal used to commit in-progress speech immediately.
    #[must_use]
    pub fn flush_signal(&self) -> &Arc<SpeechFlushSignal> {
        &self.flush_signal
    }

    /// Shared rotation signal used to start a fresh paired transcript mid-session
    /// (for example when a push-to-talk dictation overlay session opens or closes).
    #[must_use]
    pub fn rotate_signal(&self) -> &Arc<TranscriptRotateSignal> {
        &self.rotate_signal
    }

    /// Lock the shared studio projection.
    ///
    /// # Panics
    ///
    /// Panics only if a previous holder panicked while mutating studio state.
    pub fn lock(&self) -> MutexGuard<'_, StudioData> {
        self.studio.lock().expect("studio data lock poisoned")
    }

    /// Whether a worker thread is still running.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.thread.is_some()
    }

    /// Whether live models are resident in memory (either in the embedded daemon's shared
    /// model host or in Studio's non-daemon fallback cache) even if the microphone is closed.
    #[must_use]
    pub fn models_loaded(&self) -> bool {
        self.daemon
            .as_ref()
            .is_some_and(|daemon| daemon.has_loaded_models())
            || self.model_cache.is_loaded()
    }

    /// Whether Studio's standalone non-daemon fallback cache holds resident models.
    #[must_use]
    pub fn has_local_cached_models(&self) -> bool {
        self.model_cache.is_loaded()
    }

    /// Remaining time before idle models unload, or `None` when not applicable
    /// (for example while Studio or another daemon session/job is active).
    #[must_use]
    pub fn idle_unload_remaining(&self, idle_timeout: Duration) -> Option<Duration> {
        if self.is_running()
            || !self.models_loaded()
            || self
                .daemon
                .as_ref()
                .is_some_and(|daemon| daemon.has_model_work())
        {
            return None;
        }
        let last_activity_at = self.last_activity_at?;
        Some(idle_timeout.saturating_sub(last_activity_at.elapsed()))
    }

    /// Whether automatic idle model unloading should trigger now.
    #[must_use]
    pub fn is_idle_unload_due(&self, idle_timeout: Option<Duration>) -> bool {
        let Some(idle_timeout) = idle_timeout else {
            return false;
        };
        if self.is_running()
            || !self.models_loaded()
            || self
                .daemon
                .as_ref()
                .is_some_and(|daemon| daemon.has_model_work())
        {
            return false;
        }
        self.last_activity_at
            .is_some_and(|last| last.elapsed() >= idle_timeout)
    }

    /// Reset the inactivity timer (for example after an idle unload was deferred by concurrent work).
    pub fn touch_activity(&mut self) {
        self.last_activity_at = Some(Instant::now());
    }

    /// Clear Studio's displayed model residency badges and inactivity timer after models unload.
    pub fn mark_models_unloaded(&mut self) {
        let mut data = self.lock();
        data.whisper = ModelStatus::Unknown;
        data.phone = ModelStatus::Unknown;
        data.vad = ModelStatus::Unknown;
        drop(data);
        self.last_activity_at = None;
    }

    /// Drop only Studio's non-daemon fallback cache when capture is stopped.
    #[must_use]
    pub fn unload_local_models(&mut self) -> bool {
        if self.is_running() {
            return false;
        }
        let unloaded = self.model_cache.unload();
        if unloaded {
            self.mark_models_unloaded();
            tracing::info!("Unloaded standalone Studio fallback models");
        }
        unloaded
    }

    /// Drop resident models (shared daemon models and any local fallback cache) when idle.
    ///
    /// Returns `true` when at least one model was unloaded.
    #[must_use]
    pub fn unload_models(&mut self) -> bool {
        if self.is_running() {
            return false;
        }
        let local_unloaded = self.model_cache.unload();
        let shared_unloaded = self
            .daemon
            .as_ref()
            .is_some_and(|daemon| daemon.unload_idle_models().unwrap_or(false));
        let unloaded = local_unloaded || shared_unloaded;
        if unloaded {
            self.mark_models_unloaded();
            tracing::info!("Unloaded live models");
        }
        unloaded
    }

    /// Attempt to start live microphone capture immediately on GUI launch.
    ///
    /// Falls back gracefully to idle with a non-fatal notice if no microphone is
    /// available or if capture/model setup cannot start, rather than failing launch.
    pub fn auto_start(
        &mut self,
        devices: &DeviceInventory,
        diagnostics: &DiagnosticsInfo,
        settings: &mut SessionSettings,
    ) {
        if self.is_running() {
            return;
        }
        if settings.listen_only_in_overlay {
            if let Some(mode) = select_auto_start_mode(settings.mode, diagnostics) {
                settings.mode = mode;
            }
            return;
        }
        if devices.microphones.is_empty() {
            let mut data = self.lock();
            data.startup_notice =
                Some("No microphone detected. Connect a microphone and press Start.".to_owned());
            return;
        }
        let Some(mode) = select_auto_start_mode(settings.mode, diagnostics) else {
            let mut data = self.lock();
            data.startup_notice = Some(
                "No local speech model found. Check the word model in Settings or prepare a phone model, then press Start."
                    .to_owned(),
            );
            return;
        };
        settings.mode = mode;
        if let Err(error) = self.start(settings) {
            tracing::warn!(error = %error, "Auto-start capture deferred to idle");
            let mut data = self.lock();
            data.startup_notice = Some(format!("Microphone capture did not auto-start: {error}"));
        }
    }

    fn check_start(&self, private: bool) -> Result<(), String> {
        if self.recovery_busy() {
            return Err("Wait for recovery to finish before starting capture.".into());
        }
        if self.capture_disabled {
            return Err("Capture disabled for this launch.".into());
        }
        if self.is_running() {
            return Err("a live session is already running".to_owned());
        }
        if self.recovery(private).high() {
            return Err("Recovery queue full. Flush the pending files before resuming.".into());
        }
        Ok(())
    }

    /// Start a live microphone (and optional computer-audio) session.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic when a model cannot be resolved, the selected mode
    /// has no usable model, or the worker thread cannot be spawned.
    pub fn start(&mut self, settings: &SessionSettings) -> Result<(), String> {
        self.check_start(settings.private)?;
        let (engine, model, cuda) = if settings.mode.includes_words() {
            Profile::live_words(&self.app_home, &self.cache_home, None, None)
                .map_err(|error| format!("{error:#}"))?
        } else {
            let detector = Profile::optional_vad(&self.app_home, &self.cache_home, None)
                .map_err(|error| format!("{error:#}"))?;
            (SpeechEngine::Whisper, detector, self.cuda)
        };
        let recognition = match settings.mode {
            StudioMode::Words => Recognition::Words,
            StudioMode::Phonemes => Recognition::Phonemes(
                PhoneModelDir::resolve(&self.app_home, None)
                    .map_err(|error| format!("{error:#}"))?,
            ),
            StudioMode::WordsAndPhonemes => Recognition::WordsAndPhonemes(
                PhoneModelDir::resolve(&self.app_home, None)
                    .map_err(|error| format!("{error:#}"))?,
            ),
            StudioMode::MonitorOnly => Recognition::MonitorOnly,
        };
        self.apply_playback(settings);
        let token = CancellationToken::new();
        let (captures, daemon_event_mirror) = self.build_capture_inputs(settings, &token)?;
        let (home, directory) = settings.destination(&self.app_home);
        let labels = settings.labels();
        let studio_transcript_dir = if (settings.keep_transcripts || settings.keep_recording)
            && !recognition.is_monitor_only()
        {
            let path = match &directory {
                TranscriptDirectory::Default => home.file_path("transcripts"),
                TranscriptDirectory::Custom(path) if path.is_absolute() => path.clone(),
                TranscriptDirectory::Custom(_) => {
                    return Err("Choose an absolute transcript folder before starting.".into());
                }
            };
            Some((path, labels.clone()))
        } else {
            None
        };
        let recovery = self.recovery(settings.private);
        self.token = Some(token.clone());
        let studio = Arc::clone(&self.studio);
        let flush_signal = Arc::clone(&self.flush_signal);
        let rotate_signal = Arc::clone(&self.rotate_signal);
        rotate_signal.clear();
        let utterance_sequence = Arc::clone(&self.utterance_sequence);
        let model_cache = Arc::clone(&self.model_cache);
        let daemon = self.daemon.clone();
        let chunk_ms = settings.chunk_ms;
        let keep_recording = settings.keep_recording;
        let store = RecordingStore::new(home.as_ref());
        let recognition_name = settings.mode.label();
        let mut data = self.lock();
        if data.private != settings.private {
            data.new_document();
        }
        data.private = settings.private;
        if settings.private {
            data.dot_tracking_after_drop = false;
        }
        utterance_sequence.fetch_max(data.next_utterance_seq, Ordering::Relaxed);
        data.labels = settings.computer_audio.then_some(labels);
        data.active_transcript = None;
        data.active_detailed_transcript = None;
        data.word_engine = engine;
        data.remote_finals = false;
        data.mark_starting(settings.mode);
        drop(data);
        let thread = spawn_live_session_thread(LiveSessionThreadConfig {
            recovery,
            engine,
            token,
            studio,
            flush_signal,
            rotate_signal,
            utterance_sequence,
            model_cache,
            daemon,
            cuda,
            chunk_ms,
            keep_recording,
            studio_transcript_dir,
            store,
            model,
            recognition,
            recognition_name,
            captures,
            daemon_event_mirror,
        })?;
        self.thread = Some(thread);
        self.last_activity_at = Some(Instant::now());
        Ok(())
    }

    fn build_capture_inputs(
        &self,
        settings: &SessionSettings,
        session_token: &CancellationToken,
    ) -> Result<(Vec<CaptureInput<'static>>, Option<DaemonEventMirror>), String> {
        let (mic_capture, daemon_event_mirror) = if let Some(daemon) = &self.daemon {
            let lease = daemon
                .multiplexer()
                .acquire_session(
                    MicDeviceKey::new(settings.microphone.clone()),
                    MicSessionKind::Studio,
                    "Studio",
                    settings.mode.label(),
                )
                .map_err(|error| format!("{error:#}"))?;
            let mirror = (
                lease.session_id(),
                lease.event_sender(),
                Arc::clone(daemon.multiplexer()),
            );
            (
                CaptureInput::from_multiplexed_lease(lease, Some(session_token.clone())),
                (!settings.private).then_some(mirror),
            )
        } else {
            (
                CaptureInput::device(
                    LiveAudioSource::Microphone,
                    settings.microphone.clone(),
                    None,
                ),
                None,
            )
        };
        Ok((
            vec![
                mic_capture,
                CaptureInput::switchable_playback(Arc::clone(&self.playback)),
            ],
            daemon_event_mirror,
        ))
    }

    /// Request a graceful stop; queued windows still drain on the worker.
    pub fn stop(&mut self) {
        if let Some(token) = &self.token {
            token.request_cancel("Studio stop requested");
        }
        if let Ok(mut data) = self.studio.lock()
            && data.session.is_active()
        {
            data.session = SessionStatus::Draining;
        }
    }

    /// Reap a finished worker thread and synchronize activity timestamps with shared daemon work.
    pub fn poll(&mut self) {
        self.recovery_task.poll();
        let daemon_busy = self
            .daemon
            .as_ref()
            .is_some_and(|daemon| daemon.has_model_work());
        if self.is_running()
            || daemon_busy
            || (self.models_loaded() && self.last_activity_at.is_none())
        {
            self.last_activity_at = Some(Instant::now());
        } else if !self.models_loaded() {
            self.last_activity_at = None;
        }
        let finished = self.thread.as_ref().is_some_and(JoinHandle::is_finished);
        if finished {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            self.token = None;
            self.last_activity_at = Some(Instant::now());
        }
    }

    /// Unload resident models once the configured idle timeout has elapsed.
    pub fn poll_idle_unload(&mut self, idle_timeout: Option<Duration>) {
        if !self.is_idle_unload_due(idle_timeout) {
            return;
        }
        if let Some(idle_timeout) = idle_timeout
            && self.unload_models()
        {
            tracing::info!(
                idle_minutes = idle_timeout.as_secs() / 60,
                "Unloaded live models after inactivity"
            );
        }
    }

    /// Cancel and wait briefly for the worker during window close.
    pub fn shutdown(&mut self, timeout: Duration) {
        self.stop();
        let deadline = Instant::now() + timeout;
        while self
            .thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.poll();
    }
}

impl Drop for SessionController {
    fn drop(&mut self) {
        if let Some(token) = &self.token {
            token.request_cancel("Studio window closed");
        }
    }
}

type DaemonEventMirror = (
    crate::daemon::SessionId,
    BroadcastSender<SessionEvent>,
    Arc<crate::daemon::MicrophoneMultiplexer>,
);

struct LiveSessionThreadConfig {
    recovery: Arc<RecoveryQueue>,
    engine: SpeechEngine,
    token: CancellationToken,
    studio: Arc<Mutex<StudioData>>,
    flush_signal: Arc<SpeechFlushSignal>,
    rotate_signal: Arc<TranscriptRotateSignal>,
    utterance_sequence: Arc<AtomicU64>,
    model_cache: Arc<LiveModelCache>,
    daemon: Option<Arc<DaemonHost>>,
    cuda: CudaWhisperOptions,
    chunk_ms: MicrophoneChunkMilliseconds,
    keep_recording: bool,
    studio_transcript_dir: Option<(PathBuf, [String; 2])>,
    store: RecordingStore,
    model: WhisperModelDir,
    recognition: Recognition,
    recognition_name: &'static str,
    captures: Vec<CaptureInput<'static>>,
    daemon_event_mirror: Option<DaemonEventMirror>,
}

fn mirror_studio_telemetry_to_daemon(
    session_id: crate::daemon::SessionId,
    sender: &BroadcastSender<SessionEvent>,
    mux: &Arc<crate::daemon::MicrophoneMultiplexer>,
    event: &LiveTelemetryEvent,
) {
    match event {
        LiveTelemetryEvent::WindowTranscribed {
            local_only: false,
            source,
            started_at,
            words,
            phonemes,
            ..
        } => {
            let text = words
                .iter()
                .map(|(_, line)| line.trim())
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let ipa = phonemes
                .iter()
                .map(|(_, line)| line.trim())
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if !text.is_empty() || !ipa.is_empty() {
                let _ = sender.send(SessionEvent::Utterance {
                    session_id: session_id.to_string(),
                    timestamp: started_at.to_rfc3339_opts(SecondsFormat::Millis, true),
                    text,
                    phonemes: (!ipa.is_empty()).then_some(ipa),
                    is_playback: *source == LiveAudioSource::Playback,
                });
            }
        }
        LiveTelemetryEvent::AudioLevel {
            source: LiveAudioSource::Microphone,
            peak,
            rms,
            ..
        } if sender.receiver_count() > 0 => {
            let _ = sender.send(SessionEvent::AudioLevel {
                session_id: session_id.to_string(),
                peak_permille: linear_to_permille(*peak),
                rms_permille: linear_to_permille(*rms),
            });
        }
        LiveTelemetryEvent::StudioTranscriptOpened {
            plain_path,
            detailed_path,
        } => {
            mux.set_session_transcript_paths(
                session_id,
                Some(plain_path.display().to_string()),
                Some(detailed_path.display().to_string()),
            );
        }
        _ => {}
    }
}

fn linear_to_permille(amplitude: f32) -> u16 {
    let clamped = if amplitude.is_finite() {
        amplitude.clamp(0.0, 1.0)
    } else {
        0.0
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped [0.0, 1.0] * 1000 fits in 0..=1000 u16"
    )]
    let permille = (clamped * 1000.0).round() as u16;
    permille.min(1000)
}

fn spawn_live_session_thread(config: LiveSessionThreadConfig) -> Result<JoinHandle<()>, String> {
    std::thread::Builder::new()
        .name("studio-live-session".to_owned())
        .spawn(move || {
            let telemetry_studio = Arc::clone(&config.studio);
            let event_mirror = config.daemon_event_mirror;
            let telemetry: LiveTelemetrySink = Arc::new(move |event| {
                if let Some((session_id, sender, mux)) = &event_mirror {
                    mirror_studio_telemetry_to_daemon(*session_id, sender, mux, &event);
                }
                apply_event(&telemetry_studio, event);
            });
            let options = LiveTranscriptionOptions {
                recovery: Some(config.recovery),
                engine: config.engine,
                cuda: config.cuda,
                chunk_ms: config.chunk_ms,
                keep_recording: config.keep_recording,
                inactivity: None,
                transcript_file: None,
                studio_transcript_dir: config.studio_transcript_dir,
                telemetry: Some(telemetry),
                flush_signal: Some(Arc::clone(&config.flush_signal)),
                rotate_signal: Some(Arc::clone(&config.rotate_signal)),
                utterance_sequence: Some(Arc::clone(&config.utterance_sequence)),
            };
            tracing::info!(
                mode = config.recognition_name,
                "Studio live session starting"
            );
            let result = config.token.with_scope(|cancellation| {
                if let Some(daemon) = &config.daemon {
                    run_live_session_with_shared_scheduler(
                        &config.store,
                        &config.model,
                        &config.recognition,
                        &options,
                        &cancellation,
                        config.captures,
                        &mut std::io::sink(),
                        daemon.scheduler(),
                    )
                } else {
                    run_live_session_with_cache(
                        &config.store,
                        &config.model,
                        &config.recognition,
                        &options,
                        &cancellation,
                        config.captures,
                        &mut std::io::sink(),
                        Some(config.model_cache.as_ref()),
                    )
                }
            });
            config.flush_signal.clear_recorders();
            config.rotate_signal.clear();
            match result {
                Ok(()) => tracing::info!("Studio live session stopped"),
                Err(error) => {
                    let message = format!("{error:#}");
                    tracing::error!(error = %message, "Studio live session failed");
                    if let Ok(mut data) = config.studio.lock() {
                        data.last_error = Some(message);
                    }
                }
            }
            let models_cached = config.daemon.as_ref().map_or_else(
                || config.model_cache.is_loaded(),
                |daemon| daemon.has_loaded_models(),
            );
            if let Ok(mut data) = config.studio.lock() {
                data.active_transcript = None;
                data.active_detailed_transcript = None;
                data.session = SessionStatus::Idle;
                data.word_previews = Default::default();
                data.saving_text = None;
                data.speech_active = false;
                data.vad_probability = None;
                data.queue.draining = false;
                data.queue.remaining_windows = 0;
                data.settle_model_statuses(models_cached);
            }
        })
        .map_err(|error| format!("could not start the live session thread: {error}"))
}

fn select_auto_start_mode(
    preferred: StudioMode,
    diagnostics: &DiagnosticsInfo,
) -> Option<StudioMode> {
    let has_words = diagnostics.word_model.is_ok();
    let has_phone = diagnostics.phone_model.is_ok();
    match preferred {
        StudioMode::WordsAndPhonemes => {
            if has_words && has_phone {
                Some(StudioMode::WordsAndPhonemes)
            } else if has_words {
                Some(StudioMode::Words)
            } else if has_phone {
                Some(StudioMode::Phonemes)
            } else {
                None
            }
        }
        StudioMode::Words => has_words.then_some(StudioMode::Words),
        StudioMode::Phonemes => has_phone.then_some(StudioMode::Phonemes),
        StudioMode::MonitorOnly => Some(StudioMode::MonitorOnly),
    }
}

fn apply_event(studio: &Arc<Mutex<StudioData>>, event: LiveTelemetryEvent) {
    if let Ok(mut data) = studio.lock() {
        data.apply(event);
    }
}

/// Model paths and device facts for the diagnostics view.
#[derive(Clone, Debug)]
pub struct DiagnosticsInfo {
    pub word_engine: SpeechEngine,
    pub word_model: Result<PathBuf, String>,
    pub phone_model: Result<PathBuf, String>,
    pub vad_present: bool,
    pub cuda_label: String,
}

impl DiagnosticsInfo {
    pub(super) fn apply_package(&mut self, package: &crate::speech::PackageStatus) {
        self.word_engine = package.engine;
        self.word_model = match &package.error {
            Some(error) => Err(error.clone()),
            None => Ok(PathBuf::from(&package.directory)),
        };
        self.vad_present = package.vad_present;
        self.cuda_label = format!(
            "Words on {} · optional PhoneticXeus on CUDA 0",
            package.device
        );
    }

    /// Resolve the current model locations without loading them.
    #[must_use]
    pub fn collect(app_home: &AppHome, cache_home: &CacheHome, cuda: CudaWhisperOptions) -> Self {
        let selected = Profile::resolve(app_home, cache_home, None, None);
        let word_engine = selected
            .as_ref()
            .map_or(SpeechEngine::Whisper, |p| p.engine);
        let effective = selected
            .as_ref()
            .ok()
            .and_then(|p| p.apply_device(cuda).ok())
            .unwrap_or(cuda);
        let word_model = selected
            .and_then(|profile| {
                profile.validate()?;
                Ok(profile.dir)
            })
            .map_err(|error| format!("{error:#}"));
        let phone_model = PhoneModelDir::resolve(app_home, None)
            .map(|dir| dir.to_path_buf())
            .map_err(|error| format!("{error:#}"));
        let vad_present = word_model.as_ref().is_ok_and(|path| {
            word_engine == SpeechEngine::Tinyasr || path.join(SPEECH_MODEL_DIRECTORY).exists()
        });
        Self {
            word_engine,
            word_model,
            phone_model,
            vad_present,
            cuda_label: if word_engine == SpeechEngine::Tinyasr {
                "TinyASR on CPU · optional PhoneticXeus on CUDA 0".into()
            } else {
                format!(
                    "Whisper on CUDA {} · TF32 {} · batch {}",
                    effective.device, effective.tf32, effective.batch_size
                )
            },
        }
    }
}

#[cfg(test)]
mod appendix_tests;

/// Shared log buffer used by the studio event log and timeline.
#[must_use]
pub fn studio_log_buffer() -> LogBuffer {
    shared_log_buffer()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::RecordingId;
    use std::time::SystemTime;

    #[test]
    fn draft_only_changes_preview_and_clears_on_stop() {
        let mut data = StudioData::default();
        data.mark_starting(StudioMode::Words);
        let original = data.active_document_id;
        for text in ["a test", "a text", "a third draft"] {
            data.apply(LiveTelemetryEvent::WordPreview {
                source: LiveAudioSource::Microphone,
                text: text.into(),
            });
            assert_eq!(data.word_previews[0], text);
            assert_eq!(data.word_previews[1].len(), 0);
            assert!(data.active_document().is_empty());
            assert_eq!(data.active_document_id, original);
            assert_eq!(data.sharing_status(), (false, 0));
        }
        data.apply(LiveTelemetryEvent::SessionStopped);
        data.apply(LiveTelemetryEvent::WordPreview {
            source: LiveAudioSource::Microphone,
            text: "late".into(),
        });
        assert!(data.word_previews.iter().all(String::is_empty));
        assert!(data.active_document().is_empty());
        assert_eq!(data.sharing_status(), (false, 0));
    }

    #[test]
    fn private_destination_isolates_both_stores_without_changing_custom_folder() {
        let home = AppHome(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()));
        let custom = TranscriptDirectory::Custom(home.join("custom"));
        let mut settings = SessionSettings {
            private: true,
            transcript_directory: custom.clone(),
            mic_label: " Me ".into(),
            system_label: "bad\nlabel".into(),
            ..SessionSettings::default()
        };
        let (root, dir) = settings.destination(&home);
        assert_eq!(dir, TranscriptDirectory::Default);
        let id = RecordingId::new();
        assert_eq!(
            RecordingStore::new(root.as_ref()).recording_dir(id),
            home.join("private/recordings").join(id.to_string())
        );
        let (paths, plain_file, detailed_file) = dir.create_pair(&root).unwrap();
        drop((plain_file, detailed_file));
        assert_eq!(
            paths.plain.parent().unwrap(),
            home.join("private/transcripts")
        );
        assert_eq!(
            paths.detailed.parent().unwrap(),
            home.join("private/transcripts")
        );
        assert_eq!(settings.labels(), ["Me", "System"]);
        settings.private = false;
        assert_eq!(settings.destination(&home), (home.clone(), custom));
        std::fs::remove_dir_all(home.as_ref()).unwrap();
    }
    fn level(studio: &mut StudioData, at: DateTime<Utc>, silent_secs: f32) {
        studio.apply(LiveTelemetryEvent::AudioLevel {
            source: LiveAudioSource::Microphone,
            captured_at: at,
            sample_rate_hz: 48_000,
            peak: 0.1,
            rms: 0.05,
            peak_dbfs: -20.0,
            rms_dbfs: -26.0,
            vad_probability: Some(0.8),
            speech_active: true,
            waveform_peaks: vec![0.1, 0.2],
            queued_capture_secs: 0.25,
            silent_secs,
        });
    }

    #[test]
    fn level_history_is_bounded_and_tracks_silence() {
        let mut studio = StudioData::default();
        let now = Utc::now();
        level(&mut studio, now, 0.0);
        level(&mut studio, now + TimeDelta::seconds(20), 4.0);
        assert_eq!(studio.levels.len(), 1);
        assert!(studio.mic_silent());
        assert!((studio.queue.queued_capture_secs - 0.25).abs() < f32::EPSILON);
    }

    #[test]
    #[cfg(feature = "dot")]
    fn pending_results_are_visible_locally_but_never_auto_queued_or_marked_for_replay() {
        let mut studio = StudioData::default();
        let wall = Utc::now();
        let now = Instant::now();
        assert!(studio.dot_batches.arm(
            now.checked_sub(Duration::from_secs(7)).unwrap(),
            (wall - TimeDelta::seconds(7)).timestamp_micros(),
        ));
        let recording_id = RecordingId::new();
        studio.apply(LiveTelemetryEvent::WindowRecognized {
            recording_id,
            text: "interim fixture".into(),
        });
        assert_eq!(studio.saving_text.as_ref().unwrap().1, "interim fixture");
        assert_eq!(studio.active_document().utterances.len(), 0);
        studio.apply(LiveTelemetryEvent::WindowTranscribed {
            local_only: true,
            recording_id,
            utterance_seq: Some(5),
            source: LiveAudioSource::Microphone,
            started_at: wall - TimeDelta::seconds(1),
            duration_ms: 500,
            phones_ms: None,
            whisper_ms: Some(10),
            words: vec![(TimeDelta::zero(), "local fixture".into())],
            phonemes: vec![(TimeDelta::zero(), "tɛst".into())],
            wav_path: PathBuf::from("fixture.wav"),
            retained: false,
            queued_windows: 0,
            unprocessed_secs: 0.0,
        });
        assert!(studio.saving_text.is_none());
        let last = studio.active_document().utterances.last().unwrap();
        assert_eq!(last.words, "local fixture");
        assert_eq!(last.dot_state, UtteranceDotState::NotTargeted);
        assert!(last.detailed_transcript_path.is_none());
        studio.dot_batches.flush();
        assert!(studio.dot_batches.next_batch().is_none());
        assert_eq!(studio.collect_unsent_dot_utterances().len(), 0);
    }

    #[test]
    #[cfg(feature = "dot")]
    fn dot_sharing_projects_only_new_microphone_words() {
        let mut studio = StudioData::default();
        let wall = Utc::now();
        let now = Instant::now();
        let arm_wall = wall - TimeDelta::seconds(7);
        assert!(studio.dot_batches.arm(
            now.checked_sub(Duration::from_secs(7)).unwrap(),
            arm_wall.timestamp_micros(),
        ));
        let event = |source, started_at, words: &str| LiveTelemetryEvent::WindowTranscribed {
            local_only: false,
            recording_id: RecordingId::new(),
            utterance_seq: None,
            source,
            started_at,
            duration_ms: 250,
            phones_ms: None,
            whisper_ms: None,
            words: vec![(TimeDelta::zero(), words.to_owned())],
            phonemes: vec![(TimeDelta::zero(), "fixture ipa".to_owned())],
            wav_path: PathBuf::from("fixture.wav"),
            retained: false,
            queued_windows: 0,
            unprocessed_secs: 0.0,
        };
        let eligible = wall - TimeDelta::seconds(1);
        studio.apply(event(
            LiveAudioSource::Playback,
            eligible,
            "fixture playback",
        ));
        studio.apply(event(
            LiveAudioSource::Microphone,
            arm_wall - TimeDelta::seconds(1),
            "fixture prearm",
        ));
        studio.private = true;
        studio.apply(event(
            LiveAudioSource::Microphone,
            eligible,
            "fixture private",
        ));
        studio.private = false;
        studio.apply(event(
            LiveAudioSource::Microphone,
            eligible,
            "fixture eligible words",
        ));
        studio.dot_batches.tick(now + Duration::from_secs(6));
        assert_eq!(
            studio.dot_batches.next_batch().unwrap().text,
            "fixture eligible words"
        );
        assert!(studio.dot_batches.next_batch().is_none());
    }

    #[test]
    #[cfg(feature = "dot")]
    fn dot_out_of_order_microphone_windows_keep_their_own_ipa() {
        use crate::transcript::TranscriptTextMode;
        let mut studio = StudioData::default();
        let wall = Utc::now();
        let now = Instant::now();
        let since = wall - TimeDelta::seconds(7);
        studio.dot_batches.configure(DeliveryOptions {
            continuous: true,
            text_mode: TranscriptTextMode::WordsAndIpa,
            ..Default::default()
        });
        assert!(studio.dot_batches.arm(
            now.checked_sub(Duration::from_secs(7)).unwrap(),
            since.timestamp_micros()
        ));
        for (source, age, words, ipa) in [
            (LiveAudioSource::Microphone, 1, "two", "tuː"),
            (LiveAudioSource::Microphone, 2, "one", "wʌn"),
            (LiveAudioSource::Microphone, 2, "", "orphan"),
            (LiveAudioSource::Playback, 1, "system", "excluded"),
        ] {
            studio.apply(LiveTelemetryEvent::WindowTranscribed {
                local_only: false,
                recording_id: RecordingId::new(),
                utterance_seq: None,
                source,
                started_at: wall - TimeDelta::seconds(age),
                duration_ms: 200,
                phones_ms: Some(10),
                whisper_ms: Some(10),
                words: vec![(TimeDelta::zero(), words.to_owned())],
                phonemes: vec![(TimeDelta::zero(), ipa.to_owned())],
                wav_path: PathBuf::from("fixture.wav"),
                retained: false,
                queued_windows: 0,
                unprocessed_secs: 0.0,
            });
            assert!(studio.latest_dot_words(wall).is_none());
            let expected = (!words.is_empty() && words != "system")
                .then(|| (words.to_owned(), ipa.to_owned()));
            assert_eq!(studio.latest_dot_words(since), expected);
        }
        studio.dot_batches.flush();
        assert_eq!(
            studio.dot_batches.next_batch().unwrap().text,
            "two\nIPA: tuː\none\nIPA: wʌn"
        );
        assert!(studio.dot_batches.next_batch().is_none());
    }

    #[test]
    fn window_events_update_status_queue_and_timeline() {
        let mut studio = StudioData::default();
        let id = RecordingId::new();
        let started = Utc::now();
        studio.apply(LiveTelemetryEvent::WindowQueued {
            recording_id: id,
            source: LiveAudioSource::Microphone,
            started_at: started,
            duration_ms: 1_500,
            peak_dbfs: -12.0,
            wav_path: PathBuf::from("window.wav"),
            queued_windows: 2,
            unprocessed_secs: 3.0,
        });
        assert_eq!(studio.queue.queued_windows, 2);
        assert!(studio.timeline.iter().any(|entry| matches!(
            &entry.kind,
            TimelineKind::AudioWindow(window) if window.window == id && window.wav_path.is_none()
        )));
        studio.apply(LiveTelemetryEvent::WindowTranscribed {
            local_only: false,
            recording_id: id,
            utterance_seq: None,
            source: LiveAudioSource::Microphone,
            started_at: started,
            duration_ms: 1_500,
            phones_ms: Some(10),
            whisper_ms: Some(20),
            words: vec![(TimeDelta::milliseconds(100), "hello".to_owned())],
            phonemes: vec![(TimeDelta::milliseconds(100), "həˈloʊ".to_owned())],
            wav_path: PathBuf::from("window.wav"),
            retained: true,
            queued_windows: 0,
            unprocessed_secs: 0.0,
        });
        let windows = studio
            .timeline
            .iter()
            .filter_map(|entry| match &entry.kind {
                TimelineKind::AudioWindow(window) => Some(window),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].status, AudioWindowStatus::Done);
        assert_eq!(windows[0].snippet, "hello");
        assert_eq!(windows[0].wav_path, Some(PathBuf::from("window.wav")));
        assert!(
            studio
                .timeline
                .iter()
                .any(|entry| matches!(entry.kind, TimelineKind::MicWords { .. }))
        );
        assert!(
            studio
                .timeline
                .iter()
                .any(|entry| matches!(entry.kind, TimelineKind::MicPhonemes { .. }))
        );
        assert_eq!(studio.active_document().utterances.len(), 1);
        assert_eq!(studio.active_document().utterances[0].words, "hello");
        assert_eq!(studio.active_document().utterances[0].phonemes, "həˈloʊ");
    }

    #[test]
    fn new_document_preserves_history_and_live_speech_appends_to_active_doc() {
        let mut studio = StudioData::default();
        let doc1 = studio.active_document_id;
        studio.append_utterance(TranscriptUtterance {
            utterance_seq: 1,
            speaker: None,
            at: Utc::now(),
            source: StudioSource::Microphone,
            words: "First thought".to_owned(),
            phonemes: String::new(),
            dot_state: UtteranceDotState::NotTargeted,
            detailed_transcript_path: None,
        });

        let doc2 = studio.new_document();
        assert_ne!(doc1, doc2);
        assert_eq!(studio.documents.len(), 2);
        assert_eq!(studio.active_document_id, doc2);
        assert_eq!(studio.viewing_document_id, doc2);
        assert!(studio.viewing_document().is_empty());

        // Clicking New document again while empty must not spawn duplicate blank docs.
        assert_eq!(studio.new_document(), doc2);
        assert_eq!(studio.documents.len(), 2);

        // Switch back to inspect Doc 1 while live dictation continues into Doc 2.
        assert!(studio.select_document(doc1));
        assert!(!studio.is_viewing_active_document());
        assert_eq!(
            studio.viewing_document().utterances[0].words,
            "First thought"
        );

        studio.append_utterance(TranscriptUtterance {
            utterance_seq: 2,
            speaker: None,
            at: Utc::now(),
            source: StudioSource::Microphone,
            words: "Second thought".to_owned(),
            phonemes: String::new(),
            dot_state: UtteranceDotState::NotTargeted,
            detailed_transcript_path: None,
        });
        assert_eq!(studio.viewing_document().utterances.len(), 1);
        assert_eq!(studio.active_document().utterances.len(), 1);
        assert_eq!(
            studio.active_document().utterances[0].words,
            "Second thought"
        );

        // Return to live and delete archived doc1 explicitly.
        studio.return_to_live_document();
        assert!(studio.is_viewing_active_document());
        assert!(studio.delete_document(doc1));
        assert_eq!(studio.documents.len(), 1);
        assert_eq!(studio.active_document_id, doc2);

        // Deleting the active document spawns a fresh empty live document.
        assert!(studio.delete_document(doc2));
        assert_eq!(studio.documents.len(), 1);
        assert_ne!(studio.active_document_id, doc2);
        assert!(studio.active_document().is_empty());
    }

    #[test]
    fn active_transcript_path_follows_the_writer_not_the_viewed_document() {
        let mut studio = StudioData::default();
        let doc1 = studio.active_document_id;
        studio.append_utterance(TranscriptUtterance {
            utterance_seq: 1,
            speaker: None,
            at: Utc::now(),
            source: StudioSource::Microphone,
            words: "fixture archive".into(),
            phonemes: String::new(),
            dot_state: UtteranceDotState::NotTargeted,
            detailed_transcript_path: None,
        });
        let doc2 = studio.new_document();
        assert!(studio.active_transcript.is_none());
        assert!(studio.active_detailed_transcript.is_none());
        let plain_path = PathBuf::from("20261223T071000Z.plain.txt");
        let detailed_path = PathBuf::from("20261223T071000Z.detailed.ndjson");
        studio.apply(LiveTelemetryEvent::StudioTranscriptOpened {
            plain_path: plain_path.clone(),
            detailed_path: detailed_path.clone(),
        });
        assert!(studio.select_document(doc1));
        assert_eq!(studio.active_document_id, doc2);
        assert_eq!(
            studio.active_transcript.as_deref(),
            Some(plain_path.as_path())
        );
        assert_eq!(
            studio.active_detailed_transcript.as_deref(),
            Some(detailed_path.as_path())
        );
        studio.apply(LiveTelemetryEvent::SessionStopped);
        assert!(studio.active_transcript.is_none());
        assert!(studio.active_detailed_transcript.is_none());
    }
    #[test]
    fn waveform_clock_pll_stays_monotonic_under_jitter_and_snaps_across_pauses() {
        let mut studio = StudioData::default();
        let t0 = Instant::now();
        let h0 = studio.push_waveform_peaks_at(&[0.2, 0.4], t0);
        assert_eq!(h0, t0);
        assert_eq!(studio.waveform_bins.len(), 2);
        assert!(studio.waveform_bins[0].at < studio.waveform_bins[1].at);

        // Simulated early OS callback jitter (arrives 4 ms early for a 10 ms batch).
        let h1 = studio.push_waveform_peaks_at(&[0.5, 0.3], t0 + Duration::from_millis(6));
        assert!(h1 > h0);
        assert!(
            studio.waveform_bins[2].at > studio.waveform_bins[1].at,
            "bins must remain strictly monotonic under negative jitter"
        );

        // Simulated 2-second capture pause snaps forward cleanly.
        let h2 = studio.push_waveform_peaks_at(&[0.8], t0 + Duration::from_secs(2));
        assert_eq!(h2, t0 + Duration::from_secs(2));
    }

    #[test]
    fn log_records_merge_in_timestamp_order() {
        let mut studio = StudioData::default();
        let now = SystemTime::now();
        let record = |offset, message: &str| LogRecord {
            timestamp: now + Duration::from_millis(offset),
            level: LogLevel::Info,
            target: Arc::from("studio"),
            message: Arc::from(message),
            fields: Vec::new(),
            spans: Vec::new(),
            file: None,
            line: None,
        };
        studio.push_log_record(&record(20, "second"));
        studio.push_log_record(&record(10, "first"));
        let messages = studio
            .timeline
            .iter()
            .filter_map(|entry| match &entry.kind {
                TimelineKind::Log { message, .. } => Some(message.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(messages, ["first", "second"]);
    }

    #[test]
    fn model_loading_progress_transitions_from_zero_through_ready_and_hides_when_complete() {
        let mut studio = StudioData::default();
        assert_eq!(studio.overall_loading_progress(), None);

        studio.mark_starting(StudioMode::WordsAndPhonemes);
        let initial = studio
            .overall_loading_progress()
            .expect("loading progress should be visible at startup");
        assert_eq!(initial.percent(), 0);

        studio.apply(LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Vad,
            stage: ModelLoadStage::Ready { elapsed_ms: 12 },
        });
        let after_vad = studio
            .overall_loading_progress()
            .expect("progress should remain visible while Whisper and PhoneticXeus load");
        assert_eq!(after_vad.percent(), 5);

        studio.apply(LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Whisper,
            stage: ModelLoadStage::Loading(ModelLoadProgress::from_fraction(
                0.5,
                "loading weights",
            )),
        });
        studio.apply(LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Phone,
            stage: ModelLoadStage::Loading(ModelLoadProgress::from_fraction(
                0.5,
                "loading weights",
            )),
        });
        let midway = studio
            .overall_loading_progress()
            .expect("progress should track midpoint");
        assert_eq!(midway.percent(), 52);
        assert!(midway.stage_label.contains("loading weights"));

        studio.apply(LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Whisper,
            stage: ModelLoadStage::Ready { elapsed_ms: 1_800 },
        });
        let after_whisper = studio
            .overall_loading_progress()
            .expect("progress should remain visible until PhoneticXeus finishes");
        assert_eq!(after_whisper.percent(), 77);
        assert!(after_whisper.stage_label.contains("PhoneticXeus"));

        studio.apply(LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Phone,
            stage: ModelLoadStage::Ready { elapsed_ms: 2_100 },
        });
        assert_eq!(
            studio.overall_loading_progress(),
            None,
            "loading progress indicator must hide once all active models are ready"
        );
    }

    #[test]
    fn auto_start_respects_overlay_only_privacy_mode() {
        let root = std::env::temp_dir().join(format!("studio-privacy-{}", uuid::Uuid::new_v4()));
        let mut controller = SessionController::new(
            AppHome(root.clone()),
            CacheHome(root),
            CudaWhisperOptions::default(),
        );
        let mut settings = SessionSettings {
            listen_only_in_overlay: true,
            ..SessionSettings::default()
        };
        let devices = DeviceInventory {
            microphones: vec![InputDevice {
                id: Some("mic".to_owned()),
                name: "Test microphone".to_owned(),
                is_default: true,
                sample_rate_hz: Some(48_000),
                channels: Some(1),
            }],
            ..DeviceInventory::default()
        };
        let diagnostics = DiagnosticsInfo {
            word_engine: SpeechEngine::Whisper,
            word_model: Ok(PathBuf::from("whisper")),
            phone_model: Ok(PathBuf::from("phone")),
            vad_present: true,
            cuda_label: "CUDA".to_owned(),
        };
        controller.auto_start(&devices, &diagnostics, &mut settings);
        assert!(!controller.is_running());
        assert_eq!(controller.lock().session, SessionStatus::Idle);
        assert_eq!(settings.mode, StudioMode::WordsAndPhonemes);
    }

    #[test]
    fn idle_cooldown_unloads_models_after_the_timeout() {
        let root = std::env::temp_dir().join(format!("studio-idle-{}", uuid::Uuid::new_v4()));
        let mut controller = SessionController::new(
            AppHome(root.clone()),
            CacheHome(root),
            CudaWhisperOptions::default(),
        );
        controller.model_cache.load_for_test();
        let timeout = Duration::from_mins(15);
        controller.last_activity_at = Some(
            Instant::now()
                .checked_sub(Duration::from_mins(14))
                .expect("clock supports fourteen minutes"),
        );
        let remaining = controller
            .idle_unload_remaining(timeout)
            .expect("warm models should expose a cooldown");
        assert!(remaining > Duration::ZERO && remaining <= Duration::from_secs(60));

        controller.last_activity_at = Some(
            Instant::now()
                .checked_sub(Duration::from_mins(16))
                .expect("clock supports sixteen minutes"),
        );
        assert_eq!(
            controller.idle_unload_remaining(timeout),
            Some(Duration::ZERO)
        );
        controller.poll_idle_unload(Some(timeout));
        assert!(!controller.models_loaded());
        assert_eq!(controller.lock().whisper, ModelStatus::Unknown);
        assert_eq!(controller.lock().phone, ModelStatus::Unknown);
        assert_eq!(controller.lock().vad, ModelStatus::Unknown);
    }

    #[test]
    fn auto_start_falls_back_gracefully_without_microphone_or_models() {
        let root = std::env::temp_dir().join(format!("studio-autostart-{}", uuid::Uuid::new_v4()));
        let mut controller = SessionController::new(
            AppHome(root.clone()),
            CacheHome(root),
            CudaWhisperOptions::default(),
        );
        let mut settings = SessionSettings::default();
        let no_devices = DeviceInventory::default();
        let ready_diag = DiagnosticsInfo {
            word_engine: SpeechEngine::Whisper,
            word_model: Ok(PathBuf::from("whisper")),
            phone_model: Ok(PathBuf::from("phone")),
            vad_present: true,
            cuda_label: "CUDA".to_owned(),
        };
        controller.auto_start(&no_devices, &ready_diag, &mut settings);
        assert!(!controller.is_running());
        assert_eq!(controller.lock().session, SessionStatus::Idle);
        assert!(
            controller
                .lock()
                .startup_notice
                .as_deref()
                .is_some_and(|msg| msg.contains("No microphone")),
            "missing microphone should record a clear non-fatal notice"
        );

        let whisper_only = DiagnosticsInfo {
            word_engine: SpeechEngine::Whisper,
            word_model: Ok(PathBuf::from("whisper")),
            phone_model: Err("missing".to_owned()),
            vad_present: false,
            cuda_label: "CUDA".to_owned(),
        };
        assert_eq!(
            select_auto_start_mode(StudioMode::WordsAndPhonemes, &whisper_only),
            Some(StudioMode::Words)
        );
        let no_models = DiagnosticsInfo {
            word_engine: SpeechEngine::Whisper,
            word_model: Err("missing".to_owned()),
            phone_model: Err("missing".to_owned()),
            vad_present: false,
            cuda_label: "CUDA".to_owned(),
        };
        assert_eq!(
            select_auto_start_mode(StudioMode::WordsAndPhonemes, &no_models),
            None
        );
    }

    #[test]
    fn audio_level_history_stays_bounded_across_backward_wall_clock_jumps() {
        let mut studio = StudioData::default();
        let future_wall_clock = Utc::now() + TimeDelta::hours(2);
        let current_wall_clock = Utc::now();

        studio.apply(LiveTelemetryEvent::AudioLevel {
            source: LiveAudioSource::Microphone,
            captured_at: future_wall_clock,
            sample_rate_hz: 48_000,
            peak: 0.25,
            rms: 0.1,
            peak_dbfs: -12.0,
            rms_dbfs: -20.0,
            vad_probability: None,
            speech_active: false,
            waveform_peaks: vec![0.25],
            queued_capture_secs: 0.0,
            silent_secs: 0.0,
        });

        for index in 0..(LEVEL_MAX_SAMPLES + 128) {
            let offset_ms = i64::try_from(index).unwrap_or(0);
            studio.apply(LiveTelemetryEvent::AudioLevel {
                source: LiveAudioSource::Microphone,
                captured_at: current_wall_clock - TimeDelta::milliseconds(offset_ms),
                sample_rate_hz: 48_000,
                peak: 0.2,
                rms: 0.1,
                peak_dbfs: -14.0,
                rms_dbfs: -20.0,
                vad_probability: None,
                speech_active: false,
                waveform_peaks: vec![0.2],
                queued_capture_secs: 0.0,
                silent_secs: 0.0,
            });
        }

        assert!(
            studio.levels.len() <= LEVEL_MAX_SAMPLES,
            "levels grew to {} beyond safety cap {LEVEL_MAX_SAMPLES}",
            studio.levels.len()
        );
    }

    #[test]
    fn waveform_peaks_sanitize_non_finite_samples() {
        let mut studio = StudioData::default();
        let now = Instant::now();
        studio.push_waveform_peaks_at(
            &[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.5, 0.4],
            now,
        );
        let peaks: Vec<f32> = studio.waveform_bins.iter().map(|bin| bin.peak).collect();
        assert_eq!(peaks, vec![0.0, 0.0, 0.0, 1.0, 0.4]);
    }

    #[tokio::test]
    async fn daemon_backed_session_controller_shares_residency_without_populating_local_cache() {
        use crate::daemon::CapturedAudioChunk;
        use crate::daemon::MicCaptureDriver;

        struct SilentDriver;
        impl MicCaptureDriver for SilentDriver {
            fn start_capture(
                &self,
                _device_key: MicDeviceKey,
                cancellation: CancellationToken,
                publish: crate::daemon::AudioChunkPublisher,
            ) -> eyre::Result<JoinHandle<()>> {
                Ok(std::thread::spawn(move || {
                    while !cancellation.is_cancelled() {
                        publish(CapturedAudioChunk {
                            samples: Arc::from([0.0_f32; 160]),
                            sample_rate: 16_000,
                            captured_at: Utc::now(),
                        });
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }))
            }
        }

        let root = tempfile::tempdir().expect("tempdir");
        let app_home = AppHome(root.path().join("app"));
        let cache_home = CacheHome(root.path().join("cache"));
        let daemon = DaemonHost::start_with_driver(
            app_home.clone(),
            cache_home.clone(),
            15,
            CancellationToken::new(),
            Arc::new(SilentDriver),
        )
        .await
        .expect("start daemon host");

        let mut controller = SessionController::with_daemon(
            app_home,
            cache_home,
            CudaWhisperOptions::default(),
            Arc::clone(&daemon),
        );
        assert!(!controller.models_loaded());
        assert!(!controller.has_local_cached_models());

        // Populate SharedModelHost directly (simulating Whisper loaded by Studio or CTMP).
        daemon
            .scheduler()
            .run_when_idle(|model_host| {
                model_host.mark_whisper_loaded_for_test(WhisperModelDir::from(PathBuf::from(
                    "shared-whisper",
                )));
            })
            .expect("mark shared whisper loaded");

        controller.poll();
        assert!(controller.models_loaded());
        assert!(
            !controller.has_local_cached_models(),
            "Studio must not populate LiveModelCache when backed by an embedded daemon"
        );

        // While an external CTMP session holds a lease, idle countdown pauses and unload refuses.
        let ctmp_lease = daemon
            .multiplexer()
            .acquire_session(
                MicDeviceKey::new(None),
                MicSessionKind::CtmpListen,
                "CTMP listen",
                "words",
            )
            .expect("acquire ctmp lease");
        let ctmp_id = ctmp_lease.session_id();
        let timeout = Duration::from_mins(15);
        controller.poll();
        assert_eq!(controller.idle_unload_remaining(timeout), None);
        assert!(!controller.unload_models());
        assert!(daemon.has_loaded_models());

        // Stopping the CTMP session unblocks unified unload cleanly.
        assert!(daemon.stop_session(ctmp_id));
        assert!(ctmp_lease.cancellation_token().is_cancelled());
        ctmp_lease.release("stopped");
        controller.poll();
        assert!(controller.idle_unload_remaining(timeout).is_some());
        assert!(controller.unload_models());
        assert!(!controller.models_loaded());
        assert!(!daemon.has_loaded_models());

        daemon.request_shutdown("test complete");
        daemon.wait_for_shutdown().await;
    }
}
