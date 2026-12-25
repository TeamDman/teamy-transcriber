use facet::Facet;

/// One timed segment produced during media transcription.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct TranscribeSegment {
    /// Segment start offset from the beginning of the media in milliseconds.
    pub start_ms: u64,
    /// Segment end offset from the beginning of the media in milliseconds.
    pub end_ms: u64,
    /// Transcribed text or IPA phone sequence for this segment.
    pub text: String,
}
