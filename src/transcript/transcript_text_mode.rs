use arbitrary::Arbitrary;
use facet::Facet;

/// Controls which textual representations of spoken utterances are emitted in
/// live previews, clipboard/paste output, and Dot messages.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Facet, Arbitrary)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum TranscriptTextMode {
    /// Emit orthographic words only.
    Words = 0,
    /// Emit orthographic words accompanied by IPA phonemes.
    #[default]
    WordsAndIpa = 1,
    /// Emit IPA phonemes only, omitting orthographic words.
    IpaOnly = 2,
}

impl TranscriptTextMode {
    /// Every selectable transcript text mode in display and cycling order.
    pub const ALL: [Self; 3] = [Self::Words, Self::WordsAndIpa, Self::IpaOnly];

    /// Advance to the next mode in the cycle (`Words -> Words+IPA -> IPA only -> Words`).
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Words => Self::WordsAndIpa,
            Self::WordsAndIpa => Self::IpaOnly,
            Self::IpaOnly => Self::Words,
        }
    }

    /// Whether orthographic English words are emitted in this mode.
    #[must_use]
    pub const fn includes_words(self) -> bool {
        matches!(self, Self::Words | Self::WordsAndIpa)
    }

    /// Whether IPA phonemes are emitted in this mode.
    #[must_use]
    pub const fn includes_ipa(self) -> bool {
        matches!(self, Self::WordsAndIpa | Self::IpaOnly)
    }

    /// Compact pill label for the floating dictation overlay button.
    #[must_use]
    pub const fn overlay_label(self) -> &'static str {
        match self {
            Self::Words => "Words",
            Self::WordsAndIpa => "Words+IPA",
            Self::IpaOnly => "IPA only",
        }
    }

    /// Human-readable label for Studio's Live toolbar and Dot settings controls.
    #[must_use]
    pub const fn studio_label(self) -> &'static str {
        match self {
            Self::Words => "Words",
            Self::WordsAndIpa => "Words + IPA",
            Self::IpaOnly => "IPA only",
        }
    }

    /// Stable compact token for structured delivery logs.
    #[must_use]
    pub const fn log_token(self) -> &'static str {
        match self {
            Self::Words => "words",
            Self::WordsAndIpa => "words+ipa",
            Self::IpaOnly => "ipa",
        }
    }

    /// Encode this mode as a `u8` for lock-free atomic sharing.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Decode a `u8` produced by [`Self::to_u8`], defaulting unknown values to [`Self::WordsAndIpa`].
    #[must_use]
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Words,
            2 => Self::IpaOnly,
            _ => Self::WordsAndIpa,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_intuitively_from_default_to_ipa_only_then_words_and_back() {
        assert_eq!(
            TranscriptTextMode::default(),
            TranscriptTextMode::WordsAndIpa
        );
        assert_eq!(
            TranscriptTextMode::WordsAndIpa.next(),
            TranscriptTextMode::IpaOnly
        );
        assert_eq!(
            TranscriptTextMode::IpaOnly.next(),
            TranscriptTextMode::Words
        );
        assert_eq!(
            TranscriptTextMode::Words.next(),
            TranscriptTextMode::WordsAndIpa
        );
    }

    #[test]
    fn reports_word_and_ipa_inclusion_and_atomic_round_trip() {
        assert!(TranscriptTextMode::Words.includes_words());
        assert!(!TranscriptTextMode::Words.includes_ipa());

        assert!(TranscriptTextMode::WordsAndIpa.includes_words());
        assert!(TranscriptTextMode::WordsAndIpa.includes_ipa());

        assert!(!TranscriptTextMode::IpaOnly.includes_words());
        assert!(TranscriptTextMode::IpaOnly.includes_ipa());

        for mode in TranscriptTextMode::ALL {
            assert_eq!(TranscriptTextMode::from_u8(mode.to_u8()), mode);
        }
    }

    #[test]
    fn serializes_as_kebab_case_json() {
        for (mode, expected) in [
            (TranscriptTextMode::Words, "\"words\""),
            (TranscriptTextMode::WordsAndIpa, "\"words-and-ipa\""),
            (TranscriptTextMode::IpaOnly, "\"ipa-only\""),
        ] {
            let encoded = facet_json::to_string(&mode).expect("encode text mode");
            assert_eq!(encoded, expected);
            let decoded: TranscriptTextMode =
                facet_json::from_str(&encoded).expect("decode text mode");
            assert_eq!(decoded, mode);
        }
    }
}
