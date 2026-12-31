//! A clocked, synthetic 16 kHz device. The source has an absolute onset.
//! It cannot replay a complete packet that predated the subscription.
use super::*;
use crate::daemon::AudioChunkPublisher;
use crate::daemon::CapturedAudioChunk;
use crate::daemon::MicCaptureDriver;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;

pub(super) const FRAMES: usize = 160;

pub(super) struct Probe {
    pub samples: Arc<[f32]>,
    pub from_subscription: bool,
    pub epoch: Mutex<Option<(Instant, DateTime<Utc>)>>,
    pub subscribed_us: AtomicU64,
    pub first_us: Arc<AtomicU64>,
    pub missed: AtomicUsize,
    pub done: Arc<AtomicBool>,
    pub starts: AtomicUsize,
}

impl Probe {
    pub fn new(mut samples: Vec<f32>) -> Self {
        // An unmistakable transient in the first packet, and a non-zero,
        // non-aligned tail. No device, user content, or pre-roll is involved.
        samples[..5].copy_from_slice(&[0.375, -0.625, 0.125, -0.25, 0.75]);
        samples.push(0.03125);
        Self {
            samples: samples.into(),
            from_subscription: false,
            epoch: Mutex::default(),
            subscribed_us: AtomicU64::default(),
            first_us: Arc::default(),
            missed: AtomicUsize::default(),
            done: Arc::default(),
            starts: AtomicUsize::default(),
        }
    }

    pub fn begin(&self, activation: &crate::live_microphone::Activation) -> Instant {
        self.done.store(false, Ordering::Release);
        self.first_us.store(0, Ordering::Release);
        let start = activation.start;
        *self.epoch.lock().unwrap() = Some((start, activation.opened_utc));
        start
    }
}

impl MicCaptureDriver for Probe {
    fn start_capture(
        &self,
        _key: MicDeviceKey,
        cancellation: CancellationToken,
        publish: AudioChunkPublisher,
    ) -> eyre::Result<JoinHandle<()>> {
        let (start, wall) = if self.from_subscription {
            (Instant::now(), Utc::now())
        } else {
            self.epoch
                .lock()
                .unwrap()
                .expect("device opened before activation")
        };
        self.starts.fetch_add(1, Ordering::Relaxed);
        let us = u64::try_from(start.elapsed().as_micros())?;
        self.subscribed_us.store(us, Ordering::Release);
        let skipped = usize::try_from(us / 10_000)?;
        self.missed.store(
            (skipped * FRAMES).min(self.samples.len()),
            Ordering::Release,
        );
        let source = Arc::clone(&self.samples);
        let done = Arc::clone(&self.done);
        let first = Arc::clone(&self.first_us);
        Ok(std::thread::spawn(move || {
            for (i, chunk) in source.chunks(FRAMES).enumerate().skip(skipped) {
                let ms = u64::try_from(i).unwrap() * 10;
                std::thread::sleep(Duration::from_millis(ms + 10).saturating_sub(start.elapsed()));
                if cancellation.is_cancelled() {
                    return;
                }
                let _ = first.compare_exchange(
                    0,
                    u64::try_from(start.elapsed().as_micros()).unwrap(),
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                );
                publish(CapturedAudioChunk {
                    samples: Arc::from(chunk),
                    sample_rate: 16_000,
                    captured_at: wall + TimeDelta::milliseconds(i64::try_from(ms).unwrap()),
                    first_frame: start + Duration::from_millis(ms),
                });
            }
            done.store(true, Ordering::Release);
            while !cancellation.is_cancelled() {
                std::thread::sleep(Duration::from_millis(2));
            }
        }))
    }
}
