//! UI-agnostic telemetry for live capture and transcription.
//!
//! The `egui` front end consumes these events to drive its event log, timeline,
//! waveform, and model-stage indicators without touching capture or inference
//! internals.
use crate::capture::LiveAudioSource;
use crate::domain::RecordingId;
use chrono::DateTime;
use chrono::TimeDelta;
use chrono::Utc;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Duration of each peak bin emitted in [`LiveTelemetryEvent::AudioLevel::waveform_peaks`].
pub const WAVEFORM_BIN_MS: u64 = 5;

/// Fixed duration spanned by each waveform peak bin.
pub const WAVEFORM_BIN_DURATION: Duration = Duration::from_millis(WAVEFORM_BIN_MS);

/// Callback invoked for each live telemetry event.
pub type LiveTelemetrySink = Arc<dyn Fn(LiveTelemetryEvent) + Send + Sync>;

/// Latest Silero speech probability shared between inference and capture.
#[derive(Clone, Debug, Default)]
pub struct SharedVadLevel {
    probability_bits: Arc<AtomicU32>,
    speech_active: Arc<AtomicBool>,
    has_sample: Arc<AtomicBool>,
}

impl SharedVadLevel {
    /// Latest speech probability, or `None` before the first detector frame.
    #[must_use]
    pub fn probability(&self) -> Option<f32> {
        self.has_sample
            .load(Ordering::Acquire)
            .then(|| f32::from_bits(self.probability_bits.load(Ordering::Relaxed)))
    }

    /// Whether the latest detector frame was classified as speech, or `None`
    /// before the first detector frame.
    #[must_use]
    pub fn speech_active(&self) -> Option<bool> {
        self.has_sample
            .load(Ordering::Acquire)
            .then(|| self.speech_active.load(Ordering::Relaxed))
    }

    pub(crate) fn update(&self, probability: f32) {
        self.probability_bits
            .store(probability.to_bits(), Ordering::Relaxed);
        self.speech_active
            .store(probability >= 0.5, Ordering::Relaxed);
        self.has_sample.store(true, Ordering::Release);
    }
}

/// Whisper, phone, or voice-activity component whose lifecycle is reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelComponent {
    Phone,
    Vad,
    Whisper,
}

/// Bounded model-loading progress (`0..=1000` permille) and human-readable stage.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelLoadProgress {
    permille: u16,
    stage: String,
}

impl ModelLoadProgress {
    /// Construct bounded progress from a fractional `0.0..=1.0` value and stage label.
    #[must_use]
    pub fn from_fraction(fraction: f32, stage: impl Into<String>) -> Self {
        let clamped = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped [0.0, 1.0] * 1000 fits in 0..=1000 u16"
        )]
        let permille = ((clamped * 1000.0).round() as u16).min(1_000);
        Self {
            permille,
            stage: stage.into(),
        }
    }

    /// Progress in permille (`0..=1000`).
    #[must_use]
    pub const fn permille(&self) -> u16 {
        self.permille
    }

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

    /// Progress as a normalized `0.0..=1.0` fraction for progress bars.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        f32::from(self.permille) / 1000.0
    }

    /// Current loading sub-stage description.
    #[must_use]
    pub fn stage(&self) -> &str {
        &self.stage
    }
}

/// Current stage of a model component.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModelLoadStage {
    Loading(ModelLoadProgress),
    Ready { elapsed_ms: u64 },
    Transcribing { recording_id: RecordingId },
    Idle,
    Failed(String),
}

