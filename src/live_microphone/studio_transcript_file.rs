//! Plain-text journal for opt-in Studio microphone sessions.

use crate::transcript::TranscriptSpeaker;
use chrono::DateTime;
use chrono::SecondsFormat;
use chrono::TimeDelta;
use chrono::Utc;
use eyre::Context;
use eyre::Result;
use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;

/// Ignore sub-50ms clock/packet-boundary jitter between contiguous windows,
/// matching the capture gap threshold in `live_microphone::WindowRecorder`.
const SILENCE_GAP_MIN_MS: i64 = 50;

pub(super) struct StudioTranscriptFile {
    labels: [String; 2],
    path: PathBuf,
    file: File,
    last_anchor: DateTime<Utc>,
    last_window_end: DateTime<Utc>,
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
            last_window_end: started_at,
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
        let gap_ms = (captured_at - self.last_window_end).num_milliseconds();
        if gap_ms >= SILENCE_GAP_MIN_MS
            && let Ok(gap_ms) = u64::try_from(gap_ms)
        {
            write_duration_line(&mut chunk, None, gap_ms)?;
        }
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
        write_duration_line(&mut chunk, speaker, duration_ms)?;
        self.write(&chunk)?;
        if anchor_due {
            self.last_anchor = captured_at;
        }
        let window_end = i64::try_from(duration_ms)
            .ok()
            .and_then(|ms| captured_at.checked_add_signed(TimeDelta::milliseconds(ms)))
            .unwrap_or(captured_at);
        if window_end > self.last_window_end {
            self.last_window_end = window_end;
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

fn write_duration_line(chunk: &mut String, speaker: Option<&str>, duration_ms: u64) -> Result<()> {
    write!(chunk, "3| ")?;
    if let Some(speaker) = speaker {
        write!(chunk, "{speaker}: ")?;
    }
    writeln!(
        chunk,
        "+{}.{:03}s",
        duration_ms / 1_000,
        duration_ms % 1_000
    )?;
    Ok(())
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
                "3| +3540.000s\n",
                "1| fə\n1| do\n2| one\n2| 4| not an anchor\n3| +0.125s\n",
                "3| +59.875s\n",
                "4| 2026-12-05T06:06:07.000Z elapsed=1h 00m 00s\n",
                "1| Guest: up\n2| Guest: two\n2| Guest: three\n3| Guest: +4.010s\n",
                "3| +0.090s\n",
                "3| +10796.990s\n",
                "4| 2026-12-05T09:06:08.000Z elapsed=3h 00m 01s\n",
                "1| last\n2| end\n3| +1.200s\n",
            ),
        );
        Ok(())
    }

    #[test]
    fn silence_gap_emits_unprefixed_delta_and_chunks_keep_speaker_prefixes() -> Result<()> {
        let path = env::temp_dir().join(format!("studio-journal-gap-{}.txt", Uuid::new_v4()));
        let start: DateTime<Utc> = "2026-12-21T22:40:00.000Z".parse()?;
        let mut journal =
            StudioTranscriptFile::create(&path, start, ["Mic".into(), "System".into()])?;
        // Reproduces the real multi-source call where System leaves for >1 minute and returns.
        journal.write_chunk(
            start,
            1_344,
            Some(TranscriptSpeaker::Playback),
            ["elipækɪ̃neɪmɪ̃nut"],
            ["We'll be back in a minute."],
        )?;
        journal.write_chunk(
            start + TimeDelta::milliseconds(1_344),
            960,
            Some(TranscriptSpeaker::Mic),
            ["nʲe"],
            ["Yep."],
        )?;
        journal.write_chunk(
            start + TimeDelta::milliseconds(2_304),
            1_056,
            Some(TranscriptSpeaker::Mic),
            [] as [&str; 0],
            [] as [&str; 0],
        )?;
        // 74.210s of silence before System speaks again.
        let returned_at = start + TimeDelta::milliseconds(3_360 + 74_210);
        journal.write_chunk(
            returned_at,
            1_152,
            Some(TranscriptSpeaker::Playback),
            ["æ̃mbæk"],
            ["I am back."],
        )?;
        journal.write_chunk(
            returned_at + TimeDelta::milliseconds(1_152),
            2_144,
            Some(TranscriptSpeaker::Mic),
            ["ɹaɪtaɪθɪ̃ŋkwiɹpʰɹɪtikɪd"],
            ["Right. I think we're pretty good."],
        )?;
        drop(journal);
        let contents = fs::read_to_string(&path);
        fs::remove_file(path)?;
        assert_eq!(
            contents?,
            concat!(
                "4| 2026-12-21T22:40:00.000Z elapsed=0s\n",
                "1| System: elipækɪ̃neɪmɪ̃nut\n",
                "2| System: We'll be back in a minute.\n",
                "3| System: +1.344s\n",
                "1| Mic: nʲe\n",
                "2| Mic: Yep.\n",
                "3| Mic: +0.960s\n",
                "3| Mic: +1.056s\n",
                "3| +74.210s\n",
                "1| System: æ̃mbæk\n",
                "2| System: I am back.\n",
                "3| System: +1.152s\n",
                "1| Mic: ɹaɪtaɪθɪ̃ŋkwiɹpʰɹɪtikɪd\n",
                "2| Mic: Right. I think we're pretty good.\n",
                "3| Mic: +2.144s\n",
            ),
        );
        Ok(())
    }

    #[test]
    fn overlapping_windows_and_sub_threshold_jitter_do_not_emit_spurious_gaps() -> Result<()> {
        let path = env::temp_dir().join(format!("studio-journal-overlap-{}.txt", Uuid::new_v4()));
        let start: DateTime<Utc> = "2026-12-21T22:40:00.000Z".parse()?;
        let mut journal =
            StudioTranscriptFile::create(&path, start, ["Mic".into(), "System".into()])?;
        // System speaks from 0.000s to 5.000s.
        journal.write_chunk(
            start,
            5_000,
            Some(TranscriptSpeaker::Playback),
            ["lɔ̃ŋ"],
            ["Long sentence."],
        )?;
        // Mic spoke concurrently from 2.000s to 2.960s and arrives after System.
        // Must not emit a negative gap or rewind the high-water mark below 5.000s.
        journal.write_chunk(
            start + TimeDelta::milliseconds(2_000),
            960,
            Some(TranscriptSpeaker::Mic),
            ["jɛp"],
            ["Yep."],
        )?;
        // Contiguous System window starting 20ms later (device-clock jitter < 50ms).
        journal.write_chunk(
            start + TimeDelta::milliseconds(5_020),
            1_000,
            Some(TranscriptSpeaker::Playback),
            ["nɛkst"],
            ["Next."],
        )?;
        // Real 50ms silence gap after 6.020s -> starts at 6.070s.
        journal.write_chunk(
            start + TimeDelta::milliseconds(6_070),
            500,
            Some(TranscriptSpeaker::Mic),
            ["dʌn"],
            ["Done."],
        )?;
        drop(journal);
        let contents = fs::read_to_string(&path);
        fs::remove_file(path)?;
        assert_eq!(
            contents?,
            concat!(
                "4| 2026-12-21T22:40:00.000Z elapsed=0s\n",
                "1| System: lɔ̃ŋ\n",
                "2| System: Long sentence.\n",
                "3| System: +5.000s\n",
                "1| Mic: jɛp\n",
                "2| Mic: Yep.\n",
                "3| Mic: +0.960s\n",
                "1| System: nɛkst\n",
                "2| System: Next.\n",
                "3| System: +1.000s\n",
                "3| +0.050s\n",
                "1| Mic: dʌn\n",
                "2| Mic: Done.\n",
                "3| Mic: +0.500s\n",
            ),
        );
        Ok(())
    }
}
