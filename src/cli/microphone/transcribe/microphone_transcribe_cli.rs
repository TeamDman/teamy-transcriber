use crate::capture::LiveAudioSource;
use crate::cli::live_transcribe_args::LiveTranscribeArgs;
pub use crate::cli::live_transcribe_mode::LiveTranscribeMode as MicrophoneTranscribeMode;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Print microphone transcription live, then drain and exit on Ctrl+C or duration.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct MicrophoneTranscribeArgs {
    /// Microphone endpoint ID from microphone list; defaults to the Windows default microphone.
    #[facet(args::named)]
    pub device_id: Option<String>,
    #[facet(flatten)]
    live: LiveTranscribeArgs,
}

impl MicrophoneTranscribeArgs {
    /// # Errors
    /// Returns capture, model, persistence or output errors with recovery information.
    pub fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        self.live.invoke(
            app_home,
            cache_home,
            cancellation,
            [(LiveAudioSource::Microphone, self.device_id)],
        )
    }
}
