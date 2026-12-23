use crate::capture::LiveAudioSource;
use crate::cli::live_transcribe_args::LiveTranscribeArgs;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Transcribe microphone and playback audio with one shared set of models.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct TranscriptLiveArgs {
    /// Microphone endpoint ID from microphone list; defaults to the Windows default microphone.
    #[facet(args::named)]
    pub mic_device_id: Option<String>,
    /// Playback endpoint ID from playback list; defaults to the Windows default playback device.
    #[facet(args::named)]
    pub playback_device_id: Option<String>,
    #[facet(flatten, default)]
    live: LiveTranscribeArgs,
}

impl TranscriptLiveArgs {
    pub(in crate::cli::transcript) fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        self.live.invoke(
            app_home,
            cache_home,
            cancellation,
            [
                (LiveAudioSource::Microphone, self.mic_device_id),
                (LiveAudioSource::Playback, self.playback_device_id),
            ],
        )
    }
}
