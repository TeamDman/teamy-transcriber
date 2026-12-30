use super::TranscriptStream;
use crate::transcript::TranscriptEntry;
use crate::transcript::TranscriptSpeaker;
use chrono::DateTime;
use chrono::Utc;
use eyre::Context;
use eyre::Result;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

pub(crate) struct TranscriptFile {
    path: PathBuf,
    file: File,
}

impl TranscriptFile {
    pub(crate) fn create(path: &Path) -> Result<Self> {
        let file = File::create_new(path)
            .wrap_err_with(|| format!("could not create new transcript {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn write_entry(
        &mut self,
        started_at: DateTime<Utc>,
        speaker: Option<TranscriptSpeaker>,
        stream: TranscriptStream,
        text: &str,
    ) -> Result<()> {
        if text.trim().is_empty() {
            return Ok(());
        }
        let prefix = stream.prefix();
        let labeled_prefix = speaker.map(|speaker| format!("{}: {prefix}", speaker.label()));
        let prefix = labeled_prefix.as_deref().unwrap_or(prefix);
        let text = if prefix.is_empty() {
            text.to_owned()
        } else {
            text.lines()
                .map(|line| format!("{prefix}{line}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut line = facet_json::to_string(&TranscriptEntry { started_at, text })?;
        line.push('\n');
        self.file
            .write_all(line.as_bytes())
            .and_then(|()| self.file.flush())
            .wrap_err_with(|| format!("could not write transcript {}", self.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn journal_preserves_plain_text_and_labels_each_sourced_line() -> Result<()> {
        let path = std::env::temp_dir().join(format!("live-journal-{}.jsonl", Uuid::new_v4()));
        let started_at = "2026-12-05T05:06:07.123456Z".parse()?;
        let mut journal = TranscriptFile::create(&path)?;
        journal.write_entry(started_at, None, TranscriptStream::Unnumbered, "plain")?;
        journal.write_entry(
            started_at,
            Some(TranscriptSpeaker::Playback),
            TranscriptStream::Words,
            "one\r\ntwo",
        )?;
        drop(journal);
        let contents = fs::read_to_string(&path);
        fs::remove_file(path)?;

        let records = contents?
            .lines()
            .map(facet_json::from_str::<TranscriptEntry>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].started_at, started_at);
        assert_eq!(records[0].text, "plain");
        assert_eq!(records[1].started_at, started_at);
        assert_eq!(records[1].text, "Playback: 2| one\nPlayback: 2| two");
        Ok(())
    }
}