/// One observable event from a live capture/transcription session.
#[derive(Clone, Debug)]
pub enum LiveTelemetryEvent {
    /// Finalization only. Endpoints run here and ASR stays with the model owner.
    RemoteFinals,
    /// Local replaceable hypothesis only. Never emitted as a transcript or shared session event.
    WordPreview {
        source: LiveAudioSource,
        text: String,
    },
    DeviceConnected {
        source: LiveAudioSource,
        device_name: String,
        endpoint_id: Option<String>,
        sample_rate_hz: u32,
        channels: u16,
        format_label: String,
    },
    ModelStage {
        component: ModelComponent,
        stage: ModelLoadStage,
    },
    AudioLevel {
        source: LiveAudioSource,
        captured_at: DateTime<Utc>,
        sample_rate_hz: u32,
        peak: f32,
        rms: f32,
        peak_dbfs: f32,
        rms_dbfs: f32,
        vad_probability: Option<f32>,
        speech_active: bool,
        waveform_peaks: Vec<f32>,
        queued_capture_secs: f32,
        silent_secs: f32,
    },
    WindowQueued {
        recording_id: RecordingId,
        source: LiveAudioSource,
        started_at: DateTime<Utc>,
        duration_ms: u64,
        peak_dbfs: f32,
        wav_path: PathBuf,
        queued_windows: usize,
        unprocessed_secs: f32,
    },
    WindowTranscribing {
        recording_id: RecordingId,
        source: LiveAudioSource,
        queued_windows: usize,
        unprocessed_secs: f32,
    },
    /// Already recognized locally. Excluded from drafts, outgoing messages,
    /// daemon mirroring and the journal. Replaced by one final below.
    WindowRecognized {
        source: LiveAudioSource,
        recording_id: RecordingId,
        text: String,
    },
    JournalUnavailable,
    RecoveryPressure,
    WindowTranscribed {
        local_only: bool,
        recording_id: RecordingId,
        utterance_seq: Option<u64>,
        source: LiveAudioSource,
        started_at: DateTime<Utc>,
        duration_ms: u64,
        phones_ms: Option<u64>,
        whisper_ms: Option<u64>,
        words: Vec<(TimeDelta, String)>,
        phonemes: Vec<(TimeDelta, String)>,
        wav_path: PathBuf,
        retained: bool,
        queued_windows: usize,
        unprocessed_secs: f32,
    },
    WindowFailed {
        recording_id: RecordingId,
        source: LiveAudioSource,
        error: String,
        wav_path: PathBuf,
    },
    SessionDraining {
        queued_windows: usize,
        unprocessed_secs: f32,
    },
    StudioTranscriptOpened {
        plain_path: PathBuf,
        detailed_path: PathBuf,
    },
    StudioPlaybackUnavailable {
        message: String,
    },
    SessionStopped,
}

impl LiveTelemetryEvent {
    /// Deliver this event to a sink when one is installed.
    pub fn send(self, sink: Option<&LiveTelemetrySink>) {
        if let Some(sink) = sink {
            sink(self);
        }
    }
}

pub(crate) fn emit(sink: Option<&LiveTelemetrySink>, event: LiveTelemetryEvent) {
    event.send(sink);
}

/// Convert a linear amplitude to dBFS, flooring silence at -96 dB.
#[must_use]
pub(crate) fn amplitude_to_dbfs(amplitude: f32) -> f32 {
    if !amplitude.is_finite() || amplitude <= 0.0 {
        return -96.0;
    }
    (20.0 * amplitude.log10()).max(-96.0)
}

/// Peak and RMS of a packet of mono samples.
#[must_use]
pub(crate) fn level_stats(samples: &[f32]) -> (f32, f32) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    let peak = samples.iter().fold(0.0_f32, |peak, sample| {
        if sample.is_finite() {
            peak.max(sample.abs())
        } else {
            peak
        }
    });
    #[expect(
        clippy::cast_precision_loss,
        reason = "RMS is a display statistic; f64 exceeds packet lengths in practice"
    )]
    let sample_count = samples.len() as f64;
    let mean_square = samples
        .iter()
        .map(|sample| {
            let finite = if sample.is_finite() { *sample } else { 0.0 };
            f64::from(finite) * f64::from(finite)
        })
        .sum::<f64>()
        / sample_count;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "RMS of bounded PCM fits f32"
    )]
    let rms = mean_square.sqrt() as f32;
    (peak, rms)
}

