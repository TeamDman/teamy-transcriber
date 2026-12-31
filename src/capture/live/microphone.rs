mod packet_clock;
use super::CaptureProducer;
use super::POLL_INTERVAL;
use super::PacketSender;
use super::sample_duration;
use crate::capture::LiveAudioSource;
use chrono::DateTime;
use chrono::TimeDelta;
use chrono::Utc;
use cpal::traits::DeviceTrait;
use cpal::traits::HostTrait;
use cpal::traits::StreamTrait;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use packet_clock::PacketClock;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::mpsc;
use std::time::Duration;
use std::time::Instant;

const MAX_QPC_WALL_SKEW: TimeDelta = TimeDelta::seconds(3);
const FALLBACK_RESYNC_GAP: TimeDelta = TimeDelta::milliseconds(250);
const BAD_QPC_REANCHOR_THRESHOLD: usize = 5;
// Same discontinuity as WindowRecorder. A one-packet clock excursion
// alone must not manufacture two gaps in a continuous stream.
const WINDOW_GAP: TimeDelta = TimeDelta::milliseconds(50);

trait ClockInstant: Copy + Ord {
    fn elapsed_since(self, earlier: Self) -> Option<Duration>;
}

impl ClockInstant for cpal::StreamInstant {
    fn elapsed_since(self, earlier: Self) -> Option<Duration> {
        self.duration_since(&earlier)
    }
}

/// Correlates CPAL's hardware capture QPC instant with UTC without relying on
/// `InputStreamTimestamp::callback`, which on WASAPI can start at `0` or lag
/// behind `capture` by a few microseconds due to coarser `IAudioClock` ticks.
#[derive(Debug)]
struct MicrophoneClock<T> {
    origin: Option<(T, DateTime<Utc>)>,
    prev_capture: Option<T>,
    expected_next: Option<DateTime<Utc>>,
    valid_qpc_packets: usize,
    consecutive_bad_qpc: usize,
    last_bad_capture: Option<T>,
}

impl<T> Default for MicrophoneClock<T> {
    fn default() -> Self {
        Self {
            origin: None,
            prev_capture: None,
            expected_next: None,
            valid_qpc_packets: 0,
            consecutive_bad_qpc: 0,
            last_bad_capture: None,
        }
    }
}

impl<T: ClockInstant> MicrophoneClock<T> {
    fn packet_time(
        &mut self,
        capture: T,
        frames: u32,
        rate: u32,
        now: DateTime<Utc>,
    ) -> DateTime<Utc> {
        if frames == 0 {
            return self.expected_next.unwrap_or(now);
        }
        let duration = sample_duration(frames, rate);
        let wall_captured_at = now - duration;
        let Some((origin_qpc, origin_utc)) = self.origin else {
            self.origin = Some((capture, wall_captured_at));
            self.prev_capture = Some(capture);
            self.expected_next = Some(wall_captured_at + duration);
            return wall_captured_at;
        };

        let advancing = self.prev_capture.is_none_or(|prev| capture > prev);
        let qpc_utc = if advancing {
            signed_delta(capture, origin_qpc)
                .and_then(|offset| origin_utc.checked_add_signed(offset))
                .filter(|candidate| (*candidate - wall_captured_at).abs() < MAX_QPC_WALL_SKEW)
                .filter(|candidate| {
                    self.expected_next.is_none_or(|expected| {
                        (*candidate - expected).abs() < WINDOW_GAP
                            || (wall_captured_at - expected).abs() >= WINDOW_GAP
                    })
                })
        } else {
            None
        };

        if let Some(captured_at) = qpc_utc {
            self.prev_capture = Some(capture);
            self.valid_qpc_packets = self.valid_qpc_packets.saturating_add(1);
            self.consecutive_bad_qpc = 0;
            self.last_bad_capture = None;
            self.expected_next = Some(captured_at + duration);
            return captured_at;
        }

        // A driver can reset its counter below the last accepted capture.
        // Require a new increasing sequence, not a string of stuck zeros.
        self.consecutive_bad_qpc = if self.last_bad_capture.is_some_and(|prev| capture > prev) {
            self.consecutive_bad_qpc.saturating_add(1)
        } else {
            1
        };
        self.last_bad_capture = Some(capture);
        let fallback = match self.expected_next {
            Some(expected) if (wall_captured_at - expected).abs() < FALLBACK_RESYNC_GAP => expected,
            _ => wall_captured_at,
        };
        if (advancing && self.valid_qpc_packets == 0)
            || self.consecutive_bad_qpc >= BAD_QPC_REANCHOR_THRESHOLD
        {
            self.origin = Some((capture, fallback));
            self.prev_capture = Some(capture);
            self.consecutive_bad_qpc = 0;
            self.last_bad_capture = None;
        } else if self.valid_qpc_packets == 0 {
            self.prev_capture = Some(capture);
        }
        self.expected_next = Some(fallback + duration);
        fallback
    }
}

