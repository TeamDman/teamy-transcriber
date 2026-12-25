use super::transcribe_file_output::TranscribeFileOutput;
use super::transcribe_segment::TranscribeSegment;
use facet::Facet;
use std::path::PathBuf;

/// Structured transcription result returned by `teamy-transcriber transcribe`.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct TranscribeOutput {
    /// Canonical source path for single-file or resumed runs; `None` for multi-file batches.
    pub source: Option<String>,
    /// Recording identifier for single-file or resumed runs; `None` for multi-file batches.
    pub recording_id: Option<String>,
    /// Full transcribed text across the processed media.
    pub text: String,
    /// Full IPA phoneme sequence when `--phonemes` was requested.
    pub phonemes: Option<String>,
    /// Whether no speech or phones were recognized across all inputs.
    pub no_speech: bool,
    /// Timed recognition segments across the processed media.
    pub segments: Vec<TranscribeSegment>,
    /// Output file written when an explicit `--output` path was supplied.
    pub output_path: Option<PathBuf>,
    /// Per-file structured transcription outputs in input order.
    pub files: Vec<TranscribeFileOutput>,
}

impl TranscribeOutput {
    /// Assemble an aggregate output from one or more per-file results.
    #[must_use]
    pub fn from_files(files: Vec<TranscribeFileOutput>, phonemes_mode: bool) -> Self {
        if files.len() == 1 {
            let first = &files[0];
            return Self {
                source: first.source.clone(),
                recording_id: Some(first.recording_id.clone()),
                text: first.text.clone(),
                phonemes: first.phonemes.clone(),
                no_speech: first.no_speech,
                segments: first.segments.clone(),
                output_path: first.output_path.clone(),
                files,
            };
        }
        let text = files
            .iter()
            .map(|file| file.text.as_str())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let phonemes = phonemes_mode.then(|| {
            files
                .iter()
                .filter_map(|file| file.phonemes.as_deref())
                .filter(|ipa| !ipa.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
        });
        let no_speech = files.iter().all(|file| file.no_speech);
        let segments = files
            .iter()
            .flat_map(|file| file.segments.iter().cloned())
            .collect();
        Self {
            source: None,
            recording_id: None,
            text,
            phonemes,
            no_speech,
            segments,
            output_path: None,
            files,
        }
    }
}
