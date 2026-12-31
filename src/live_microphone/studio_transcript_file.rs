//! Dual-verbosity auto-saved transcripts for opt-in Studio microphone sessions.
//!
//! Writes two sibling files atomically per session:
//! - `{datetime}.plain.txt`: clean human-readable words and phonemes using
//!   indentation alone to distinguish microphone (0/2 spaces) from playback
//!   (8/10 spaces), with no numeric prefixes, speaker labels, or timing lines.
//! - `{datetime}.detailed.ndjson`: newline-delimited JSON [`StudioTranscriptEvent`]
//!   records with exact millisecond timestamps, durations, silence gaps, hourly
//!   anchors, speaker labels, words, and phonemes.

use super::append_cursor::AppendCursor;
use super::studio_transcript_event::StudioTranscriptEvent;
use super::studio_transcript_paths::StudioTranscriptPaths;
use crate::transcript::TranscriptSpeaker;
use chrono::DateTime;
use chrono::SecondsFormat;
use chrono::TimeDelta;
use chrono::Utc;
use eyre::Context;
use eyre::Result;
use std::fmt::Write as _;
use std::fs::File;
#[cfg(any(test, feature = "dot"))]
use std::fs::OpenOptions;
#[cfg(any(test, feature = "dot"))]
use std::io::Read;
#[cfg(any(test, feature = "dot"))]
use std::io::Seek;
#[cfg(any(test, feature = "dot"))]
use std::io::SeekFrom;
#[cfg(any(test, feature = "dot"))]
use std::io::Write as _;
use std::path::Path;

/// Ignore sub-50ms clock/packet-boundary jitter between contiguous windows,
/// matching the capture gap threshold in `live_microphone::WindowRecorder`.
const SILENCE_GAP_MIN_MS: i64 = 50;

pub(crate) struct StudioTranscriptFile {
    labels: [String; 2],
    paths: StudioTranscriptPaths,
    plain_file: File,
    detailed_file: File,
    last_anchor: DateTime<Utc>,
    last_window_end: DateTime<Utc>,
    next_utterance_seq: u64,
    fault: super::recovery::Fault,
    detailed: AppendCursor,
    // Gap and anchor events may precede the utterance in this row. Remember
    // their checkpoints until both the NDJSON and plain projections finish.
    detailed_prefix_lines: usize,
    plain: AppendCursor,
}

impl StudioTranscriptFile {
    #[cfg(test)]
    pub(crate) fn create_in_dir(
        dir: &Path,
        started_at: DateTime<Utc>,
        labels: [String; 2],
    ) -> Result<Self> {
        Self::open(dir, started_at, labels, super::recovery::Fault::default())
    }

    pub(super) fn open(
        dir: &Path,
        started_at: DateTime<Utc>,
        labels: [String; 2],
        fault: super::recovery::Fault,
    ) -> Result<Self> {
        fault.check("pair")?;
        let (paths, plain_file, detailed_file) =
            StudioTranscriptPaths::create_pair_in_dir(dir, started_at)?;
        let result = Self::from_files(
            paths.clone(),
            plain_file,
            detailed_file,
            started_at,
            labels,
            fault,
        );
        if result.is_err() {
            // Only the brand new pair which has not yet been announced.
            let _ = std::fs::remove_file(paths.plain);
            let _ = std::fs::remove_file(paths.detailed);
        }
        result
    }

    fn from_files(
        paths: StudioTranscriptPaths,
        plain_file: File,
        detailed_file: File,
        started_at: DateTime<Utc>,
        labels: [String; 2],
        fault: super::recovery::Fault,
    ) -> Result<Self> {
        let mut journal = Self {
            labels,
            paths,
            plain_file,
            detailed_file,
            last_anchor: started_at,
            last_window_end: started_at,
            next_utterance_seq: 1,
            fault,
            detailed: AppendCursor::default(),
            detailed_prefix_lines: 0,
            plain: AppendCursor::default(),
        };
        let mut line = String::new();
        append_event(
            &mut line,
            &StudioTranscriptEvent::SessionStart {
                timestamp: format_rfc3339_millis(started_at),
                mic_label: journal.labels[0].clone(),
                playback_label: journal.labels[1].clone(),
            },
        )?;
        journal.fault.check("header")?;
        journal.write_detailed(&line)?;
        journal.detailed.commit();
        Ok(journal)
    }