fn signed_delta<T: ClockInstant>(current: T, origin: T) -> Option<TimeDelta> {
    current
        .elapsed_since(origin)
        .and_then(|elapsed| TimeDelta::from_std(elapsed).ok())
        .or_else(|| {
            origin
                .elapsed_since(current)
                .and_then(|elapsed| TimeDelta::from_std(elapsed).ok())
                .map(|elapsed| -elapsed)
        })
}

fn input_stream<S: cpal::SizedSample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    queue: PacketSender,
    callback: Arc<OnceLock<Duration>>,
    requested: Instant,
    fail: mpsc::SyncSender<cpal::StreamError>,
) -> std::result::Result<cpal::Stream, cpal::BuildStreamError>
where
    f32: cpal::FromSample<S>,
{
    let channels = usize::from(config.channels);
    let channel_count = f32::from(config.channels);
    let rate = config.sample_rate.0;
    let mut clock = MicrophoneClock::default();
    let mut packet_clock = PacketClock::default();
    device.build_input_stream(
        config,
        move |data: &[S], info| {
            // Timestamp the first frame before conversion, queuing and
            // publication. Only the journal uses the wall-clock estimate.
            let arrived = Instant::now();
            if !data.is_empty() {
                callback.get_or_init(|| arrived.duration_since(requested));
            }
            let frames = u32::try_from(data.len() / channels).unwrap_or(u32::MAX);
            let timestamp = info.timestamp();
            let first_frame = packet_clock.first_frame(
                timestamp.capture,
                timestamp.callback,
                frames,
                rate,
                arrived,
            );
            let captured_at = clock.packet_time(timestamp.capture, frames, rate, Utc::now());
            let mono = data
                .chunks_exact(channels)
                .map(|frame| {
                    frame
                        .iter()
                        .copied()
                        .map(<f32 as cpal::FromSample<S>>::from_sample_)
                        .sum::<f32>()
                        / channel_count
                })
                .collect();
            queue.send_at(mono, rate, captured_at, first_frame);
        },
        move |error| {
            let _ = fail.try_send(error);
        },
        None,
    )
}

