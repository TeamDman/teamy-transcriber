//! Plain-text journal for opt-in Studio microphone sessions.

use crate::transcript::TranscriptSpeaker;
use chrono::DateTime;
use chrono::SecondsFormat;
use chrono::Utc;
use eyre::Context;
use eyre::Result;
use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;

pub(super) struct StudioTranscriptFile {
    labels: [String; 2],
    path: PathBuf,
    file: File,
    last_anchor: DateTime<Utc>,
}

impl StudioTranscriptFile {
    pub(super) fn create(
        path: &Path,
        started_at: DateTime<Utc>,
        labels: [String; 2],
    ) -> Result<Self> {
        let file = File::create_new(path)
            .wrap_err_with(|| format!("could not create new transcript {}", path.display()))?;
        let mut journal = Self {
            labels,
            path: path.to_path_buf(),
            file,
            last_anchor: started_at,
        };
        journal.write(&format!(
            "4| {} elapsed=0s\n",
            started_at.to_rfc3339_opts(SecondsFormat::Millis, true)
        ))?;
        Ok(journal)
    }

    pub(super) fn write_chunk(
        &mut self,
        captured_at: DateTime<Utc>,
        duration_ms: u64,
        speaker: Option<TranscriptSpeaker>,
        phonemes: impl IntoIterator<Item = impl AsRef<str>>,
        words: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<()> {
        let speaker = speaker
            .map(|s| self.labels[usize::from(matches!(s, TranscriptSpeaker::Playback))].as_str());
        let mut chunk = String::new();
        let elapsed = (captured_at - self.last_anchor).num_seconds();
        let anchor_due = elapsed >= 3_600;
        if anchor_due {
            let (hours, minutes, seconds) = (elapsed / 3_600, elapsed / 60 % 60, elapsed % 60);
            writeln!(
                chunk,
                "4| {} elapsed={hours}h {minutes:02}m {seconds:02}s",
                captured_at.to_rfc3339_opts(SecondsFormat::Millis, true)
            )?;
        }
        for text in phonemes {
            write_lines(&mut chunk, 1, speaker, text.as_ref())?;
        }
        for text in words {
            write_lines(&mut chunk, 2, speaker, text.as_ref())?;
        }
        writeln!(
            chunk,
            "3| +{}.{:03}s",
            duration_ms / 1_000,
            duration_ms % 1_000
        )?;
        self.write(&chunk)?;
        if anchor_due {
            self.last_anchor = captured_at;
        }
        Ok(())
    }

    fn write(&mut self, text: &str) -> Result<()> {
        self.file
            .write_all(text.as_bytes())
            .and_then(|()| self.file.flush())
            .wrap_err_with(|| format!("could not write transcript {}", self.path.display()))
    }
}

fn write_lines(chunk: &mut String, prefix: u8, speaker: Option<&str>, text: &str) -> Result<()> {
    if text.trim().is_empty() {
        return Ok(());
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized.lines() {
        write!(chunk, "{prefix}| ")?;
        if let Some(speaker) = speaker {
            write!(chunk, "{speaker}: ")?;
        }
        writeln!(chunk, "{line}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;
    use std::env;
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn studio_markers_follow_audio_windows_and_never_replace_existing_journals() -> Result<()> {
        let path = env::temp_dir().join(format!("studio-journal-{}.txt", Uuid::new_v4()));
        let start: DateTime<Utc> = "2026-12-05T05:06:07Z".parse()?;
        let mut journal =
            StudioTranscriptFile::create(&path, start, ["Mic".into(), "Guest".into()])?;
        let _duplicate = StudioTranscriptFile::create(&path, start, ["Mic".into(), "Guest".into()])
            .err()
            .expect("duplicate journal creation should fail");
        journal.write_chunk(
            start + TimeDelta::minutes(59),
            125,
            None,
            ["fə\r\ndo"],
            ["one\r4| not an anchor"],
        )?;
        journal.write_chunk(
            start + TimeDelta::hours(1),
            4_010,
            Some(TranscriptSpeaker::Playback),
            ["up"],
            ["two", "three"],
        )?;
        journal.write_chunk(
            start + TimeDelta::hours(1) + TimeDelta::seconds(3),
            90,
            None,
            [] as [&str; 0],
            [] as [&str; 0],
        )?;
        journal.write_chunk(
            start + TimeDelta::hours(4) + TimeDelta::seconds(1),
            1_200,
            None,
            ["last"],
            ["end"],
        )?;
        drop(journal);
        let contents = fs::read_to_string(&path);
        fs::remove_file(path)?;
        assert_eq!(
            contents?,
            concat!(
                "4| 2026-12-05T05:06:07.000Z elapsed=0s\n",
                "1| fə\n1| do\n2| one\n2| 4| not an anchor\n3| +0.125s\n",
                "4| 2026-12-05T06:06:07.000Z elapsed=1h 00m 00s\n",
                "1| Guest: up\n2| Guest: two\n2| Guest: three\n3| +4.010s\n",
                "3| +0.090s\n",
                "4| 2026-12-05T09:06:08.000Z elapsed=3h 00m 01s\n",
                "1| last\n2| end\n3| +1.200s\n",
            ),
        );
        Ok(())
    }
}