    pub(crate) const fn paths(&self) -> &StudioTranscriptPaths {
        &self.paths
    }

    #[cfg(test)]
    pub(crate) fn finish(mut self) -> Result<()> {
        self.finish_at(Utc::now())
    }

    pub(super) fn finish_at(&mut self, ended: DateTime<Utc>) -> Result<()> {
        self.fault.check("session-end")?;
        let mut line = String::new();
        append_event(
            &mut line,
            &StudioTranscriptEvent::SessionEnd {
                timestamp: format_rfc3339_millis(ended),
            },
        )?;
        self.write_detailed(&line)
    }

    pub(crate) fn write_chunk(
        &mut self,
        captured_at: DateTime<Utc>,
        duration_ms: u64,
        speaker: Option<TranscriptSpeaker>,
        phonemes: impl IntoIterator<Item = impl AsRef<str>>,
        words: impl IntoIterator<Item = impl AsRef<str>>,
        utterance_seq: Option<u64>,
    ) -> Result<Option<u64>> {
        let is_playback = matches!(speaker, Some(TranscriptSpeaker::Playback));
        let speaker_label = speaker
            .map(|s| self.labels[usize::from(matches!(s, TranscriptSpeaker::Playback))].clone());
        let normalized_words = collect_normalized_lines(words);
        let normalized_phonemes = collect_normalized_lines(phonemes);
        let assigned_seq = if normalized_words.is_empty() && normalized_phonemes.is_empty() {
            None
        } else {
            Some(utterance_seq.unwrap_or(self.next_utterance_seq))
        };

        let mut detailed = String::new();
        let gap_ms = (captured_at - self.last_window_end).num_milliseconds();
        if gap_ms >= SILENCE_GAP_MIN_MS
            && let Ok(gap_ms) = u64::try_from(gap_ms)
        {
            append_event(
                &mut detailed,
                &StudioTranscriptEvent::Gap {
                    timestamp: format_rfc3339_millis(self.last_window_end),
                    duration_ms: gap_ms,
                },
            )?;
        }
        let elapsed = (captured_at - self.last_anchor).num_seconds();
        let anchor_due = elapsed >= 3_600;
        if anchor_due && let Ok(elapsed_secs) = u64::try_from(elapsed) {
            append_event(
                &mut detailed,
                &StudioTranscriptEvent::Anchor {
                    timestamp: format_rfc3339_millis(captured_at),
                    elapsed_secs,
                },
            )?;
        }
        append_event(
            &mut detailed,
            &StudioTranscriptEvent::Utterance {
                utterance_seq: assigned_seq,
                captured_at: format_rfc3339_millis(captured_at),
                duration_ms,
                speaker: speaker_label,
                is_playback,
                words: normalized_words.clone(),
                phonemes: normalized_phonemes.clone(),
            },
        )?;
        self.write_detailed(&detailed)?;

        let mut plain = String::new();
        write_plain_utterance(
            &mut plain,
            is_playback,
            &normalized_words,
            &normalized_phonemes,
        )?;
        if !plain.is_empty() {
            self.write_plain(&plain)?;
        }

        self.detailed.commit();
        self.detailed_prefix_lines = 0;
        self.plain.commit();
        if let Some(seq) = assigned_seq {
            self.next_utterance_seq = self.next_utterance_seq.max(seq.saturating_add(1));
        }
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
        Ok(assigned_seq)
    }

    fn write_plain(&mut self, text: &str) -> Result<()> {
        self.plain
            .write(
                (&mut self.plain_file, &self.paths.plain),
                text,
                &self.fault,
                "plain",
                "plain-sync",
            )
            .wrap_err("could not save plain transcript")
    }

