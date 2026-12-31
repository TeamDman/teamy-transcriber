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

impl TranscribeSegment {
    pub(crate) fn from_report(report: &crate::workflow::TranscriptionReport) -> Vec<Self> {
        let mut segments = Vec::new();
        for chunk in &report.chunks {
            let start_ms = chunk.source_range.start_us / 1_000;
            if chunk.words.is_empty() {
                segments.push(Self {
                    start_ms,
                    end_ms: chunk.source_range.end_us / 1_000,
                    text: chunk.text.trim().to_owned(),
                });
            } else {
                segments.extend(chunk.words.iter().map(|word| Self {
                    start_ms: start_ms + word.start_ms,
                    end_ms: start_ms + word.end_ms,
                    text: word.text.clone(),
                }));
            }
        }
        segments
    }
}
