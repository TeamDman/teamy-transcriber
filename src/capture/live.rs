//! Capture timestamped audio on a producer thread while the consumer processes queued packets.
use crate::live_microphone::LiveTelemetryEvent;
use crate::live_microphone::LiveTelemetrySink;
use crate::live_microphone::SharedVadLevel;
use crate::live_microphone::telemetry;
use chrono::DateTime;
use chrono::Utc;
use eyre::Result;
use std::sync::OnceLock;
use std::time::Duration;
use teamy_cancellation::CancellationScope;

#[cfg(windows)]
mod microphone;
#[cfg(windows)]
mod playback;
#[cfg(windows)]
mod playback_clock;

use super::LiveAudioSource;
#[cfg(windows)]
use chrono::TimeDelta;
#[cfg(windows)]
use std::sync::Arc;
#[cfg(windows)]
use std::sync::atomic::AtomicUsize;
#[cfg(windows)]
use std::sync::atomic::Ordering;
#[cfg(windows)]
use std::sync::mpsc;
use std::time::Instant;

pub(crate) type SampleSink<'a> = dyn FnMut(&[f32], u32, DateTime<Utc>) -> Result<()> + 'a;
type TimedSampleSink<'a> = dyn FnMut(&[f32], u32, DateTime<Utc>, Instant) -> Result<()> + 'a;

#[cfg(windows)]
const POLL_INTERVAL: Duration = Duration::from_millis(10);

#[cfg(windows)]
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(3);

#[cfg(windows)]
const SILENCE_WARNING_THRESHOLD_SECS: f32 = 3.0;

#[cfg(windows)]
const SILENCE_WARNING_INTERVAL: Duration = Duration::from_secs(10);

#[cfg(windows)]
const SILENT_PEAK_THRESHOLD: f32 = 0.001;

#[cfg(windows)]
const AUDIO_LEVEL_INTERVAL: Duration = Duration::from_millis(12);

#[cfg(windows)]
struct AudioPacket {
    samples: Vec<f32>,
    sample_rate: u32,
    captured_at: DateTime<Utc>,
    first_frame: Instant,
}

#[cfg(windows)]
#[derive(Clone)]
struct PacketSender {
    sender: mpsc::SyncSender<AudioPacket>,
    // 0 = ready, 1 = request an orderly stop, 2 = a callback could not enter.
    pressure: Arc<AtomicUsize>,
    queued_samples: Arc<AtomicUsize>,
    queued_packets: Arc<AtomicUsize>,
}

#[cfg(windows)]
impl PacketSender {
    const MAX_PACKETS: usize = 4096;
    const MAX_SAMPLES: usize = 2 * 1024 * 1024;

    // Playback does not use the microphone activation cut.
    fn send(&self, samples: Vec<f32>, sample_rate: u32, captured_at: DateTime<Utc>) {
        self.send_at(samples, sample_rate, captured_at, Instant::now());
    }

    fn send_at(
        &self,
        samples: Vec<f32>,
        sample_rate: u32,
        captured_at: DateTime<Utc>,
        first_frame: Instant,
    ) {
        let len = samples.len();
        if len == 0 || self.pressure.load(Ordering::Acquire) == 2 {
            return;
        }
        let Ok(before) = self
            .queued_samples
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(len)
                    .filter(|count| *count <= Self::MAX_SAMPLES)
            })
        else {
            self.pressure.store(2, Ordering::Release);
            return;
        };
        // Leave a quarter of the allocation for packets in flight while stopping.
        let count = self.queued_packets.fetch_add(1, Ordering::AcqRel) + 1;
        if before + len >= Self::MAX_SAMPLES * 3 / 4 || count >= Self::MAX_PACKETS * 3 / 4 {
            self.pressure.fetch_max(1, Ordering::AcqRel);
        }
        let packet = AudioPacket {
            samples,
            sample_rate,
            captured_at,
            first_frame,
        };
        if self.sender.try_send(packet).is_err() {
            self.pressure.store(2, Ordering::Release);
            self.queued_samples.fetch_sub(len, Ordering::AcqRel);
            self.queued_packets.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[cfg(windows)]
struct CaptureProducer<'a> {
    packet_sender: PacketSender,
    stop_requested: mpsc::Receiver<()>,
    cancellation: &'a CancellationScope,
    duration: Option<Duration>,
    telemetry: Option<LiveTelemetrySink>,
    device_name: Arc<OnceLock<String>>,
}

