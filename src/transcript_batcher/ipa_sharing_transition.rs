//! Recorded transition when Dot transcript text mode (`DeliveryOptions::text_mode`) changes.

use crate::transcript::TranscriptTextMode;

/// Observable transition emitted by `TranscriptBatcher::configure` when
/// `DeliveryOptions::text_mode` changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IpaSharingTransition {
    /// Previous `text_mode` value before the transition.
    pub previous: TranscriptTextMode,
    /// New `text_mode` value after the transition.
    pub current: TranscriptTextMode,
    /// Whether automatic Dot sharing was armed when the change occurred.
    pub armed: bool,
    /// Whether the armed session was restricted to popup-only delivery.
    pub popup_only: bool,
    /// Already-sealed batches waiting in the unsent queue (preserved verbatim).
    pub queued_batches: usize,
    /// Unflushed pending bytes already captured before the change (preserved verbatim).
    pub pending_bytes: usize,
    /// Highest sequence number issued prior to this transition.
    pub issued_sequence: u32,
}

impl IpaSharingTransition {
    /// Compact direction token for structured delivery logs (e.g. `"words->ipa"`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match (self.previous, self.current) {
            (TranscriptTextMode::Words, TranscriptTextMode::WordsAndIpa) => "words->words+ipa",
            (TranscriptTextMode::Words, TranscriptTextMode::IpaOnly) => "words->ipa",
            (TranscriptTextMode::WordsAndIpa, TranscriptTextMode::Words) => "words+ipa->words",
            (TranscriptTextMode::WordsAndIpa, TranscriptTextMode::IpaOnly) => "words+ipa->ipa",
            (TranscriptTextMode::IpaOnly, TranscriptTextMode::Words) => "ipa->words",
            (TranscriptTextMode::IpaOnly, TranscriptTextMode::WordsAndIpa) => "ipa->words+ipa",
            (TranscriptTextMode::Words, TranscriptTextMode::Words) => "words->words",
            (TranscriptTextMode::WordsAndIpa, TranscriptTextMode::WordsAndIpa) => {
                "words+ipa->words+ipa"
            }
            (TranscriptTextMode::IpaOnly, TranscriptTextMode::IpaOnly) => "ipa->ipa",
        }
    }
}
