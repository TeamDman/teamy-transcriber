use super::captured_audio_chunk::CapturedAudioChunk;
use super::mic_device_key::MicDeviceKey;
use crate::capture::LiveAudioSource;
use crate::capture::live::capture;
use eyre::Result;
use std::sync::Arc;
use std::thread::JoinHandle;
use teamy_cancellation::CancellationToken;

/// Callback invoked by a master capture listener for every captured mono PCM packet.
pub type AudioChunkPublisher = Arc<dyn Fn(CapturedAudioChunk) + Send + Sync>;

/// Platform/hardware boundary for starting one OS capture listener per microphone device.
pub trait MicCaptureDriver: Send + Sync + 'static {
    /// Start capturing audio for `device_key` until `cancellation` is requested.
    ///
    /// # Errors
    ///
    /// Returns an error if the capture thread cannot be spawned. On a later
    /// device failure, stop the master token with a device-only diagnostic
    /// after publishing the accepted tail. Never include PCM or speech.
    fn start_capture(
        &self,
        device_key: MicDeviceKey,
        cancellation: CancellationToken,
        publish: AudioChunkPublisher,
    ) -> Result<JoinHandle<()>>;
}

/// Production OS microphone capture driver backed by WASAPI / CPAL (`capture::live`).
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveMicCaptureDriver;

impl MicCaptureDriver for LiveMicCaptureDriver {
    fn start_capture(
        &self,
        device_key: MicDeviceKey,
        cancellation: CancellationToken,
        publish: AudioChunkPublisher,
    ) -> Result<JoinHandle<()>> {
        let label = device_key.display_label().to_owned();
        std::thread::Builder::new()
            .name(format!("daemon-mic-{}", sanitize_thread_suffix(&label)))
            .spawn(move || {
                let outcome = cancellation.with_scope(|scope| {
                    capture(
                        LiveAudioSource::Microphone,
                        device_key.endpoint_id(),
                        None,
                        &scope,
                        &mut |samples, sample_rate, captured_at, first_frame| {
                            publish(CapturedAudioChunk {
                                samples: Arc::from(samples),
                                sample_rate,
                                captured_at,
                                first_frame,
                            });
                            Ok(())
                        },
                        None,
                        None,
                    )
                });
                if let Err(error) = outcome
                    && !cancellation.is_cancelled()
                {
                    let failure = crate::diagnostic::bounded(&format!("{error:#}"), 480);
                    // The session tokens remain live to drain their queues.
                    cancellation.request_cancel(failure.clone());
                    tracing::warn!(
                        device = %device_key,
                        error = %failure,
                        "Daemon master microphone capture exited with error"
                    );
                }
            })
            .map_err(|error| eyre::eyre!("could not start master microphone capture: {error}"))
    }
}

fn sanitize_thread_suffix(label: &str) -> String {
    label
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .take(24)
        .collect()
}
