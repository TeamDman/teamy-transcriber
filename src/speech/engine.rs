use arbitrary::Arbitrary;
use facet::Facet;

/// Word recognition is independent of the optional CUDA phone recognizer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Facet, Arbitrary)]
#[repr(u8)]
#[facet(rename_all = "lowercase")]
pub enum SpeechEngine {
    #[default]
    Whisper,
    Tinyasr,
}

impl SpeechEngine {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Whisper => "Whisper · CUDA",
            Self::Tinyasr => "TinyASR · CPU INT4",
        }
    }

    #[must_use]
    pub const fn compiled(self) -> bool {
        match self {
            Self::Whisper => true,
            Self::Tinyasr => cfg!(feature = "tinyasr-cpu"),
        }
    }
}
