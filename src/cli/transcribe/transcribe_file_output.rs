use super::transcribe_segment::TranscribeSegment;
use facet::Facet;
use std::path::PathBuf;

/// Structured transcription result for one audio or video file (or resumed recording).
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct TranscribeFileOutput {
    /// Canonical source path that was transcribed, when available.
    pub source: Option<String>,
    /// Recording identifier used during audio preparation and inference.
    pub recording_id: String,
    /// Transcribed text (or IPA output when `--phonemes` is set).
    pub text: String,
    /// IPA phoneme output when `--phonemes` was requested.
    pub phonemes: Option<String>,
    /// Whether no speech or phones were recognized.
    pub no_speech: bool,
    /// Number of processed audio windows. A window can have many timed words.
    pub chunk_count: usize,
    /// Timed recognition segments in chronological order.
    pub segments: Vec<TranscribeSegment>,
    /// Output file written when an explicit output destination was requested.
    pub output_path: Option<PathBuf>,
}
