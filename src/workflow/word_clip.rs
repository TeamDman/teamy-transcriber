use crate::domain::TimeRange;
use crate::speech::RecognitionInfo;
use facet::Facet;

/// A final in memory. Offset and word boundaries refer to this capture only.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct WordClip {
    pub range: TimeRange,
    pub text: String,
    pub recognition: RecognitionInfo,
}
