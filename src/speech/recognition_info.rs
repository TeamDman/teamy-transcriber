use super::SpeechEngine;
use super::TimedWord;
use super::WordOffset;
use facet::Facet;

/// Source of one committed raw ASR version. Older, edited or imported
/// versions need no model metadata and never inherit another version's times.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct RecognitionInfo {
    pub engine: SpeechEngine,
    pub language: String,
    pub revision: Option<String>,
    pub source_revision: Option<String>,
    pub words: Vec<WordOffset>,
}

impl RecognitionInfo {
    pub(crate) fn new(engine: SpeechEngine, revision: Option<String>, words: &[TimedWord]) -> Self {
        let mut next = 0;
        let words = words
            .iter()
            .map(|word| {
                if next != 0 && !word.join {
                    next += 1;
                }
                let start_byte = next;
                next += word.text.len();
                WordOffset {
                    start_byte,
                    end_byte: next,
                    start_ms: word.start_ms,
                    end_ms: word.end_ms,
                    join: word.join,
                }
            })
            .collect();
        Self {
            engine,
            language: "en".into(),
            revision,
            source_revision: (engine == SpeechEngine::Tinyasr)
                .then(|| super::artifact::TINY_SOURCE.into()),
            words,
        }
    }

    pub(crate) fn valid_for(&self, text: &str, clip_ms: u64) -> bool {
        let mut cursor = 0;
        for offset in &self.words {
            if cursor != 0 && !offset.join {
                if text.as_bytes().get(cursor) != Some(&b' ') {
                    return false;
                }
                cursor += 1;
            }
            if offset.start_byte != cursor
                || offset.start_ms > offset.end_ms
                || offset.end_ms > clip_ms
                || text.get(offset.start_byte..offset.end_byte).is_none()
            {
                return false;
            }
            cursor = offset.end_byte;
        }
        self.words.is_empty() || cursor == text.len()
    }

    pub(crate) fn aligned(&self, text: &str) -> Vec<TimedWord> {
        self.words
            .iter()
            .filter_map(|word| {
                Some(TimedWord {
                    text: text.get(word.start_byte..word.end_byte)?.into(),
                    start_ms: word.start_ms,
                    end_ms: word.end_ms,
                    join: word.join,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn punctuation_and_utf8_round_trip_without_duplicate_strings() {
        let words =
            [("café", false), (",", true), ("please", false)].map(|(text, join)| TimedWord {
                text: text.into(),
                join,
                start_ms: 40,
                end_ms: 160,
            });
        let mut raw = RecognitionInfo::new(SpeechEngine::Tinyasr, None, &words);
        assert!(raw.valid_for("café, please", 160));
        assert!(!raw.valid_for("café, please", 159));
        assert_eq!(raw.aligned("café, please"), words);
        let json = facet_json::to_string(&raw).unwrap();
        assert!(!json.contains("café"));
        raw.words[0].end_byte -= 1;
        assert!(!raw.valid_for("café, please", 160));
    }
}