pub(super) fn capture(endpoint_id: Option<&str>, producer: &CaptureProducer<'_>) -> Result<()> {
    if producer.cancellation.is_cancelled() {
        return Ok(());
    }
    let requested = Instant::now();
    let first = Arc::new(OnceLock::new());
    let device = select_device(endpoint_id)?;
    let supported = device.default_input_config()?;
    let config = supported.config();
    ensure!(
        config.channels > 0 && config.sample_rate.0 > 0,
        "invalid microphone format"
    );
    let rate = config.sample_rate.0;
    let configured = requested.elapsed();
    if producer.cancellation.is_cancelled() {
        return Ok(());
    }
    let (fail, errors) = mpsc::sync_channel(1);
    macro_rules! stream {
        ($sample:ty) => {
            input_stream::<$sample>(
                &device,
                &config,
                producer.packet_sender.clone(),
                Arc::clone(&first),
                requested,
                fail,
            )?
        };
    }
    let stream = match supported.sample_format() {
        cpal::SampleFormat::I8 => stream!(i8),
        cpal::SampleFormat::I16 => stream!(i16),
        cpal::SampleFormat::I32 => stream!(i32),
        cpal::SampleFormat::I64 => stream!(i64),
        cpal::SampleFormat::U8 => stream!(u8),
        cpal::SampleFormat::U16 => stream!(u16),
        cpal::SampleFormat::U32 => stream!(u32),
        cpal::SampleFormat::U64 => stream!(u64),
        cpal::SampleFormat::F32 => stream!(f32),
        cpal::SampleFormat::F64 => stream!(f64),
        format => {
            eyre::bail!("unsupported microphone sample format: {format}");
        }
    };
    if producer.cancellation.is_cancelled() {
        return Ok(());
    }
    stream.play().wrap_err("starting microphone capture")?;
    let playing = requested.elapsed();
    // The friendly name and connection UI do not gate device startup.
    report_connection(&device, &supported, &config, endpoint_id, producer);
    let mut reported = false;
    let mut running = producer.start(LiveAudioSource::Microphone, rate)?;
    while running() {
        if !reported && let Some(callback) = first.get() {
            reported = true;
            tracing::info!(
                target: "teamy_transcriber::activation",
                configuration_us = configured.as_micros(),
                playing_us = playing.as_micros(),
                first_callback_us = callback.as_micros(),
                "Microphone device startup"
            );
        }
        match errors.recv_timeout(POLL_INTERVAL) {
            Ok(error) => return Err(error).wrap_err("microphone stream failed"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                eyre::bail!("microphone stream disconnected");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    drop(stream);
    if let Ok(error) = errors.try_recv() {
        return Err(error).wrap_err("microphone stream failed");
    }
    Ok(())
}

fn report_connection(
    device: &cpal::Device,
    supported: &cpal::SupportedStreamConfig,
    config: &cpal::StreamConfig,
    endpoint_id: Option<&str>,
    producer: &CaptureProducer<'_>,
) {
    let rate = config.sample_rate.0;
    let device_name = device
        .name()
        .unwrap_or_else(|_| "Unknown microphone".to_string());
    producer.device_connected(
        LiveAudioSource::Microphone,
        &device_name,
        endpoint_id,
        rate,
        config.channels,
        format!(
            "{:?} {rate} Hz {} ch",
            supported.sample_format(),
            config.channels
        ),
    );
    tracing::info!(
        device_name = %device_name,
        endpoint_id = ?endpoint_id,
        sample_rate_hz = rate,
        channels = config.channels,
        sample_format = ?supported.sample_format(),
        "Connected to microphone input"
    );
}

fn select_device(endpoint_id: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if let Some(id) = endpoint_id {
        let name = crate::capture::list_audio_input_devices()?
            .into_iter()
            .find(|device| device.id == id)
            .ok_or_else(|| eyre::eyre!("selected microphone is unavailable"))?
            .name;
        let mut matches = host
            .input_devices()?
            .filter(|device| device.name().ok().as_ref() == Some(&name));
        let device = matches
            .next()
            .ok_or_else(|| eyre::eyre!("selected microphone is unavailable to CPAL"))?;
        ensure!(
            matches.next().is_none(),
            "multiple microphones share this friendly name"
        );
        Ok(device)
    } else {
        host.default_input_device()
            .ok_or_else(|| eyre::eyre!("no default microphone is available"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
    struct TestInstant(u64);

    impl ClockInstant for TestInstant {
        fn elapsed_since(self, earlier: Self) -> Option<Duration> {
            self.0.checked_sub(earlier.0).map(Duration::from_nanos)
        }
    }

    #[test]
    fn continuous_wasapi_capture_timestamps_never_trigger_false_gaps() {
        let mut clock = MicrophoneClock::default();
        let start = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let base_qpc_ns = 14_538_154_182_400_u64;
        let mut expected_next: Option<DateTime<Utc>> = None;

        for packet in 0..50_u64 {
            let cap = TestInstant(base_qpc_ns + packet * 10_000_000);
            let now = start + TimeDelta::milliseconds(i64::try_from((packet + 1) * 10).unwrap());
            let captured_at = clock.packet_time(cap, 480, 48_000, now);
            if let Some(expected) = expected_next {
                assert!(
                    (captured_at - expected).abs() < TimeDelta::milliseconds(2),
                    "packet {packet} jumped by {} ms",
                    (captured_at - expected).num_milliseconds()
                );
            }
            expected_next = Some(captured_at + sample_duration(480, 48_000));
        }
    }

    #[test]
    fn zero_initial_or_stuck_qpc_heals_without_splitting_windows() {
        let mut clock = MicrophoneClock::default();
        let start = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        // Packet 0 reports 0; packets 1..10 report real uptime QPC.
        let t0 = clock.packet_time(
            TestInstant(0),
            480,
            48_000,
            start + TimeDelta::milliseconds(10),
        );
        let t1 = clock.packet_time(
            TestInstant(14_538_010_000_000),
            480,
            48_000,
            start + TimeDelta::milliseconds(20),
        );
        let t2 = clock.packet_time(
            TestInstant(14_538_020_000_000),
            480,
            48_000,
            start + TimeDelta::milliseconds(30),
        );
        assert_eq!((t1 - t0).num_milliseconds(), 10);
        assert_eq!((t2 - t1).num_milliseconds(), 10);

        // Broken driver stuck at 0 on every packet stays monotonic and gap-free.
        let mut stuck = MicrophoneClock::default();
        let mut prev = stuck.packet_time(
            TestInstant(0),
            480,
            48_000,
            start + TimeDelta::milliseconds(10),
        );
        for packet in 1..20_u64 {
            let now = start + TimeDelta::milliseconds(i64::try_from((packet + 1) * 10).unwrap());
            let next = stuck.packet_time(TestInstant(0), 480, 48_000, now);
            assert_eq!((next - prev).num_milliseconds(), 10);
            prev = next;
        }
    }

    #[test]
    fn callback_lag_and_a_forward_qpc_spike_do_not_create_packet_sized_recordings() {
        let mut clock = MicrophoneClock::default();
        let start = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let mut previous = None;
        let mut legacy_lengths = vec![0_u32];
        // Reproduce the pre-865fdd9 path: callback zero at origin and
        // intermittently behind capture. The clock alternates between an
        // uptime-sized offset and the wall-clock fallback.
        for packet in 0_u32..20 {
            let valid = matches!(packet,1..=3|9..=19);
            let capture = TestInstant(14_538_000_000_000 + u64::from(packet) * 10_000_000);
            let callback = if packet == 0 {
                TestInstant(0)
            } else if valid {
                TestInstant(capture.0 + 500)
            } else {
                TestInstant(capture.0 - 500)
            };
            let now = start + TimeDelta::milliseconds(i64::from(packet + 1) * 10);
            let legacy = if callback.elapsed_since(capture).is_some() {
                start + TimeDelta::milliseconds(10) + signed_delta(capture, TestInstant(0)).unwrap()
            } else {
                now - TimeDelta::milliseconds(10)
            };
            if let Some(prior) = previous {
                let step: TimeDelta = legacy - prior;
                if (step - TimeDelta::milliseconds(10)).abs() >= WINDOW_GAP {
                    legacy_lengths.push(0);
                }
            }
            *legacy_lengths.last_mut().unwrap() += 10;
            previous = Some(legacy);
            // New code also rejects an advancing but inconsistent hardware tick.
            let input = if packet == 8 {
                TestInstant(capture.0 + 110_000_000)
            } else {
                capture
            };
            let at = clock.packet_time(input, 480, 48_000, now);
            assert_eq!(at, now - TimeDelta::milliseconds(10));
        }
        assert_eq!(legacy_lengths, [10, 30, 50, 110]);
    }

    #[test]
    fn backward_reset_needs_a_stable_new_capture_clock() {
        let mut clock = MicrophoneClock::default();
        let start = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let uptime = 14_538_000_000_000;
        let mut step = 0;
        let mut push = |clock: &mut MicrophoneClock<TestInstant>, tick| {
            let expected = start + TimeDelta::milliseconds(step);
            step += 10;
            let actual = clock.packet_time(
                TestInstant(tick),
                480,
                48_000,
                expected + TimeDelta::milliseconds(10),
            );
            assert_eq!(actual, expected);
        };
        push(&mut clock, uptime);
        push(&mut clock, uptime + 10_000_000);
        let previous = clock.origin;
        for _ in 0..9 {
            push(&mut clock, 0);
        }
        assert_eq!(clock.origin, previous);
        for packet in 1..=10 {
            push(&mut clock, packet * 10_000_000);
        }
        assert_ne!(clock.origin, previous);
        assert_eq!(clock.prev_capture, Some(TestInstant(100_000_000)));
        assert_eq!(clock.consecutive_bad_qpc, 0);
        assert!(clock.valid_qpc_packets >= 6);
        let before = clock.origin;
        clock.packet_time(TestInstant(0), 0, 48_000, start);
        assert_eq!(before, clock.origin);
    }

    #[test]
    fn real_discontinuity_is_preserved() {
        let mut clock = MicrophoneClock::default();
        let start = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let base_qpc_ns = 14_538_000_000_000_u64;
        let t0 = clock.packet_time(
            TestInstant(base_qpc_ns),
            480,
            48_000,
            start + TimeDelta::milliseconds(10),
        );
        let t1 = clock.packet_time(
            TestInstant(base_qpc_ns + 2_000_000_000),
            480,
            48_000,
            start + TimeDelta::milliseconds(2_010),
        );
        assert_eq!((t1 - t0).num_milliseconds(), 2_000);
    }
}