/// Peak/RMS summary and fixed-duration waveform bins accumulated since the last emit.
#[derive(Debug, PartialEq)]
pub(crate) struct AccumulatedLevelBatch {
    pub peak: f32,
    pub rms: f32,
    pub waveform_peaks: Vec<f32>,
}

/// Accumulates continuous mono PCM packets into exact `WAVEFORM_BIN_MS` peak bins
/// and window-wide peak/RMS stats without dropping samples between telemetry emits.
#[derive(Debug)]
pub(crate) struct WaveformAccumulator {
    bin_phase_target: u64,
    bin_phase: u64,
    current_bin_peak: f32,
    completed_bins: Vec<f32>,
    window_peak: f32,
    window_sum_sq: f64,
    window_samples: usize,
}

impl WaveformAccumulator {
    /// Create a new accumulator for mono audio at `sample_rate_hz`.
    #[must_use]
    pub(crate) fn new(sample_rate_hz: u32) -> Self {
        let rate = u64::from(sample_rate_hz.max(1));
        Self {
            bin_phase_target: rate.saturating_mul(WAVEFORM_BIN_MS),
            bin_phase: 0,
            current_bin_peak: 0.0,
            completed_bins: Vec::new(),
            window_peak: 0.0,
            window_sum_sq: 0.0,
            window_samples: 0,
        }
    }

    /// Observe every sample from an incoming capture packet.
    pub(crate) fn push(&mut self, samples: &[f32]) {
        for &raw_sample in samples {
            let sample = if raw_sample.is_finite() {
                raw_sample
            } else {
                0.0
            };
            let abs = sample.abs();
            self.current_bin_peak = self.current_bin_peak.max(abs);
            self.window_peak = self.window_peak.max(abs);
            self.window_sum_sq += f64::from(sample) * f64::from(sample);
            self.window_samples = self.window_samples.saturating_add(1);
            self.bin_phase = self.bin_phase.saturating_add(1_000);
            while self.bin_phase >= self.bin_phase_target {
                self.completed_bins.push(self.current_bin_peak);
                self.bin_phase -= self.bin_phase_target;
                self.current_bin_peak = 0.0;
            }
        }
    }

    /// Whether at least one complete peak bin is ready to emit.
    #[must_use]
    pub(crate) fn has_bins(&self) -> bool {
        !self.completed_bins.is_empty()
    }

    /// Drain all completed peak bins and window-wide level statistics while
    /// preserving any partial in-progress bin for the next packet.
    pub(crate) fn take_batch(&mut self) -> Option<AccumulatedLevelBatch> {
        if self.completed_bins.is_empty() || self.window_samples == 0 {
            return None;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "RMS is a display statistic; f64 exceeds emit window lengths"
        )]
        let count = self.window_samples as f64;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "RMS of bounded PCM fits f32"
        )]
        let rms = (self.window_sum_sq / count).sqrt() as f32;
        let batch = AccumulatedLevelBatch {
            peak: self.window_peak,
            rms,
            waveform_peaks: std::mem::take(&mut self.completed_bins),
        };
        self.window_peak = 0.0;
        self.window_sum_sq = 0.0;
        self.window_samples = 0;
        Some(batch)
    }
}

