use facet::Facet;
#[cfg(feature = "dot")]
use std::borrow::Cow;
#[cfg(feature = "dot")]
use teamy_dot_bridge_protocol::MAX_EXCERPT_BYTES;

/// Persists only preferences. A live permission to send is never saved.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Facet)]
#[facet(deny_unknown_fields)]
pub struct DeliveryOptions {
    /// Include IPA from the same finalized microphone window when it fits.
    #[facet(default)]
    pub send_phonemes: bool,
    pub paste_on_close: bool,
    pub continuous: bool,
    pub quiet_secs: u32,
    pub maximum_secs: u32,
    pub minimum_gap_secs: u32,
}

impl Default for DeliveryOptions {
    fn default() -> Self {
        Self {
            send_phonemes: false,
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
    /// Inputs must come from one finalized microphone window. Never split an
    /// annotation away from its words or emit IPA as a standalone message.
    pub(crate) fn annotated<'a>(&self, words: &'a str, ipa: &str) -> Cow<'a, str> {
        const SEPARATOR: &str = "\nIPA: ";
        let words = words.trim();
        let ipa = ipa.trim();
        if self.send_phonemes
            && !words.is_empty()
            && !ipa.is_empty()
            && words.len() + SEPARATOR.len() + ipa.len() <= MAX_EXCERPT_BYTES
        {
            Cow::Owned(format!("{words}{SEPARATOR}{ipa}"))
        } else {
            Cow::Borrowed(words)
        }
    }

    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.quiet_secs = self.quiet_secs.clamp(1, 120);
        self.maximum_secs = self.maximum_secs.clamp(self.quiet_secs, 300);
        self.minimum_gap_secs = self.minimum_gap_secs.clamp(1, 120);
        self
    }
}
