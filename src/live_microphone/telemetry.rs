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

/// Callback invoked for each live telemetry event.
pub type LiveTelemetrySink = Arc<dyn Fn(LiveTelemetryEvent) + Send + Sync>;

/// Latest Silero speech probability shared between inference and capture.
#[derive(Clone, Debug, Default)]
pub struct SharedVadLevel {
    probability_bits: Arc<AtomicU32>,
    speech_active: Arc<AtomicBool>,
}

impl SharedVadLevel {
    /// Latest speech probability, or zero before the first detector frame.
    #[must_use]
    pub fn probability(&self) -> f32 {
        f32::from_bits(self.probability_bits.load(Ordering::Relaxed))
    }

    /// Whether the latest frame was classified as speech.
    #[must_use]
    pub fn speech_active(&self) -> bool {
        self.speech_active.load(Ordering::Relaxed)
    }

    pub(crate) fn update(&self, probability: f32) {
        self.probability_bits
            .store(probability.to_bits(), Ordering::Relaxed);
        self.speech_active
            .store(probability >= 0.5, Ordering::Relaxed);
    }
}

/// Whisper, phone, or voice-activity component whose lifecycle is reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelComponent {
    Phone,
    Vad,
    Whisper,
}

/// Current stage of a model component.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModelLoadStage {
    Loading,
    Ready { elapsed_ms: u64 },
    Transcribing { recording_id: RecordingId },
    Idle,
    Failed(String),
}

/// One observable event from a live capture/transcription session.
#[derive(Clone, Debug)]
pub enum LiveTelemetryEvent {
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
    WindowTranscribed {
        recording_id: RecordingId,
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
    if amplitude <= 0.0 {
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
    let peak = samples
        .iter()
        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
    #[expect(
        clippy::cast_precision_loss,
        reason = "RMS is a display statistic; f64 exceeds packet lengths in practice"
    )]
    let sample_count = samples.len() as f64;
    let mean_square = samples
        .iter()
        .map(|sample| f64::from(*sample) * f64::from(*sample))
        .sum::<f64>()
        / sample_count;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "RMS of bounded PCM fits f32"
    )]
    let rms = mean_square.sqrt() as f32;
    (peak, rms)
}

/// Downsample a packet into at most `buckets` peak magnitudes for waveform display.
#[must_use]
pub(crate) fn waveform_peaks(samples: &[f32], buckets: usize) -> Vec<f32> {
    if samples.is_empty() || buckets == 0 {
        return Vec::new();
    }
    let bucket_count = buckets.min(samples.len());
    samples
        .chunks(samples.len().div_ceil(bucket_count))
        .map(|chunk| {
            chunk
                .iter()
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
        })
        .collect()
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
    }

    #[test]
    fn waveform_buckets_keep_the_loudest_sample() {
        let peaks = waveform_peaks(&[0.0, 0.5, -0.25, 0.0, 0.0, 0.0], 3);
        assert_eq!(peaks, [0.5, 0.25, 0.0]);
        assert_eq!(samples_to_secs(24_000, 48_000), 0.5);
    }
}
