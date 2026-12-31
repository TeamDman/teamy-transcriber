#[cfg(test)]
mod activation_tests;
mod startup_audio;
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
    pub(super) early_vad: Option<SharedVadLevel>,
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
            early_vad: None,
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
                    &mut |samples, rate, utc, _| sink(samples, rate, utc),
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
        boundary: Option<Instant>,
    ) -> Self {
        // A device opened by this lease cannot contain hardware samples
        // from an earlier user. Only a pre-existing publisher needs a cut.
        let boundary = boundary.filter(|_| lease.joined_existing());
        Self::from_capture(
            LiveAudioSource::Microphone,
            Box::new(move |cancellation, sink, telemetry_sink, vad_level| {
                let device_name = lease.device_key().display_label().to_owned();
                let endpoint_id = lease.device_key().endpoint_id().map(str::to_owned);
                let mut connected_sent = false;
                let mut accumulator: Option<WaveformAccumulator> = None;
                // Show the first complete bin immediately. Coalesce only
                // subsequent waveform updates at the usual cadence.
                let mut last_level_emit: Option<Instant> = None;
                let mut silent_since: Option<Instant> = None;
                let session_cancel = lease.cancellation_token().clone();

                let mut remaining = None;
                while let Some(chunk) = next_packet(&mut lease, cancellation, &mut remaining)? {
                    eyre::ensure!(chunk.sample_rate > 0, "invalid microphone sample rate");
                    let skip = pre_trigger_frames(boundary, chunk.first_frame, chunk.sample_rate);
                    if skip >= chunk.samples.len() {
                        continue;
                    }
                    let samples = &chunk.samples[skip..];
                    let captured_at =
                        chunk.captured_at + super::sample_span_delta(skip, chunk.sample_rate)?;
                    if !connected_sent {
                        LiveTelemetryEvent::DeviceConnected {
                            source: LiveAudioSource::Microphone,
                            device_name: device_name.clone(),
                            endpoint_id: endpoint_id.clone(),
                            sample_rate_hz: chunk.sample_rate,
                            channels: 1,
                            format_label: format!("multiplexed {} Hz mono", chunk.sample_rate),
                        }
                        .send(telemetry_sink);
                        accumulator = Some(WaveformAccumulator::new(chunk.sample_rate));
                        connected_sent = true;
                    }
                    if let Some(acc) = accumulator.as_mut() {
                        acc.push(samples);
                        if last_level_emit
                            .is_none_or(|at| at.elapsed() >= Duration::from_millis(12))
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
                                captured_at,
                                sample_rate_hz: chunk.sample_rate,
                                peak: batch.peak,
                                rms: batch.rms,
                                peak_dbfs: telemetry::amplitude_to_dbfs(batch.peak),
                                rms_dbfs: telemetry::amplitude_to_dbfs(batch.rms),
                                vad_probability: vad_level.and_then(SharedVadLevel::probability),
                                speech_active: vad_level
                                    .and_then(SharedVadLevel::speech_active)
                                    .unwrap_or(batch.peak >= 0.004),
                                waveform_peaks: batch.waveform_peaks,
                                queued_capture_secs: 0.0,
                                silent_secs,
                            }
                            .send(telemetry_sink);
                            last_level_emit = Some(now);
                        }
                    }
                    sink(samples, chunk.sample_rate, captured_at)?;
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

fn next_packet(
    lease: &mut MicSessionLease,
    cancellation: &CancellationScope,
    remaining: &mut Option<usize>,
) -> Result<Option<crate::daemon::CapturedAudioChunk>> {
    loop {
        // Freeze the accepted tail at stop. A shared master can continue
        // producing packets on behalf of an unrelated session.
        if cancellation.is_cancelled() || lease.cancellation_token().is_cancelled() {
            let tail = remaining.get_or_insert_with(|| lease.audio_receiver_mut().len());
            if *tail == 0 {
                return Ok(None);
            }
            *tail -= 1;
        }
        match lease.audio_receiver_mut().try_recv() {
            Ok(chunk) => return Ok(Some(chunk)),
            Err(TryRecvError::Closed) => return Ok(None),
            Err(TryRecvError::Lagged(count)) => {
                return Err(eyre::eyre!(
                    "Microphone broadcast overrun ({count} packets). Capture stopped. Earlier accepted audio will drain."
                ));
            }
            Err(TryRecvError::Empty) => {
                if remaining.is_some() {
                    return Ok(None);
                }
                if lease.device_stopped() {
                    // The producer could have published a final packet between
                    // the empty poll and this check. Drain before reporting it.
                    if !lease.audio_receiver_mut().is_empty() {
                        continue;
                    }
                    if cancellation.is_cancelled() || lease.cancellation_token().is_cancelled() {
                        return Ok(None);
                    }
                    return Err(eyre::eyre!(
                        "Microphone stopped producing audio. Check the selected device and permissions."
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

// An existing shared device may publish a packet whose first samples
// precede this lease. Round up, never replay those samples in the overlay.
fn pre_trigger_frames(boundary: Option<Instant>, at: Instant, rate: u32) -> usize {
    let Some(cut) = boundary.filter(|cut| *cut > at) else {
        return 0;
    };
    let delta = cut.duration_since(at);
    usize::try_from((delta.as_nanos() * u128::from(rate)).div_ceil(1_000_000_000))
        .unwrap_or(usize::MAX)
}