#[cfg(windows)]
impl CaptureProducer<'_> {
    fn device_connected(
        &self,
        source: LiveAudioSource,
        device_name: &str,
        endpoint_id: Option<&str>,
        sample_rate_hz: u32,
        channels: u16,
        format_label: String,
    ) {
        let _ = self.device_name.set(device_name.to_owned());
        LiveTelemetryEvent::DeviceConnected {
            source,
            device_name: device_name.to_owned(),
            endpoint_id: endpoint_id.map(str::to_owned),
            sample_rate_hz,
            channels,
            format_label,
        }
        .send(self.telemetry.as_ref());
    }

    fn start(
        &self,
        source: LiveAudioSource,
        sample_rate: u32,
    ) -> Result<impl FnMut() -> bool + '_> {
        const BACKLOG_WARNING_SECONDS: usize = 30;
        const WARNING_INTERVAL: Duration = Duration::from_secs(2);
        let now = Instant::now();
        let deadline = self
            .duration
            .map(|duration| {
                now.checked_add(duration)
                    .ok_or_else(|| eyre::eyre!("capture duration is too large"))
            })
            .transpose()?;
        let mut next_warning = now + WARNING_INTERVAL;
        let samples_per_second = usize::try_from(sample_rate)?;
        tracing::info!(
            "Recording {}. Ctrl+C stops capture and drains transcription.",
            source.name()
        );
        Ok(move || {
            let now = Instant::now();
            if now >= next_warning {
                next_warning = now + WARNING_INTERVAL;
                let queued = self.packet_sender.queued_samples.load(Ordering::Acquire);
                if queued > samples_per_second.saturating_mul(BACKLOG_WARNING_SECONDS) {
                    tracing::warn!(
                        source = source.name(),
                        buffered_seconds = queued / samples_per_second,
                        queued_samples = queued,
                        "Audio backlog is over 30 seconds. Capture is continuing."
                    );
                }
            }
            self.packet_sender.pressure.load(Ordering::Acquire) == 0
                && self.stop_requested.try_recv() == Err(mpsc::TryRecvError::Empty)
                && !self.cancellation.is_cancelled()
                && deadline.is_none_or(|deadline| now < deadline)
        })
    }
}

#[cfg(windows)]
struct CaptureHeartbeat<'a> {
    source: LiveAudioSource,
    device_name: &'a Arc<OnceLock<String>>,
    telemetry: Option<&'a LiveTelemetrySink>,
    vad_level: Option<&'a SharedVadLevel>,
    started_at: Instant,
    next_heartbeat: Instant,
    sample_rate_hz: u32,
    captured_samples: u64,
    silent_samples: usize,
    last_silence_warning: Option<Instant>,
    last_audio_level: Option<Instant>,
    waveform: telemetry::WaveformAccumulator,
}

#[cfg(windows)]
impl<'a> CaptureHeartbeat<'a> {
    fn new(
        source: LiveAudioSource,
        device_name: &'a Arc<OnceLock<String>>,
        telemetry: Option<&'a LiveTelemetrySink>,
        vad_level: Option<&'a SharedVadLevel>,
        sample_rate_hz: u32,
    ) -> Self {
        let now = Instant::now();
        Self {
            source,
            device_name,
            telemetry,
            vad_level,
            started_at: now,
            next_heartbeat: now + HEARTBEAT_INTERVAL,
            sample_rate_hz,
            captured_samples: 0,
            silent_samples: 0,
            last_silence_warning: None,
            last_audio_level: None,
            waveform: telemetry::WaveformAccumulator::new(sample_rate_hz),
        }
    }

