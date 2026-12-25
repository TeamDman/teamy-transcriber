use super::transcribe_segment::TranscribeSegment;

#[derive(Debug)]
pub(super) struct RecognizedAudio {
    pub(super) text: String,
    pub(super) phonemes: Option<String>,
    pub(super) segments: Vec<TranscribeSegment>,
    pub(super) no_speech: bool,
    pub(super) chunk_count: usize,
}
