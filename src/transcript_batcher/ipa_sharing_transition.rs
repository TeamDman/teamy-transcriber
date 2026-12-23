//! Recorded transition when Dot IPA sharing (`send_phonemes`) changes.

/// Observable transition emitted by `TranscriptBatcher::configure` when
/// `DeliveryOptions::send_phonemes` changes.
///
/// Only constructed when the setting actually flips, so the previous value is
/// always `!self.enabled`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IpaSharingTransition {
    /// New `send_phonemes` value after the transition (`true` = off→on, `false` = on→off).
    pub enabled: bool,
    /// Whether automatic Dot sharing was armed when the toggle occurred.
    pub armed: bool,
    /// Whether the armed session was restricted to popup-only delivery.
    pub popup_only: bool,
    /// Already-sealed batches waiting in the unsent queue (preserved verbatim).
    pub queued_batches: usize,
    /// Unflushed pending bytes already captured before the toggle (preserved verbatim).
    pub pending_bytes: usize,
    /// Highest sequence number issued prior to this transition.
    pub issued_sequence: u32,
}

impl IpaSharingTransition {
    /// Previous `send_phonemes` value before the transition.
    #[must_use]
    pub const fn previous(self) -> bool {
        !self.enabled
    }

    /// Compact direction token for structured delivery logs (`"off->on"` or `"on->off"`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        if self.enabled { "off->on" } else { "on->off" }
    }
}