    fn observe(&mut self, packet: &AudioPacket, queued_samples: usize) {
        self.waveform.push(&packet.samples);
        let (peak, rms) = telemetry::level_stats(&packet.samples);
        let peak_dbfs = telemetry::amplitude_to_dbfs(peak);
        let rms_dbfs = telemetry::amplitude_to_dbfs(rms);
        self.captured_samples = self
            .captured_samples
            .saturating_add(u64::try_from(packet.samples.len()).unwrap_or(u64::MAX));
        if peak < SILENT_PEAK_THRESHOLD {
            self.silent_samples = self.silent_samples.saturating_add(packet.samples.len());
        } else {
            self.silent_samples = 0;
        }
        let silent_secs = telemetry::samples_to_secs(self.silent_samples, self.sample_rate_hz);
        let queued_capture_secs = telemetry::samples_to_secs(queued_samples, self.sample_rate_hz);
        let now = Instant::now();
        let elapsed_secs = now.saturating_duration_since(self.started_at).as_secs_f32();
        let device_name = self.device_name.get().map_or("unknown", String::as_str);
        if now >= self.next_heartbeat {
            self.next_heartbeat = now + HEARTBEAT_INTERVAL;
            tracing::debug!(
                source = self.source.name(),
                device_name,
                elapsed_secs = %format!("{elapsed_secs:.1}"),
                peak_dbfs = %format!("{peak_dbfs:.1}"),
                rms_dbfs = %format!("{rms_dbfs:.1}"),
                queued_audio_secs = %format!("{queued_capture_secs:.1}"),
                "Live audio capture heartbeat"
            );
        }
        if matches!(self.source, LiveAudioSource::Microphone)
            && silent_secs >= SILENCE_WARNING_THRESHOLD_SECS
            && self
                .last_silence_warning
                .is_none_or(|last| now.saturating_duration_since(last) >= SILENCE_WARNING_INTERVAL)
        {
            self.last_silence_warning = Some(now);
            tracing::warn!(
                device_name,
                silent_secs = %format!("{silent_secs:.1}"),
                peak_dbfs = %format!("{peak_dbfs:.1}"),
                "Microphone input appears silent; check hardware mute switch, Windows input gain, or selected device"
            );
        }
        if self.waveform.has_bins()
            && self
                .last_audio_level
                .is_none_or(|last| now.saturating_duration_since(last) >= AUDIO_LEVEL_INTERVAL)
            && let Some(batch) = self.waveform.take_batch()
        {
            self.last_audio_level = Some(now);
            let batch_peak_dbfs = telemetry::amplitude_to_dbfs(batch.peak);
            let batch_rms_dbfs = telemetry::amplitude_to_dbfs(batch.rms);
            LiveTelemetryEvent::AudioLevel {
                source: self.source,
                captured_at: packet.captured_at,
                sample_rate_hz: self.sample_rate_hz,
                peak: batch.peak,
                rms: batch.rms,
                peak_dbfs: batch_peak_dbfs,
                rms_dbfs: batch_rms_dbfs,
                vad_probability: self.vad_level.and_then(SharedVadLevel::probability),
                speech_active: self
                    .vad_level
                    .and_then(SharedVadLevel::speech_active)
                    .unwrap_or(batch.peak >= SILENT_PEAK_THRESHOLD),
                waveform_peaks: batch.waveform_peaks,
                queued_capture_secs,
                silent_secs,
            }
            .send(self.telemetry);
        }
    }
}

#[cfg(windows)]
pub(crate) fn capture(
    source: LiveAudioSource,
    endpoint_id: Option<&str>,
    duration: Option<Duration>,
    cancellation: &CancellationScope,
    on_samples: &mut TimedSampleSink<'_>,
    telemetry: Option<&LiveTelemetrySink>,
    vad_level: Option<&SharedVadLevel>,
) -> Result<()> {
    let (sender, receiver) = mpsc::sync_channel(PacketSender::MAX_PACKETS);
    let pressure = Arc::new(AtomicUsize::new(0));
    let queued_samples = Arc::new(AtomicUsize::new(0));
    let queued_packets = Arc::new(AtomicUsize::new(0));
    let device_name = Arc::new(OnceLock::new());
    std::thread::scope(|scope| {
        let (stop, stop_requested) = mpsc::channel();
        let producer = CaptureProducer {
            packet_sender: PacketSender {
                sender,
                queued_samples: Arc::clone(&queued_samples),
                queued_packets: Arc::clone(&queued_packets),
                pressure: Arc::clone(&pressure),
            },
            stop_requested,
            cancellation,
            duration,
            telemetry: telemetry.cloned(),
            device_name: Arc::clone(&device_name),
        };
        let capture_thread = scope.spawn(move || match source {
            LiveAudioSource::Microphone => microphone::capture(endpoint_id, &producer),
            LiveAudioSource::Playback => playback::capture(endpoint_id, &producer),
        });
        let mut heartbeat = None;
        let result = receiver.into_iter().try_for_each(|packet| {
            queued_packets.fetch_sub(1, Ordering::AcqRel);
            let queued = queued_samples
                .fetch_sub(packet.samples.len(), Ordering::AcqRel)
                .saturating_sub(packet.samples.len());
            let heartbeat = heartbeat.get_or_insert_with(|| {
                CaptureHeartbeat::new(
                    source,
                    &device_name,
                    telemetry,
                    vad_level,
                    packet.sample_rate,
                )
            });
            heartbeat.observe(&packet, queued);
            on_samples(
                &packet.samples,
                packet.sample_rate,
                packet.captured_at,
                packet.first_frame,
            )
        });
        drop(stop);
        let captured = capture_thread
            .join()
            .map_err(|_panic| eyre::eyre!("{} capture thread panicked", source.name()))
            .flatten();
        result.map_err(|error| eyre::eyre!(
            "{} capture consumer stopped. {} additional packets ({} samples) could not be processed: {error:#}",
            source.name(), queued_packets.load(Ordering::Acquire), queued_samples.load(Ordering::Acquire)
        ))?;
        captured?;
        match pressure.load(Ordering::Acquire) {
            0 => Ok(()),
            1 => Err(eyre::eyre!(
                "{} capture paused at the packet memory limit. Accepted audio was drained.",
                source.name()
            )),
            _ => Err(eyre::eyre!(
                "{} capture queue full. Accepted audio was drained but incoming audio could not be admitted.",
                source.name()
            )),
        }
    })
}

