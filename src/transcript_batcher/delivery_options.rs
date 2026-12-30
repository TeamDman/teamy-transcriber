use super::delivery_options_wire::DeliveryOptionsWire;
use crate::transcript::TranscriptTextMode;
use facet::Facet;
#[cfg(feature = "dot")]
use std::borrow::Cow;
#[cfg(feature = "dot")]
use teamy_dot_bridge_protocol::MAX_EXCERPT_BYTES;

/// Persists only preferences. A live permission to send is never saved.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Facet)]
#[facet(opaque, proxy = DeliveryOptionsWire)]
pub struct DeliveryOptions {
    /// Which textual representation (words, words + IPA, or IPA only) is sent to Dot.
    pub text_mode: TranscriptTextMode,
    pub paste_on_close: bool,
    pub continuous: bool,
    pub quiet_secs: u32,
    pub maximum_secs: u32,
    pub minimum_gap_secs: u32,
}

impl Default for DeliveryOptions {
    fn default() -> Self {
        Self {
            text_mode: TranscriptTextMode::Words,
            paste_on_close: true,
            continuous: false,
            quiet_secs: 5,
            maximum_secs: 20,
            minimum_gap_secs: 3,
        }
    }
}

impl DeliveryOptions {
    #[cfg(feature = "dot")]
    /// Format one finalized microphone window according to `self.text_mode`.
    ///
    /// Inputs must come from one finalized microphone window:
    /// - [`TranscriptTextMode::Words`]: emits orthographic `words` only.
    /// - [`TranscriptTextMode::WordsAndIpa`]: emits `words\nIPA: ipa` when both
    ///   are non-empty and fit within `MAX_EXCERPT_BYTES`, otherwise `words`.
    /// - [`TranscriptTextMode::IpaOnly`]: emits `/{ipa}/` when `ipa` is non-empty
    ///   and fits within `MAX_EXCERPT_BYTES`; never emits English `words`.
    pub(crate) fn annotated<'a>(&self, words: &'a str, ipa: &str) -> Cow<'a, str> {
        const SEPARATOR: &str = "\nIPA: ";
        let words = words.trim();
        let ipa = ipa.trim();
        match self.text_mode {
            TranscriptTextMode::Words => Cow::Borrowed(words),
            TranscriptTextMode::WordsAndIpa => {
                if !words.is_empty()
                    && !ipa.is_empty()
                    && words.len() + SEPARATOR.len() + ipa.len() <= MAX_EXCERPT_BYTES
                {
                    Cow::Owned(format!("{words}{SEPARATOR}{ipa}"))
                } else {
                    Cow::Borrowed(words)
                }
            }
            TranscriptTextMode::IpaOnly => {
                if !ipa.is_empty() && ipa.len() + 2 <= MAX_EXCERPT_BYTES {
                    Cow::Owned(format!("/{ipa}/"))
                } else {
                    Cow::Borrowed("")
                }
            }
        }
    }

    #[cfg(feature = "dot")]
    /// Whether this finalized microphone window produces non-empty text under `self.text_mode`.
    #[must_use]
    pub(crate) fn has_shareable_content(&self, words: &str, ipa: &str) -> bool {
        !self.annotated(words, ipa).is_empty()
    }

    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.quiet_secs = self.quiet_secs.clamp(1, 120);
        self.maximum_secs = self.maximum_secs.clamp(self.quiet_secs, 300);
        self.minimum_gap_secs = self.minimum_gap_secs.clamp(1, 120);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format_migrates_legacy_send_phonemes_and_round_trips_all_modes() {
        let legacy_off: DeliveryOptions = facet_json::from_str(
            r#"{"send_phonemes":false,"paste_on_close":true,"continuous":false,"quiet_secs":5,"maximum_secs":20,"minimum_gap_secs":3}"#,
        )
        .expect("decode legacy false");
        assert_eq!(legacy_off.text_mode, TranscriptTextMode::Words);

        let legacy_on: DeliveryOptions = facet_json::from_str(
            r#"{"send_phonemes":true,"paste_on_close":true,"continuous":false,"quiet_secs":5,"maximum_secs":20,"minimum_gap_secs":3}"#,
        )
        .expect("decode legacy true");
        assert_eq!(legacy_on.text_mode, TranscriptTextMode::WordsAndIpa);

        let legacy_missing: DeliveryOptions = facet_json::from_str(
            r#"{"paste_on_close":false,"continuous":true,"quiet_secs":7,"maximum_secs":10,"minimum_gap_secs":3}"#,
        )
        .expect("decode legacy missing send_phonemes");
        assert_eq!(legacy_missing.text_mode, TranscriptTextMode::Words);

        for mode in TranscriptTextMode::ALL {
            let options = DeliveryOptions {
                text_mode: mode,
                ..DeliveryOptions::default()
            };
            let json = facet_json::to_string(&options).expect("encode delivery options");
            let decoded: DeliveryOptions =
                facet_json::from_str(&json).expect("decode delivery options");
            assert_eq!(decoded, options);
        }
    }

    #[cfg(feature = "dot")]
    #[test]
    fn annotated_formats_words_words_and_ipa_and_ipa_only_without_leaking_words() {
        let words_only = DeliveryOptions {
            text_mode: TranscriptTextMode::Words,
            ..DeliveryOptions::default()
        };
        assert_eq!(words_only.annotated("Blue bird", "bluː bɜːd"), "Blue bird");
        assert_eq!(words_only.annotated("", "bluː bɜːd"), "");

        let both = DeliveryOptions {
            text_mode: TranscriptTextMode::WordsAndIpa,
            ..DeliveryOptions::default()
        };
        assert_eq!(
            both.annotated("Blue bird", "bluː bɜːd"),
            "Blue bird\nIPA: bluː bɜːd"
        );
        assert_eq!(both.annotated("Blue bird", ""), "Blue bird");
        assert_eq!(both.annotated("", "bluː bɜːd"), "");

        let ipa_only = DeliveryOptions {
            text_mode: TranscriptTextMode::IpaOnly,
            ..DeliveryOptions::default()
        };
        assert_eq!(ipa_only.annotated("Blue bird", "bluː bɜːd"), "/bluː bɜːd/");
        assert_eq!(ipa_only.annotated("", "bluː bɜːd"), "/bluː bɜːd/");
        assert_eq!(ipa_only.annotated("Blue bird", ""), "");
        assert!(!ipa_only.has_shareable_content("Blue bird", ""));
        assert!(ipa_only.has_shareable_content("", "bluː bɜːd"));
        let oversized_ipa = "ʃ".repeat(MAX_EXCERPT_BYTES);
        assert_eq!(ipa_only.annotated("Blue bird", &oversized_ipa), "");
    }
}
