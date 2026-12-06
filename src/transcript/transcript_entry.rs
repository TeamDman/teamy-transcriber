use super::transcript_timestamp_proxy::TranscriptTimestampProxy;
use chrono::DateTime;
use chrono::Utc;
use facet::Facet;

/// A live transcript record committed by a newline in the transcript file.
#[derive(Debug, Facet)]
pub struct TranscriptEntry {
    /// UTC capture start of the audio window used to recognize this text.
    #[facet(proxy = TranscriptTimestampProxy)]
    pub started_at: DateTime<Utc>,
    /// The recognized content.
    pub text: String,
}
