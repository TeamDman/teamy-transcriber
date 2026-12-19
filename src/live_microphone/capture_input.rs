use super::LiveTelemetrySink;
use super::SharedVadLevel;
use crate::capture::LiveAudioSource;
use crate::capture::live::SampleSink;
use crate::capture::live::capture;
use eyre::Result;
use std::time::Duration;
use teamy_cancellation::CancellationScope;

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
}
