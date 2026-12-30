use chrono::DateTime;
use chrono::Utc;

/// One formatted speech utterance paired with its optional UTC capture timestamp
/// for chronological interweaving with appendix blocks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TimedSpeechSegment {
    /// Capture start timestamp (`started_at` / `captured_at`), or `None` if unavailable.
    pub timestamp: Option<DateTime<Utc>>,
    /// Already-formatted utterance text (without trailing separator newline).
    pub text: String,
}

impl TimedSpeechSegment {
    /// Construct a timed speech segment.
    #[must_use]
    pub fn new(timestamp: Option<DateTime<Utc>>, text: impl Into<String>) -> Self {
        Self {
            timestamp,
            text: text.into(),
        }
    }
}
