use super::DisarmReason;

/// Result of attempting to buffer one finalized microphone window for Dot delivery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureOutcome {
    /// Utterance accepted into the armed batcher buffer (or contained no words to share).
    Accepted,
    /// Utterance fell outside the armed/popup eligibility window.
    OutsideWindow,
    /// Bounded unsent batch queue is full; utterance was not buffered.
    QueueFull,
    /// Batcher disarmed while handling this window (clock jump or sequence exhaustion).
    Disarmed(DisarmReason),
}

impl CaptureOutcome {
    /// Whether the batcher accepted the window cleanly.
    #[must_use]
    pub const fn is_accepted(self) -> bool {
        matches!(self, Self::Accepted)
    }
}
