use super::captured_audio_chunk::CapturedAudioChunk;
use chrono::DateTime;
use chrono::Utc;
use std::time::Duration;
use std::time::Instant;

/// Peak amplitude above which a packet counts as audible speech activity.
const SPEECH_PEAK_THRESHOLD: f32 = 0.004;
/// Quiet tail duration that ends a speech utterance early before `max_chunk`.
const QUIET_PAUSE: Duration = Duration::from_millis(320);

/// Accumulates multiplexed mono PCM chunks into speech-bounded inference windows.
#[derive(Debug)]
pub(crate) struct LiveWindowBuffer {
    max_chunk: Duration,
    samples: Vec<f32>,
    sample_rate: u32,
    started_at: Option<DateTime<Utc>>,
    started_mono: Option<Instant>,
    speech_detected: bool,
    quiet_since: Option<Instant>,
}

impl LiveWindowBuffer {
    #[must_use]
    pub(crate) fn new(chunk_duration_ms: u64) -> Self {
        Self {
            max_chunk: Duration::from_millis(chunk_duration_ms.clamp(500, 30_000)),
            samples: Vec::new(),
            sample_rate: 16_000,
            started_at: None,
            started_mono: None,
            speech_detected: false,
            quiet_since: None,
        }
    }

    pub(crate) fn push(&mut self, chunk: &CapturedAudioChunk) {
        if self.started_at.is_none() {
            self.started_at = Some(chunk.captured_at);
            self.started_mono = Some(Instant::now());
            self.sample_rate = chunk.sample_rate;
        }
        let peak = chunk
            .samples
            .iter()
            .fold(0.0_f32, |acc, sample| acc.max(sample.abs()));
        if peak >= SPEECH_PEAK_THRESHOLD {
            self.speech_detected = true;
            self.quiet_since = None;
        } else if self.speech_detected {
            self.quiet_since.get_or_insert_with(Instant::now);
        }
        self.samples.extend_from_slice(&chunk.samples);
    }

    /// Take the buffered window if either a quiet speech pause or `max_chunk` elapsed.
    pub(crate) fn take_ready(
        &mut self,
        keep_silent: bool,
    ) -> Option<(DateTime<Utc>, u32, Vec<f32>)> {
        let hit_pause = self.speech_detected
            && self
                .quiet_since
                .is_some_and(|since| since.elapsed() >= QUIET_PAUSE);
        let hit_max_chunk = self
            .started_mono
            .is_some_and(|started| started.elapsed() >= self.max_chunk);
        if self.samples.is_empty() || (!hit_pause && !hit_max_chunk) {
            return None;
        }
        self.take_all(keep_silent)
    }

    /// Drain whatever buffered audio remains at session end.
    pub(crate) fn take_all(&mut self, keep_silent: bool) -> Option<(DateTime<Utc>, u32, Vec<f32>)> {
        if self.samples.is_empty() {
            return None;
        }
        let samples = std::mem::take(&mut self.samples);
        let started_at = self.started_at.take().unwrap_or_else(Utc::now);
        self.started_mono = None;
        let had_speech = self.speech_detected;
        self.speech_detected = false;
        self.quiet_since = None;
        ((had_speech || keep_silent)
            && !crate::recording_cleanup::empty_mic_fragment(&samples, self.sample_rate))
        .then_some((started_at, self.sample_rate, samples))
    }
}
