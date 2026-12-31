//! Synthetic device that publishes one accepted tail and a terminal cause.
use super::AudioChunkPublisher;
use super::CapturedAudioChunk;
use super::MicCaptureDriver;
use super::MicDeviceKey;
use super::MicSessionKind;
use super::MicSessionLease;
use super::MicrophoneMultiplexer;
use chrono::TimeDelta;
use chrono::Utc;
use eyre::Result;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationToken;

struct FailingInput;

impl MicCaptureDriver for FailingInput {
    fn start_capture(
        &self,
        _device_key: MicDeviceKey,
        cancellation: CancellationToken,
        publish: AudioChunkPublisher,
    ) -> Result<JoinHandle<()>> {
        Ok(std::thread::spawn(move || {
            publish(CapturedAudioChunk {
                samples: Arc::from([0.25; 160]),
                sample_rate: 16_000,
                // Deliberately backdate this *new* device's first packet.
                captured_at: Utc::now() - TimeDelta::seconds(3),
                first_frame: Instant::now().checked_sub(Duration::from_secs(1)).unwrap(),
            });
            cancellation.request_cancel("synthetic device disconnected");
        }))
    }
}

pub(crate) fn failing_lease() -> Result<MicSessionLease> {
    MicrophoneMultiplexer::with_driver(Arc::new(FailingInput)).acquire_session(
        MicDeviceKey::new(None),
        MicSessionKind::Studio,
        "fixture",
        "monitor",
    )
}
