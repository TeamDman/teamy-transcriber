use super::LiveTelemetrySink;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use crate::native_whisper::cuda::CudaWhisperOptions;
use std::path::PathBuf;
use std::time::Duration;

pub struct LiveTranscriptionOptions {
    pub(crate) cuda: CudaWhisperOptions,
    pub(crate) chunk_ms: MicrophoneChunkMilliseconds,
    pub(crate) keep_recording: bool,
    pub(crate) inactivity: Option<Duration>,
    pub(crate) transcript_file: Option<PathBuf>,
    /// Optional UI sink for device, level, model-stage, and window events.
    pub(crate) telemetry: Option<LiveTelemetrySink>,
}

impl std::fmt::Debug for LiveTranscriptionOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveTranscriptionOptions")
            .field("cuda", &self.cuda)
            .field("chunk_ms", &self.chunk_ms)
            .field("keep_recording", &self.keep_recording)
            .field("inactivity", &self.inactivity)
            .field("transcript_file", &self.transcript_file)
            .field("telemetry", &self.telemetry.is_some())
            .finish()
    }
}