    fn write_detailed(&mut self, text: &str) -> Result<()> {
        // A receipt for earlier speech can land at any complete NDJSON
        // boundary. Checkpoint each line so it never becomes part of the
        // expected prefix of the next event after an interrupted write.
        let mut events = text
            .split_inclusive('\n')
            .skip(self.detailed_prefix_lines)
            .peekable();
        while let Some(event) = events.next() {
            self.detailed
                .write(
                    (&mut self.detailed_file, &self.paths.detailed),
                    event,
                    &self.fault,
                    "detailed",
                    "detailed-sync",
                )
                .wrap_err("could not save detailed transcript")?;
            if events.peek().is_some() {
                self.detailed.commit();
                self.detailed_prefix_lines += 1;
            }
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "dot"))]
/// Append one serialized [`StudioTranscriptEvent`] line to an existing `.detailed.ndjson`
/// file using OS append semantics so concurrent writers never overwrite each other.
///
/// # Errors
///
/// Returns an error if the event cannot be serialized or the file cannot be opened,
/// written, or flushed.
pub(crate) fn append_studio_transcript_event(
    detailed_path: &Path,
    event: &StudioTranscriptEvent,
) -> Result<()> {
    let mut line = String::new();
    append_event(&mut line, event)?;
    let _guard = super::append_cursor::APPEND
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .open(detailed_path)
        .wrap_err_with(|| {
            format!(
                "could not open detailed transcript {} for append",
                detailed_path.display()
            )
        })?;
    // Do not splice an acknowledgement into a torn utterance.
    if file.metadata()?.len() != 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut tail = [0];
        file.read_exact(&mut tail)?;
        eyre::ensure!(tail == *b"\n", "a transcript write is pending");
    }
    file.write_all(line.as_bytes())
        .and_then(|()| file.flush())
        .wrap_err_with(|| {
            format!(
                "could not append event to detailed transcript {}",
                detailed_path.display()
            )
        })
}

/// Append one utterance's words and optional phonemes in `.plain.txt` indentation format.
///
/// - Microphone utterances: words at column 0, phonemes indented 2 spaces in `/.../`.
/// - Playback utterances: words indented 8 spaces, phonemes indented 10 spaces in `/.../`.
///
/// # Errors
///
/// Returns a formatting error only if writing into `out` fails.
pub(crate) fn write_plain_utterance(
    out: &mut String,
    is_playback: bool,
    words: &[String],
    phonemes: &[String],
) -> Result<()> {
    let (word_indent, phoneme_indent) = if is_playback {
        ("        ", "          ")
    } else {
        ("", "  ")
    };
    for line in words {
        writeln!(out, "{word_indent}{line}")?;
    }
    for line in phonemes {
        writeln!(out, "{phoneme_indent}/{line}/")?;
    }
    Ok(())
}

