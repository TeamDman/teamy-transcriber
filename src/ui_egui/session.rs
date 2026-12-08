//! Shared live studio store and the background capture/transcription controller.
//!
//! The controller owns cancellation and the worker thread; `StudioData` is the
//! bounded, lock-protected projection that views read every frame.

use crate::capture::LiveAudioSource;
use crate::capture::list_audio_input_devices;
use crate::capture::list_audio_output_devices;
use crate::live_microphone::CaptureInput;
use crate::live_microphone::LiveTelemetryEvent;
use crate::live_microphone::LiveTelemetrySink;
use crate::live_microphone::LiveTranscriptionOptions;
use crate::live_microphone::ModelComponent;
use crate::live_microphone::ModelLoadProgress;
use crate::live_microphone::ModelLoadStage;
use crate::live_microphone::Recognition;
use crate::live_microphone::run_live_session;
use crate::logging_init::shared_log_buffer;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::native_whisper::selection::validate_prepared;
use crate::native_whisper::speech::DIRECTORY as SPEECH_MODEL_DIRECTORY;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::PhoneModelDir;
use crate::paths::PhoneModelDirSelection;
use crate::paths::WhisperModelDir;
use crate::storage::RecordingStore;
use chrono::DateTime;
use chrono::TimeDelta;
use chrono::Utc;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationToken;
use teamy_tracing::capture::LogBuffer;
use teamy_tracing::capture::LogLevel;
use teamy_tracing::capture::LogRecord;

/// Maximum timeline entries retained by the studio.
pub const TIMELINE_CAPACITY: usize = 10_000;
/// Seconds of level history retained for the waveform view.
pub const LEVEL_HISTORY_SECS: i64 = 15;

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

/// One level-history sample.
#[derive(Clone, Debug)]
pub struct LevelSample {
    pub at: DateTime<Utc>,
    pub peak_dbfs: f32,
    pub rms_dbfs: f32,
    pub vad_probability: Option<f32>,
    pub speech_active: bool,
    pub waveform: Vec<f32>,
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
    pub at: DateTime<Utc>,
    pub source: StudioSource,
    pub words: String,
    pub phonemes: String,
}

/// Bounded shared state written by the worker and read by every view.
#[derive(Debug)]
pub struct StudioData {
    pub device: Option<DeviceInfo>,
    pub whisper: ModelStatus,
    pub phone: ModelStatus,
    pub vad: ModelStatus,
    pub levels: VecDeque<LevelSample>,
    pub vad_probability: Option<f32>,
    pub speech_active: bool,
    pub silent_secs: f32,
    pub queue: QueueStatus,
    pub timeline: VecDeque<TimelineEntry>,
    pub utterances: Vec<TranscriptUtterance>,
    pub session: SessionStatus,
    pub startup_notice: Option<String>,
    pub last_error: Option<String>,
}

