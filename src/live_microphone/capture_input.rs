use super::LiveTelemetryEvent;
use super::LiveTelemetrySink;
use super::SharedVadLevel;
use super::telemetry;
use super::telemetry::WaveformAccumulator;
use crate::capture::LiveAudioSource;
use crate::capture::live::SampleSink;
use crate::capture::live::capture;
use crate::daemon::MicSessionLease;
use eyre::Result;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationScope;
use teamy_cancellation::CancellationToken;
use tokio::sync::broadcast::error::TryRecvError;

type Capture<'a> = dyn FnOnce(
        &CancellationScope,
        &mut SampleSink<'_>,
        Option<&LiveTelemetrySink>,
        Option<&SharedVadLevel>,
    ) -> Result<()>
    + Send
    + 'a;

pub struct CaptureInput<'a> {
    pub(super) source: LiveAudioSource,
    pub(super) playback_control: Option<std::sync::Arc<super::PlaybackControl>>,
    pub(super) capture: Box<Capture<'a>>,
}

impl std::fmt::Debug for CaptureInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureInput")
            .field("source", &self.source)
            .field("capture", &"<closure>")
            .finish()
    }
}

impl<'a> CaptureInput<'a> {
    fn from_capture(source: LiveAudioSource, capture: Box<Capture<'a>>) -> Self {
        Self {
            source,
            capture,
            playback_control: None,
        }
    }

    #[cfg(test)]
    pub(super) fn new(
        source: LiveAudioSource,
        run: impl FnOnce(&CancellationScope, &mut SampleSink<'_>) -> Result<()> + Send + 'a,
    ) -> Self {
        Self::from_capture(
            source,
            Box::new(move |cancellation, sink, _telemetry, _vad_level| run(cancellation, sink)),
        )
    }
}

impl CaptureInput<'static> {
    pub(crate) fn switchable_playback(control: std::sync::Arc<super::PlaybackControl>) -> Self {
        let mut input = Self::device(LiveAudioSource::Playback, None, None);
        input.playback_control = Some(control);
        input
    }
    pub(crate) fn device(
        source: LiveAudioSource,
        endpoint_id: Option<String>,
        duration: Option<Duration>,
    ) -> Self {
        Self::from_capture(
            source,
            Box::new(move |cancellation, sink, telemetry, vad_level| {
                capture(
                    source,
                    endpoint_id.as_deref(),
                    duration,
                    cancellation,
                    sink,
                    telemetry,
                    vad_level,
                )
            }),
        )
    }

    /// Stream microphone PCM from a daemon-multiplexed [`MicSessionLease`].
    ///
    /// Multiple sessions (for example Studio + a CTMP Notebook `listen`) share the
    /// underlying OS microphone listener while each session keeps its own lifecycle.
    /// When `on_lease_stopped` is provided, stopping this session through the daemon
    /// also cancels that token so sibling capture inputs (such as playback loopback)
    /// stop together cleanly.
    pub(crate) fn from_multiplexed_lease(
        mut lease: MicSessionLease,
        on_lease_stopped: Option<CancellationToken>,
    ) -> Self {
        Self::from_capture(
            LiveAudioSource::Microphone,
            Box::new(move |cancellation, sink, telemetry_sink, vad_level| {
                let device_name = lease.device_key().display_label().to_owned();
                let endpoint_id = lease.device_key().endpoint_id().map(str::to_owned);
                let mut connected_sent = false;
                let mut accumulator: Option<WaveformAccumulator> = None;
                let mut last_level_emit = Instant::now();
                let mut silent_since: Option<Instant> = None;
                let session_cancel = lease.cancellation_token().clone();

                while !cancellation.is_cancelled() && !session_cancel.is_cancelled() {
                    match lease.audio_receiver_mut().try_recv() {
                        Ok(chunk) => {
                            if !connected_sent {
                                LiveTelemetryEvent::DeviceConnected {
                                    source: LiveAudioSource::Microphone,
                                    device_name: device_name.clone(),
                                    endpoint_id: endpoint_id.clone(),
                                    sample_rate_hz: chunk.sample_rate,
                                    channels: 1,
                                    format_label: format!(
                                        "multiplexed {} Hz mono",
                                        chunk.sample_rate
                                    ),
                                }
                                .send(telemetry_sink);
                                accumulator = Some(WaveformAccumulator::new(chunk.sample_rate));
                                connected_sent = true;
                            }
                            if let Some(acc) = accumulator.as_mut() {
                                acc.push(&chunk.samples);
                                if last_level_emit.elapsed() >= Duration::from_millis(12)
                                    && acc.has_bins()
                                    && let Some(batch) = acc.take_batch()
                                {
                                    let now = Instant::now();
                                    let silent_secs = if batch.peak < 0.001 {
                                        let since = *silent_since.get_or_insert(now);
                                        now.saturating_duration_since(since).as_secs_f32()
                                    } else {
                                        silent_since = None;
                                        0.0
                                    };
                                    LiveTelemetryEvent::AudioLevel {
                                        source: LiveAudioSource::Microphone,
                                        captured_at: chunk.captured_at,
                                        sample_rate_hz: chunk.sample_rate,
                                        peak: batch.peak,
                                        rms: batch.rms,
                                        peak_dbfs: telemetry::amplitude_to_dbfs(batch.peak),
                                        rms_dbfs: telemetry::amplitude_to_dbfs(batch.rms),
                                        vad_probability: vad_level
                                            .and_then(SharedVadLevel::probability),
                                        speech_active: vad_level
                                            .and_then(SharedVadLevel::speech_active)
                                            .unwrap_or(batch.peak >= 0.004),
                                        waveform_peaks: batch.waveform_peaks,
                                        queued_capture_secs: 0.0,
                                        silent_secs,
                                    }
                                    .send(telemetry_sink);
                                    last_level_emit = now;
                                }
                            }
                            sink(&chunk.samples, chunk.sample_rate, chunk.captured_at)?;
                        }
                        Err(TryRecvError::Empty) => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(TryRecvError::Lagged(count)) => {
                            return Err(eyre::eyre!(
                                "Microphone broadcast overrun ({count} packets). Capture stopped. Earlier accepted audio will drain."
                            ));
                        }
                        Err(TryRecvError::Closed) => break,
                    }
                }
                if session_cancel.is_cancelled()
                    && let Some(token) = on_lease_stopped
                {
                    token.request_cancel("daemon session stopped");
                }
                lease.release("Studio live session stopped");
                Ok(())
            }),
        )
    }
}
