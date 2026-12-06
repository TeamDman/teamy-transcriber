use crate::capture::LiveAudioSource;
use facet::Facet;

#[derive(Clone, Copy, Debug, Facet)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub(crate) enum TranscriptSpeaker {
    Mic,
    Playback,
}

impl TranscriptSpeaker {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Mic => "Mic",
            Self::Playback => "Playback",
        }
    }
}

impl From<LiveAudioSource> for TranscriptSpeaker {
    fn from(source: LiveAudioSource) -> Self {
        match source {
            LiveAudioSource::Microphone => Self::Mic,
            LiveAudioSource::Playback => Self::Playback,
        }
    }
}
