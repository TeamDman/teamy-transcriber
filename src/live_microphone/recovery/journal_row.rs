use super::Results;
use crate::live_microphone::TranscriptFile;
use crate::live_microphone::TranscriptStream;
use crate::transcript::TranscriptSpeaker;
use chrono::DateTime;
use chrono::Utc;
use eyre::Result;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub(super) struct JournalRow {
    pub(super) id: crate::domain::RecordingId,
    pub(super) at: DateTime<Utc>,
    pub(super) duration_ms: u64,
    pub(super) speaker: Option<TranscriptSpeaker>,
    pub(super) seq: u64,
    pub(super) dual: bool,
    pub(super) result: Results,
    pub(super) durable: Arc<AtomicBool>,
}

impl JournalRow {
    pub(super) fn explicit(&self) -> Result<String> {
        let mut buf = String::new();
        for (stream, entries) in [
            (TranscriptStream::Phonemes, self.result.phone_lines()),
            (TranscriptStream::Words, self.result.word_lines()),
        ] {
            let stream = if self.dual {
                stream
            } else {
                TranscriptStream::Unnumbered
            };
            for (elapsed, text) in entries {
                let at = self
                    .at
                    .checked_add_signed(elapsed)
                    .ok_or_else(|| eyre::eyre!("invalid transcript time"))?;
                buf.push_str(&TranscriptFile::line(at, self.speaker, stream, &text)?);
            }
        }
        Ok(buf)
    }
}
