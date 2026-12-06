use crate::capture::LiveAudioSource;
use crate::capture::live::SampleSink;
use crate::capture::live::capture;
use eyre::Result;
use std::time::Duration;
use teamy_cancellation::CancellationScope;

type Capture<'a> = dyn FnOnce(&CancellationScope, &mut SampleSink<'_>) -> Result<()> + Send + 'a;

pub(crate) struct CaptureInput<'a> {
    pub(super) source: LiveAudioSource,
    pub(super) capture: Box<Capture<'a>>,
}

impl<'a> CaptureInput<'a> {
    pub(super) fn new(
        source: LiveAudioSource,
        run: impl FnOnce(&CancellationScope, &mut SampleSink<'_>) -> Result<()> + Send + 'a,
    ) -> Self {
        Self {
            source,
            capture: Box::new(run),
        }
    }
}

impl CaptureInput<'static> {
    pub(crate) fn device(
        source: LiveAudioSource,
        endpoint_id: Option<String>,
        duration: Option<Duration>,
    ) -> Self {
        Self::new(source, move |cancellation, sink| {
            capture(source, endpoint_id.as_deref(), duration, cancellation, sink)
        })
    }
}