fn format_rfc3339_millis(timestamp: DateTime<Utc>) -> String {
    timestamp.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn append_event(out: &mut String, event: &StudioTranscriptEvent) -> Result<()> {
    let encoded = facet_json::to_string(event)?;
    out.push_str(&encoded);
    out.push('\n');
    Ok(())
}

fn collect_normalized_lines(items: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<String> {
    let mut lines = Vec::new();
    for item in items {
        let text = item.as_ref();
        if text.trim().is_empty() {
            continue;
        }
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        for line in normalized.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                lines.push(trimmed.to_owned());
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs;
    use uuid::Uuid;

    fn read_events(path: &Path) -> Result<Vec<StudioTranscriptEvent>> {
        let content = fs::read_to_string(path)?;
        content
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| Ok(facet_json::from_str::<StudioTranscriptEvent>(line)?))
            .collect()
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end dual transcript fixture verifies plain and detailed output together"
    )]
    fn plain_and_detailed_files_follow_exact_formats_and_collision_suffixes() -> Result<()> {
        let dir = env::temp_dir().join(format!("studio-dual-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir)?;
        let start: DateTime<Utc> = "2026-12-05T05:06:07Z".parse()?;

        let mut first =
            StudioTranscriptFile::create_in_dir(&dir, start, ["Mic".into(), "Guest".into()])?;
        assert_eq!(
            first.paths().plain.file_name().and_then(|n| n.to_str()),
            Some("20261205T050607Z.plain.txt")
        );
        assert_eq!(
            first.paths().detailed.file_name().and_then(|n| n.to_str()),
            Some("20261205T050607Z.detailed.ndjson")
        );

        // Creating another session at the exact same second suffixes -2 without overwriting.
        let second =
            StudioTranscriptFile::create_in_dir(&dir, start, ["Mic".into(), "Guest".into()])?;
        assert_eq!(
            second.paths().plain.file_name().and_then(|n| n.to_str()),
            Some("20261205T050607Z-2.plain.txt")
        );
        assert_eq!(
            second.paths().detailed.file_name().and_then(|n| n.to_str()),
            Some("20261205T050607Z-2.detailed.ndjson")
        );
        drop(second);

        first.write_chunk(
            start + TimeDelta::minutes(59),
            125,
            None,
            ["θɪ̃ŋkɪ̃ŋəbaʊtðiz"],
            ["thinking about the"],
            None,
        )?;
        first.write_chunk(
            start + TimeDelta::hours(1),
            4_010,
            Some(TranscriptSpeaker::Playback),
            ["həloʊ"],
            ["hello from computer audio", "second line"],
            None,
        )?;
        // Empty chunk produces no lines in .plain.txt but is recorded in .detailed.ndjson.
        first.write_chunk(
            start + TimeDelta::hours(1) + TimeDelta::seconds(3),
            90,
            None,
            [] as [&str; 0],
            [] as [&str; 0],
            None,
        )?;
        first.write_chunk(
            start + TimeDelta::hours(4) + TimeDelta::seconds(1),
            1_200,
            Some(TranscriptSpeaker::Mic),
            ["fə\r\ndo"],
            ["one\rtwo"],
            None,
        )?;

        let plain_path = first.paths().plain.clone();
        let detailed_path = first.paths().detailed.clone();
        drop(first);

        let plain = fs::read_to_string(&plain_path)?;
        assert_eq!(
            plain,
            concat!(
                "thinking about the\n",
                "  /θɪ̃ŋkɪ̃ŋəbaʊtðiz/\n",
                "        hello from computer audio\n",
                "        second line\n",
                "          /həloʊ/\n",
                "one\n",
                "two\n",
                "  /fə/\n",
                "  /do/\n",
            ),
        );
        for forbidden in ["1|", "2|", "3|", "4|", "Mic:", "Guest:", "elapsed=", "+"] {
            assert!(
                !plain.contains(forbidden),
                "plain transcript must not contain {forbidden:?}: {plain}"
            );
        }

        let events = read_events(&detailed_path)?;
        assert_eq!(
            events,
            vec![
                StudioTranscriptEvent::SessionStart {
                    timestamp: "2026-12-05T05:06:07.000Z".into(),
                    mic_label: "Mic".into(),
                    playback_label: "Guest".into(),
                },
                StudioTranscriptEvent::Gap {
                    timestamp: "2026-12-05T05:06:07.000Z".into(),
                    duration_ms: 3_540_000,
                },
                StudioTranscriptEvent::Utterance {
                    utterance_seq: Some(1),
                    captured_at: "2026-12-05T06:05:07.000Z".into(),
                    duration_ms: 125,
                    speaker: None,
                    is_playback: false,
                    words: vec!["thinking about the".into()],
                    phonemes: vec!["θɪ̃ŋkɪ̃ŋəbaʊtðiz".into()],
                },
                StudioTranscriptEvent::Gap {
                    timestamp: "2026-12-05T06:05:07.125Z".into(),
                    duration_ms: 59_875,
                },
                StudioTranscriptEvent::Anchor {
                    timestamp: "2026-12-05T06:06:07.000Z".into(),
                    elapsed_secs: 3_600,
                },
                StudioTranscriptEvent::Utterance {
                    utterance_seq: Some(2),
                    captured_at: "2026-12-05T06:06:07.000Z".into(),
                    duration_ms: 4_010,
                    speaker: Some("Guest".into()),
                    is_playback: true,
                    words: vec!["hello from computer audio".into(), "second line".into()],
                    phonemes: vec!["həloʊ".into()],
                },
                StudioTranscriptEvent::Utterance {
                    utterance_seq: None,
                    captured_at: "2026-12-05T06:06:10.000Z".into(),
                    duration_ms: 90,
                    speaker: None,
                    is_playback: false,
                    words: Vec::new(),
                    phonemes: Vec::new(),
                },
                StudioTranscriptEvent::Gap {
                    timestamp: "2026-12-05T06:06:11.010Z".into(),
                    duration_ms: 10_796_990,
                },
                StudioTranscriptEvent::Anchor {
                    timestamp: "2026-12-05T09:06:08.000Z".into(),
                    elapsed_secs: 10_801,
                },
                StudioTranscriptEvent::Utterance {
                    utterance_seq: Some(3),
                    captured_at: "2026-12-05T09:06:08.000Z".into(),
                    duration_ms: 1_200,
                    speaker: Some("Mic".into()),
                    is_playback: false,
                    words: vec!["one".into(), "two".into()],
                    phonemes: vec!["fə".into(), "do".into()],
                },
            ]
        );

        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn overlapping_windows_and_sub_threshold_jitter_do_not_emit_spurious_gaps() -> Result<()> {
        let dir = env::temp_dir().join(format!("studio-dual-overlap-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir)?;
        let start: DateTime<Utc> = "2026-12-21T22:40:00.000Z".parse()?;
        let mut journal =
            StudioTranscriptFile::create_in_dir(&dir, start, ["Mic".into(), "System".into()])?;

        journal.write_chunk(
            start,
            5_000,
            Some(TranscriptSpeaker::Playback),
            ["lɔ̃ŋ"],
            ["Long sentence."],
            None,
        )?;
        // Concurrent mic window arriving after playback must not emit a gap or rewind high-water mark.
        journal.write_chunk(
            start + TimeDelta::milliseconds(2_000),
            960,
            Some(TranscriptSpeaker::Mic),
            ["jɛp"],
            ["Yep."],
            None,
        )?;
        // 20ms jitter (< 50ms) does not emit a gap.
        journal.write_chunk(
            start + TimeDelta::milliseconds(5_020),
            1_000,
            Some(TranscriptSpeaker::Playback),
            ["nɛkst"],
            ["Next."],
            None,
        )?;
        // Exact 50ms silence gap after 6.020s -> emits Gap(50ms).
        journal.write_chunk(
            start + TimeDelta::milliseconds(6_070),
            500,
            Some(TranscriptSpeaker::Mic),
            ["dʌn"],
            ["Done."],
            None,
        )?;

        let plain_path = journal.paths().plain.clone();
        let detailed_path = journal.paths().detailed.clone();
        drop(journal);

        assert_eq!(
            fs::read_to_string(&plain_path)?,
            concat!(
                "        Long sentence.\n",
                "          /lɔ̃ŋ/\n",
                "Yep.\n",
                "  /jɛp/\n",
                "        Next.\n",
                "          /nɛkst/\n",
                "Done.\n",
                "  /dʌn/\n",
            ),
        );

        let gaps: Vec<(String, u64)> = read_events(&detailed_path)?
            .into_iter()
            .filter_map(|event| match event {
                StudioTranscriptEvent::Gap {
                    timestamp,
                    duration_ms,
                } => Some((timestamp, duration_ms)),
                _ => None,
            })
            .collect();
        assert_eq!(gaps, vec![("2026-12-21T22:40:06.020Z".into(), 50)]);

        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn flush_resumes_after_a_receipt_lands_between_gap_and_utterance() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let start: DateTime<Utc> = "2026-12-23T12:00:00.000Z".parse()?;
        let mut journal = StudioTranscriptFile::create_in_dir(
            dir.path(),
            start,
            ["Mic".into(), "System".into()],
        )?;
        let paths = journal.paths().clone();
        assert_eq!(
            journal.write_chunk(start, 500, None, ["a"], ["First"], Some(10))?,
            Some(10)
        );
        let second = |file: &mut StudioTranscriptFile| {
            file.write_chunk(
                start + TimeDelta::seconds(3700),
                500,
                None,
                ["b"],
                ["Second"],
                None,
            )
        };
        // The gap has reached the file but sync failed. A previous delivery
        // can be acknowledged at this valid line boundary before Flush.
        journal.fault.once("detailed-sync");
        assert_eq!(
            second(&mut journal)
                .unwrap_err()
                .root_cause()
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::raw_os_error),
            Some(112)
        );
        assert!(matches!(
            read_events(&paths.detailed)?.last(),
            Some(StudioTranscriptEvent::Gap { .. })
        ));
        append_studio_transcript_event(
            &paths.detailed,
            &StudioTranscriptEvent::DotDelivery {
                acknowledged_at: "2026-12-23T13:01:41.000Z".into(),
                session_id: "synthetic".into(),
                batch_id: "synthetic".into(),
                batch_sequence: 1,
                utterance_seqs: vec![10],
                through_utterance_seq: 10,
                state: "delivered".into(),
            },
        )?;
        // The second projection can fail as well. Neither retry should
        // advance the sequence, duplicate metadata or overwrite the receipt.
        journal.fault.once("plain");
        assert_eq!(
            second(&mut journal)
                .unwrap_err()
                .root_cause()
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::raw_os_error),
            Some(112)
        );
        assert_eq!(second(&mut journal)?, Some(11));
        journal.finish()?;
        assert!(matches!(
            read_events(&paths.detailed)?.as_slice(),
            [
                StudioTranscriptEvent::SessionStart { .. },
                StudioTranscriptEvent::Utterance {
                    utterance_seq: Some(10),
                    ..
                },
                StudioTranscriptEvent::Gap { .. },
                StudioTranscriptEvent::DotDelivery {
                    through_utterance_seq: 10,
                    ..
                },
                StudioTranscriptEvent::Anchor { .. },
                StudioTranscriptEvent::Utterance {
                    utterance_seq: Some(11),
                    ..
                },
                StudioTranscriptEvent::SessionEnd { .. }
            ]
        ));
        assert_eq!(
            fs::read_to_string(paths.plain)?.matches("Second").count(),
            1
        );
        Ok(())
    }

    #[test]
    fn a_torn_independent_receipt_cannot_swallow_a_new_utterance() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let start = Utc::now();
        let mut journal = StudioTranscriptFile::create_in_dir(
            dir.path(),
            start,
            ["Mic".into(), "System".into()],
        )?;
        let paths = journal.paths().clone();
        let mut other = OpenOptions::new().append(true).open(&paths.detailed)?;
        other.write_all(b"{\"type\":")?;
        let before = fs::read(&paths.detailed)?;
        let torn = journal
            .write_chunk(start, 500, None, ["a"], ["First"], Some(1))
            .unwrap_err();
        assert_eq!(
            torn.root_cause().to_string(),
            "another transcript write is incomplete"
        );
        assert_eq!(fs::read(&paths.detailed)?, before);
        assert_eq!(fs::metadata(&paths.plain)?.len(), 0);
        Ok(())
    }

    #[test]
    fn dot_delivery_cursor_appends_interleave_cleanly_while_transcript_file_is_open() -> Result<()>
    {
        let dir = env::temp_dir().join(format!("studio-dual-cursor-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir)?;
        let start: DateTime<Utc> = "2026-12-23T12:00:00.000Z".parse()?;
        let mut journal =
            StudioTranscriptFile::create_in_dir(&dir, start, ["Mic".into(), "System".into()])?;
        let detailed_path = journal.paths().detailed.clone();

        let seq1 = journal.write_chunk(start, 500, None, ["wʌn"], ["First"], Some(10))?;
        assert_eq!(seq1, Some(10));

        // Append a durable DotDelivery event via an independent append handle while
        // `StudioTranscriptFile` still holds its open handle.
        append_studio_transcript_event(
            &detailed_path,
            &StudioTranscriptEvent::DotDelivery {
                acknowledged_at: "2026-12-23T12:00:01.000Z".into(),
                session_id: "sess-a".into(),
                batch_id: "batch-a".into(),
                batch_sequence: 1,
                utterance_seqs: vec![10],
                through_utterance_seq: 10,
                state: "delivered".into(),
            },
        )?;

        // Writing a subsequent utterance through the original open handle must NOT
        // overwrite the appended cursor event.
        let seq2 = journal.write_chunk(
            start + TimeDelta::seconds(2),
            600,
            None,
            ["tuː"],
            ["Second"],
            Some(11),
        )?;
        assert_eq!(seq2, Some(11));
        drop(journal);

        let events = read_events(&detailed_path)?;
        assert!(events.iter().any(|event| matches!(
            event,
            StudioTranscriptEvent::DotDelivery {
                through_utterance_seq: 10,
                batch_sequence: 1,
                ..
            }
        )));
        let utterance_seqs: Vec<Option<u64>> = events
            .iter()
            .filter_map(|event| match event {
                StudioTranscriptEvent::Utterance { utterance_seq, .. } => Some(*utterance_seq),
                _ => None,
            })
            .collect();
        assert_eq!(utterance_seqs, vec![Some(10), Some(11)]);

        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
