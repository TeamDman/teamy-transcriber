#[cfg(windows)]
use windows::Win32::Media::Audio::EDataFlow;
#[cfg(windows)]
use windows::Win32::Media::Audio::ERole;
#[cfg(windows)]
use windows::Win32::Media::Audio::eCapture;
#[cfg(windows)]
use windows::Win32::Media::Audio::eConsole;
#[cfg(windows)]
use windows::Win32::Media::Audio::eMultimedia;
#[cfg(windows)]
use windows::Win32::Media::Audio::eRender;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LiveAudioSource {
    Microphone,
    Playback,
}

impl LiveAudioSource {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Microphone => "microphone",
            Self::Playback => "playback",
        }
    }

    #[cfg(windows)]
    pub(super) const fn data_flow(self) -> EDataFlow {
        match self {
            Self::Microphone => eCapture,
            Self::Playback => eRender,
        }
    }

    #[cfg(windows)]
    pub(super) const fn role(self) -> ERole {
        match self {
            Self::Microphone => eMultimedia,
            Self::Playback => eConsole,
        }
    }
}
