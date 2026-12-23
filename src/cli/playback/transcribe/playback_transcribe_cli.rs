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

/// Print Windows playback transcription live. By default, capture audio from the default playback device.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct PlaybackTranscribeArgs {
    /// Playback endpoint ID from playback list; defaults to the Windows default playback device.
    #[facet(args::named)]
    pub device_id: Option<String>,
    #[facet(flatten, default)]
    live: LiveTranscribeArgs,
}

impl PlaybackTranscribeArgs {
    pub(in crate::cli::playback) fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        self.live.invoke(
            app_home,
            cache_home,
            cancellation,
            [(LiveAudioSource::Playback, self.device_id)],
        )
    }
}