/// Seconds represented by a sample count at a given rate.
#[must_use]
pub(crate) fn samples_to_secs(samples: usize, sample_rate_hz: u32) -> f32 {
    if sample_rate_hz == 0 {
        return 0.0;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "sample counts and rates are small enough for f32 display precision"
    )]
    let secs = samples as f32 / sample_rate_hz as f32;
    secs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_is_floored_and_levels_are_bounded() {
        assert_eq!(amplitude_to_dbfs(0.0), -96.0);
        assert_eq!(amplitude_to_dbfs(1.0), 0.0);
        let (peak, rms) = level_stats(&[1.0, -1.0, 0.0, 0.0]);
        assert_eq!(peak, 1.0);
        assert!((rms - 0.5_f32.sqrt()).abs() < f32::EPSILON);
        assert_eq!(samples_to_secs(24_000, 48_000), 0.5);
    }

    #[test]
    fn model_load_progress_clamps_bounds_and_formats_percents() {
        let low = ModelLoadProgress::from_fraction(-0.5, "starting");
        assert_eq!(low.permille(), 0);
        assert_eq!(low.percent(), 0);
        assert_eq!(low.stage(), "starting");

        let mid = ModelLoadProgress::from_fraction(0.425, "loading weights");
        assert_eq!(mid.permille(), 425);
        assert_eq!(mid.percent(), 42);
        assert!((mid.fraction() - 0.425).abs() < f32::EPSILON);

        let high = ModelLoadProgress::from_fraction(1.8, "ready");
        assert_eq!(high.permille(), 1_000);
        assert_eq!(high.percent(), 100);

        let nan = ModelLoadProgress::from_fraction(f32::NAN, "fallback");
        assert_eq!(nan.permille(), 0);
    }

    #[test]
    fn shared_vad_level_stays_none_until_first_detector_frame() {
        let level = SharedVadLevel::default();
        assert_eq!(level.probability(), None);
        assert_eq!(level.speech_active(), None);
        level.update(0.75);
        assert_eq!(level.probability(), Some(0.75));
        assert_eq!(level.speech_active(), Some(true));
        level.update(0.10);
        assert_eq!(level.speech_active(), Some(false));
    }

    #[test]
    fn waveform_accumulator_emits_exact_bins_without_dropping_peaks_across_packets() {
        let mut acc = WaveformAccumulator::new(48_000);
        // 48 kHz * 5 ms = 240 samples/bin. Push 3 packets of 160 samples (480 total = 2 bins),
        // with a transient spike in the middle packet that would have been dropped under coarse polling.
        acc.push(&vec![0.05; 160]);
        assert!(!acc.has_bins());
        let mut middle = vec![0.05; 160];
        middle[40] = -0.9; // sample 200 -> falls in bin 0
        middle[120] = 0.6; // sample 280 -> falls in bin 1
        acc.push(&middle);
        assert!(acc.has_bins());
        acc.push(&vec![0.1; 160]);

        let batch = acc.take_batch().expect("two bins should be ready");
        assert_eq!(batch.waveform_peaks.len(), 2);
        assert!((batch.waveform_peaks[0] - 0.9).abs() < f32::EPSILON);
        assert!((batch.waveform_peaks[1] - 0.6).abs() < f32::EPSILON);
        assert!((batch.peak - 0.9).abs() < f32::EPSILON);
        assert!(!acc.has_bins());
    }

    #[test]
    fn waveform_accumulator_keeps_exact_bin_count_at_44100_hz() {
        let mut acc = WaveformAccumulator::new(44_100);
        let mut total_bins = 0_usize;
        for _ in 0..100 {
            acc.push(&vec![0.25; 441]);
            if let Some(batch) = acc.take_batch() {
                total_bins += batch.waveform_peaks.len();
            }
        }
        assert_eq!(total_bins, 200, "1 second at 5 ms/bin must yield 200 bins");
    }

    #[test]
    fn waveform_accumulator_and_level_stats_sanitize_non_finite_samples() {
        assert_eq!(amplitude_to_dbfs(f32::NAN), -96.0);
        assert_eq!(amplitude_to_dbfs(f32::INFINITY), -96.0);

        let (peak, rms) = level_stats(&[f32::NAN, f32::INFINITY, -0.5, 0.5]);
        assert!((peak - 0.5).abs() < f32::EPSILON);
        assert!(rms.is_finite());

        let mut acc = WaveformAccumulator::new(1_000);
        acc.push(&[f32::NAN, f32::NEG_INFINITY, 0.5, -0.5, 0.0]);
        let batch = acc
            .take_batch()
            .expect("5 samples at 1 kHz yields one 5 ms bin");
        assert!(batch.peak.is_finite());
        assert!(batch.rms.is_finite());
        assert_eq!(batch.waveform_peaks, vec![0.5]);
    }
}
