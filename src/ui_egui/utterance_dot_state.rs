//! Per-utterance Dot delivery lifecycle state tracked inside Studio.

/// Delivery status of one transcribed utterance with respect to Dot sharing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UtteranceDotState {
    /// Not targeted for Dot delivery (playback, private mode, empty words, or outside armed sharing).
    #[default]
    NotTargeted,
    /// Eligible microphone speech not yet delivered to Dot (missed after a drop or queue stall).
    Unsent,
    /// Buffered in `TranscriptBatcher` waiting to be transmitted to Dot.
    Queued,
    /// Submitted to Dot and awaiting an acknowledgement receipt.
    InFlight,
    /// Acknowledged by Dot as delivered.
    Delivered,
    /// Explicitly discarded by user action (manual stop, popup cancel, or narrowing).
    Discarded,
}

impl UtteranceDotState {
    /// Short human-readable status label for Studio tooltips and diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotTargeted => "Local only",
            Self::Unsent => "Unsent",
            Self::Queued => "Queued",
            Self::InFlight => "Sending",
            Self::Delivered => "Delivered",
            Self::Discarded => "Discarded",
        }
    }
}
