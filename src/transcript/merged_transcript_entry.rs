use super::transcript_speaker::TranscriptSpeaker;
use super::transcript_timestamp_proxy::TranscriptTimestampProxy;
use chrono::DateTime;
use chrono::Utc;
use facet::Facet;

#[derive(Debug, Facet)]
pub(crate) struct MergedTranscriptEntry {
    #[facet(proxy = TranscriptTimestampProxy)]
    pub(crate) started_at: DateTime<Utc>,
    pub(crate) speaker: TranscriptSpeaker,
    pub(crate) text: String,
}
