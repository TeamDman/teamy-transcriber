//! All latency measurements share an Instant captured by the hotkey handler.
//! Wall time is reserved for journal rotation, message consent and display.
use super::LiveTelemetryEvent;
use crate::capture::LiveAudioSource;
use chrono::DateTime;
use chrono::Utc;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationToken;

#[derive(Debug)]
pub(crate) struct Activation {
    pub(crate) start: Instant,
    pub(crate) opened_utc: DateTime<Utc>,
    pub(crate) requested: OnceLock<Duration>,
    pub(crate) first_packet: OnceLock<Duration>,
    pub(crate) consumed: OnceLock<Duration>,
    pub(crate) visible: OnceLock<Duration>,
    pub(crate) presented_waveform: OnceLock<Duration>,
    pub(crate) waveform: OnceLock<Duration>,
    pub(crate) partial: OnceLock<Duration>,
    pub(crate) recognition: OnceLock<Duration>,
    pub(crate) finalized: OnceLock<Duration>,
    pub(crate) checked: OnceLock<Duration>,
    pub(crate) peak_samples: AtomicUsize,
    pub(crate) pressure: AtomicBool,
    pub(crate) ended: AtomicBool,
    pub(crate) input_stop: CancellationToken,
    pub(crate) overlay_only: AtomicBool,
    reported: AtomicBool,
}

impl Activation {
    pub(crate) fn new() -> Self {
        Self {
            start: Instant::now(),
            opened_utc: Utc::now(),
            requested: OnceLock::new(),
            first_packet: OnceLock::new(),
            consumed: OnceLock::new(),
            visible: OnceLock::new(),
            presented_waveform: OnceLock::new(),
            waveform: OnceLock::new(),
            partial: OnceLock::new(),
            recognition: OnceLock::new(),
            finalized: OnceLock::new(),
            checked: OnceLock::new(),
            peak_samples: AtomicUsize::default(),
            pressure: AtomicBool::default(),
            ended: AtomicBool::default(),
            input_stop: CancellationToken::new(),
            overlay_only: AtomicBool::default(),
            reported: AtomicBool::default(),
        }
    }

    pub(crate) fn mark(&self, point: &OnceLock<Duration>) {
        point.get_or_init(|| self.start.elapsed());
    }

    pub(crate) fn observe(&self, event: &LiveTelemetryEvent) {
        match event {
            LiveTelemetryEvent::AudioLevel {
                source: LiveAudioSource::Microphone,
                waveform_peaks,
                ..
            } if !waveform_peaks.is_empty() => {
                // An existing always-on capture has no new startup reader.
                if self.requested.get().is_none() {
                    self.mark(&self.first_packet);
                }
                self.mark(&self.waveform);
            }
            LiveTelemetryEvent::WordPreview {
                source: LiveAudioSource::Microphone,
                text,
            } if !text.is_empty() => self.mark(&self.partial),
            LiveTelemetryEvent::WindowRecognized {
                source: LiveAudioSource::Microphone,
                text,
                ..
            } if !text.is_empty() => self.mark(&self.recognition),
            LiveTelemetryEvent::WindowTranscribed {
                source: LiveAudioSource::Microphone,
                words,
                phonemes,
                ..
            } if !(words.is_empty() && phonemes.is_empty()) => self.mark(&self.finalized),
            _ => {}
        }
    }

    pub(crate) fn stopped(&self) -> bool {
        self.ended.load(Ordering::Acquire) || self.input_stop.is_cancelled()
    }

    pub(crate) fn listening(&self) -> bool {
        self.first_packet.get().is_some() && !self.stopped()
    }

    pub(crate) fn finish_input(&self) {
        if self.overlay_only.load(Ordering::Acquire) {
            self.input_stop.request_cancel("dictation input closed");
        }
    }

    pub(crate) fn report(&self) {
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        let us = |point: &OnceLock<Duration>| point.get().map(Duration::as_micros);
        tracing::info!(
            target: "teamy_transcriber::activation",
            request_us = ?us(&self.requested),
            first_packet_us = ?us(&self.first_packet),
            overlay_frame_us = ?us(&self.visible),
            waveform_us = ?us(&self.waveform),
            overlay_waveform_us = ?us(&self.presented_waveform),
            configuration_us = ?us(&self.checked),
            recorder_us = ?us(&self.consumed),
            partial_us = ?us(&self.partial),
            recognized_us = ?us(&self.recognition),
            finalized_us = ?us(&self.finalized),
            peak_buffer_samples = self.peak_samples.load(Ordering::Acquire),
            pressure = self.pressure.load(Ordering::Acquire),
            "Dictation activation"
        );
    }
}
