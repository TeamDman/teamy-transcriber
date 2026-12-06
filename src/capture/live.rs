//! Capture timestamped audio on a producer thread while the consumer processes queued packets.
use chrono::DateTime;
use chrono::Utc;
use eyre::Result;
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
#[cfg(windows)]
use std::time::Instant;

pub(crate) type SampleSink<'a> = dyn FnMut(&[f32], u32, DateTime<Utc>) -> Result<()> + 'a;

#[cfg(windows)]
const POLL_INTERVAL: Duration = Duration::from_millis(10);

#[cfg(windows)]
struct AudioPacket {
    samples: Vec<f32>,
    sample_rate: u32,
    captured_at: DateTime<Utc>,
}

#[cfg(windows)]
#[derive(Clone)]
struct PacketSender {
    sender: mpsc::Sender<AudioPacket>,
    queued_samples: Arc<AtomicUsize>,
}

#[cfg(windows)]
impl PacketSender {
    fn send(&self, samples: Vec<f32>, sample_rate: u32, captured_at: DateTime<Utc>) {
        let len = samples.len();
        self.queued_samples.fetch_add(len, Ordering::AcqRel);
        let packet = AudioPacket {
            samples,
            sample_rate,
            captured_at,
        };
        if self.sender.send(packet).is_err() {
            self.queued_samples.fetch_sub(len, Ordering::AcqRel);
        }
    }
}

#[cfg(windows)]
struct CaptureProducer<'a> {
    packet_sender: PacketSender,
    stop_requested: mpsc::Receiver<()>,
    cancellation: &'a CancellationScope,
    duration: Option<Duration>,
}

#[cfg(windows)]
impl CaptureProducer<'_> {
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
            self.stop_requested.try_recv() == Err(mpsc::TryRecvError::Empty)
                && !self.cancellation.is_cancelled()
                && deadline.is_none_or(|deadline| now < deadline)
        })
    }
}

#[cfg(windows)]
pub(crate) fn capture(
    source: LiveAudioSource,
    endpoint_id: Option<&str>,
    duration: Option<Duration>,
    cancellation: &CancellationScope,
    on_samples: &mut SampleSink<'_>,
) -> Result<()> {
    let (sender, receiver) = mpsc::channel();
    let queued_samples = Arc::new(AtomicUsize::new(0));
    std::thread::scope(|scope| {
        let (stop, stop_requested) = mpsc::channel();
        let producer = CaptureProducer {
            packet_sender: PacketSender {
                sender,
                queued_samples: Arc::clone(&queued_samples),
            },
            stop_requested,
            cancellation,
            duration,
        };
        let capture_thread = scope.spawn(move || match source {
            LiveAudioSource::Microphone => microphone::capture(endpoint_id, &producer),
            LiveAudioSource::Playback => playback::capture(endpoint_id, &producer),
        });
        let result = receiver.into_iter().try_for_each(|packet| {
            queued_samples.fetch_sub(packet.samples.len(), Ordering::AcqRel);
            on_samples(&packet.samples, packet.sample_rate, packet.captured_at)
        });
        drop(stop);
        let captured = capture_thread
            .join()
            .map_err(|_panic| eyre::eyre!("{} capture thread panicked", source.name()))
            .flatten();
        result.and(captured)
    })
}

#[cfg(not(windows))]
pub(crate) fn capture(
    source: LiveAudioSource,
    _endpoint_id: Option<&str>,
    _duration: Option<Duration>,
    _cancellation: &CancellationScope,
    _on_samples: &mut SampleSink<'_>,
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
    fn keeps_and_drains_packets_beyond_thirty_seconds() {
        let (sender, receiver) = mpsc::channel();
        let queued_samples = Arc::new(AtomicUsize::new(0));
        let queue = PacketSender {
            sender,
            queued_samples: Arc::clone(&queued_samples),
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