impl Default for StudioData {
    fn default() -> Self {
        Self {
            device: None,
            whisper: ModelStatus::Unknown,
            phone: ModelStatus::Unknown,
            vad: ModelStatus::Unknown,
            levels: VecDeque::new(),
            vad_probability: None,
            speech_active: false,
            silent_secs: 0.0,
            queue: QueueStatus::default(),
            timeline: VecDeque::new(),
            utterances: Vec::new(),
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
            (&self.whisper, "Whisper", 50_u32),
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

    /// Clear the live transcript utterances shown on the landing view.
    pub fn clear_transcript(&mut self) {
        self.utterances.clear();
    }

    fn mark_starting(&mut self, mode: StudioMode) {
        self.session = SessionStatus::Starting;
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

    fn clear_in_flight_loads(&mut self) {
        for status in [&mut self.whisper, &mut self.phone, &mut self.vad] {
            if status.is_loading() {
                *status = ModelStatus::Unknown;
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
    fn apply(&mut self, event: LiveTelemetryEvent) {
        match event {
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
                self.levels.push_back(LevelSample {
                    at: captured_at,
                    peak_dbfs,
                    rms_dbfs,
                    vad_probability,
                    speech_active,
                    waveform: waveform_peaks,
                    silent_secs,
                });
                let cutoff = captured_at - TimeDelta::seconds(LEVEL_HISTORY_SECS);
                while self.levels.front().is_some_and(|sample| sample.at < cutoff) {
                    self.levels.pop_front();
                }
            }
            LiveTelemetryEvent::WindowQueued {
                recording_id,
                source,
                started_at,
                duration_ms,
                peak_dbfs,
                wav_path,
                queued_windows,
                unprocessed_secs,
            } => {
                self.queue.queued_windows = queued_windows;
                self.queue.unprocessed_audio_secs = unprocessed_secs;
                self.push_timeline(TimelineEntry {
                    at: started_at,
                    kind: TimelineKind::AudioWindow(AudioWindowEntry {
                        window: recording_id,
                        source: StudioSource::from_live(source),
                        wav_path: Some(wav_path),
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
                recording_id,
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
                if !snippet.is_empty() || !phoneme_snippet.is_empty() {
                    self.utterances.push(TranscriptUtterance {
                        at: utterance_at,
                        source,
                        words: snippet,
                        phonemes: phoneme_snippet,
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
            LiveTelemetryEvent::SessionStopped => {
                self.session = SessionStatus::Idle;
                self.speech_active = false;
                self.vad_probability = None;
                self.queue.draining = false;
                self.queue.remaining_windows = 0;
                self.clear_in_flight_loads();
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
#[derive(Clone, Debug, Default)]
pub struct SessionSettings {
    pub microphone: Option<String>,
    pub computer_audio: bool,
    pub playback: Option<String>,
    pub mode: StudioMode,
    pub keep_recording: bool,
    pub chunk_ms: MicrophoneChunkMilliseconds,
}

/// Owns the live worker thread and cancellation token.
#[derive(Debug)]
pub struct SessionController {
    studio: Arc<Mutex<StudioData>>,
    token: Option<CancellationToken>,
    thread: Option<JoinHandle<()>>,
    app_home: AppHome,
    cache_home: CacheHome,
    cuda: CudaWhisperOptions,
}

impl SessionController {
    /// Create a controller with no running session.
    #[must_use]
    pub fn new(app_home: AppHome, cache_home: CacheHome, cuda: CudaWhisperOptions) -> Self {
        Self {
            studio: Arc::new(Mutex::new(StudioData::default())),
            token: None,
            thread: None,
            app_home,
            cache_home,
            cuda,
        }
    }

    /// Shared studio projection.
    #[must_use]
    pub fn studio(&self) -> &Arc<Mutex<StudioData>> {
        &self.studio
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
        if devices.microphones.is_empty() {
            let mut data = self.lock();
            data.startup_notice =
                Some("No microphone detected. Connect a microphone and press Start.".to_owned());
            return;
        }
        let Some(mode) = select_auto_start_mode(settings.mode, diagnostics) else {
            let mut data = self.lock();
            data.startup_notice = Some(
                "No local speech model found. Prepare a Whisper or phone model, then press Start."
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

    /// Start a live microphone (and optional computer-audio) session.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic when a model cannot be resolved, the selected mode
    /// has no usable model, or the worker thread cannot be spawned.
    pub fn start(&mut self, settings: &SessionSettings) -> Result<(), String> {
        if self.is_running() {
            return Err("a live session is already running".to_owned());
        }
        let model = WhisperModelDir::resolve(&self.app_home, &self.cache_home)
            .map_err(|error| format!("{error:#}"))?;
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
        if settings.mode.includes_words() {
            validate_prepared(&model).map_err(|error| format!("{error:#}"))?;
        }
        let mut captures = vec![CaptureInput::device(
            LiveAudioSource::Microphone,
            settings.microphone.clone(),
            None,
        )];
        if settings.computer_audio {
            captures.push(CaptureInput::device(
                LiveAudioSource::Playback,
                settings.playback.clone(),
                None,
            ));
        }
        let token = CancellationToken::new();
        self.token = Some(token.clone());
        let studio = Arc::clone(&self.studio);
        let cuda = self.cuda;
        let chunk_ms = settings.chunk_ms;
        let keep_recording = settings.keep_recording;
        let store = RecordingStore::new(self.app_home.as_ref());
        let recognition_name = settings.mode.label();
        let mut data = self.lock();
        data.mark_starting(settings.mode);
        drop(data);
        let thread = std::thread::Builder::new()
            .name("studio-live-session".to_owned())
            .spawn(move || {
                let telemetry_studio = Arc::clone(&studio);
                let telemetry: LiveTelemetrySink =
                    Arc::new(move |event| apply_event(&telemetry_studio, event));
                let options = LiveTranscriptionOptions {
                    cuda,
                    chunk_ms,
                    keep_recording,
                    inactivity: None,
                    transcript_file: None,
                    telemetry: Some(telemetry),
                };
                tracing::info!(mode = recognition_name, "Studio live session starting");
                let result = token.with_scope(|cancellation| {
                    run_live_session(
                        &store,
                        &model,
                        &recognition,
                        &options,
                        &cancellation,
                        captures,
                        &mut std::io::sink(),
                    )
                });
                match result {
                    Ok(()) => tracing::info!("Studio live session stopped"),
                    Err(error) => {
                        let message = format!("{error:#}");
                        tracing::error!(error = %message, "Studio live session failed");
                        if let Ok(mut data) = studio.lock() {
                            data.last_error = Some(message);
                        }
                    }
                }
                if let Ok(mut data) = studio.lock() {
                    data.session = SessionStatus::Idle;
                    data.speech_active = false;
                    data.vad_probability = None;
                    data.queue.draining = false;
                    data.queue.remaining_windows = 0;
                    data.clear_in_flight_loads();
                }
            })
            .map_err(|error| format!("could not start the live session thread: {error}"))?;
        self.thread = Some(thread);
        Ok(())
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

    /// Reap a finished worker thread.
    pub fn poll(&mut self) {
        let finished = self.thread.as_ref().is_some_and(JoinHandle::is_finished);
        if finished {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            self.token = None;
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

fn select_auto_start_mode(
    preferred: StudioMode,
    diagnostics: &DiagnosticsInfo,
) -> Option<StudioMode> {
    let has_whisper = diagnostics.whisper_model.is_ok();
    let has_phone = diagnostics.phone_model.is_ok();
    match preferred {
        StudioMode::WordsAndPhonemes => {
            if has_whisper && has_phone {
                Some(StudioMode::WordsAndPhonemes)
            } else if has_whisper {
                Some(StudioMode::Words)
            } else if has_phone {
                Some(StudioMode::Phonemes)
            } else {
                None
            }
        }
        StudioMode::Words => has_whisper.then_some(StudioMode::Words),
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
    pub whisper_model: Result<PathBuf, String>,
    pub phone_model: Result<PathBuf, String>,
    pub vad_present: bool,
    pub cuda_label: String,
}

impl DiagnosticsInfo {
    /// Resolve the current model locations without loading them.
    #[must_use]
    pub fn collect(app_home: &AppHome, cache_home: &CacheHome, cuda: CudaWhisperOptions) -> Self {
        let whisper_model = WhisperModelDir::resolve(app_home, cache_home)
            .map(PathBuf::from)
            .map_err(|error| format!("{error:#}"));
        let phone_model = PhoneModelDir::resolve(app_home, None)
            .map(|dir| dir.to_path_buf())
            .map_err(|error| format!("{error:#}"));
        let vad_present = whisper_model
            .as_ref()
            .is_ok_and(|path| path.join(SPEECH_MODEL_DIRECTORY).exists());
        Self {
            whisper_model,
            phone_model,
            vad_present,
            cuda_label: format!(
                "CUDA device {} · TF32 {} · batch {}",
                cuda.device, cuda.tf32, cuda.batch_size
            ),
        }
    }
}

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
        studio.apply(LiveTelemetryEvent::WindowTranscribed {
            recording_id: id,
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
        assert_eq!(studio.utterances.len(), 1);
        assert_eq!(studio.utterances[0].words, "hello");
        assert_eq!(studio.utterances[0].phonemes, "həˈloʊ");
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
            whisper_model: Ok(PathBuf::from("whisper")),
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
            whisper_model: Ok(PathBuf::from("whisper")),
            phone_model: Err("missing".to_owned()),
            vad_present: false,
            cuda_label: "CUDA".to_owned(),
        };
        assert_eq!(
            select_auto_start_mode(StudioMode::WordsAndPhonemes, &whisper_only),
            Some(StudioMode::Words)
        );
        let no_models = DiagnosticsInfo {
            whisper_model: Err("missing".to_owned()),
            phone_model: Err("missing".to_owned()),
            vad_present: false,
            cuda_label: "CUDA".to_owned(),
        };
        assert_eq!(
            select_auto_start_mode(StudioMode::WordsAndPhonemes, &no_models),
            None
        );
    }
}