#[cfg(not(windows))]
pub(crate) fn capture(
    source: LiveAudioSource,
    _endpoint_id: Option<&str>,
    _duration: Option<Duration>,
    _cancellation: &CancellationScope,
    _on_samples: &mut TimedSampleSink<'_>,
    _telemetry: Option<&LiveTelemetrySink>,
    _vad_level: Option<&SharedVadLevel>,
) -> Result<()> {
    eyre::bail!(
        "live {} capture is currently implemented for Windows only",
        source.name()
    );
}

#[cfg(windows)]
fn sample_duration(frames: u32, sample_rate: u32) -> TimeDelta {
    TimeDelta::nanoseconds(i64::from(frames) * 1_000_000_000 / i64::from(sample_rate))
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;

    #[test]
    fn overloaded_callback_never_blocks_or_replaces_accepted_audio() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let queue = PacketSender {
            sender,
            pressure: Arc::default(),
            queued_samples: Arc::default(),
            queued_packets: Arc::default(),
        };
        queue.send(vec![1.], 16_000, Utc::now());
        queue.send(vec![2.], 16_000, Utc::now());
        assert_eq!(queue.pressure.load(Ordering::Acquire), 2);
        assert_eq!(queue.queued_samples.load(Ordering::Acquire), 1);
        assert_eq!(queue.queued_packets.load(Ordering::Acquire), 1);
        assert_eq!(receiver.try_recv().unwrap().samples, vec![1.]);
        queue.send(vec![3.], 16_000, Utc::now());
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn either_small_packets_or_large_samples_requests_stop_before_the_hard_limit() {
        for (count, len) in [
            (PacketSender::MAX_PACKETS * 3 / 4, 1),
            (3, PacketSender::MAX_SAMPLES / 4),
        ] {
            let (sender, receiver) = mpsc::sync_channel(PacketSender::MAX_PACKETS);
            let queue = PacketSender {
                sender,
                pressure: Arc::default(),
                queued_samples: Arc::default(),
                queued_packets: Arc::default(),
            };
            for _ in 0..count {
                assert_eq!(queue.pressure.load(Ordering::Acquire), 0);
                queue.send(vec![0.125; len], 16_000, Utc::now());
            }
            assert_eq!(queue.pressure.load(Ordering::Acquire), 1);
            queue.send(vec![0.25], 16_000, Utc::now());
            assert_eq!(queue.queued_packets.load(Ordering::Acquire), count + 1);
            assert_eq!(
                receiver.try_iter().map(|p| p.samples.len()).sum::<usize>(),
                count * len + 1
            );
        }
    }

    #[test]
    fn keeps_and_drains_packets_beyond_thirty_seconds() {
        let (sender, receiver) = mpsc::sync_channel(PacketSender::MAX_PACKETS);
        let queued_samples = Arc::new(AtomicUsize::new(0));
        let queue = PacketSender {
            sender,
            pressure: Arc::default(),
            queued_samples: Arc::clone(&queued_samples),
            queued_packets: Arc::default(),
        };
        let captured_at = Utc::now();
        // 1000 samples per second and 10 samples per callback.
        for _ in 0..3_001 {
            queue.send(vec![0.; 10], 1_000, captured_at);
        }
        drop(queue);
        assert_eq!(queued_samples.load(Ordering::Acquire), 30_010);
        let drained_samples: usize = receiver
            .into_iter()
            .map(|packet| {
                assert_eq!(packet.sample_rate, 1_000);
                assert_eq!(packet.captured_at, captured_at);
                packet.samples.len()
            })
            .sum();
        assert_eq!(drained_samples, 30_010);
    }
}
