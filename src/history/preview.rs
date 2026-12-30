use super::Entry;
use crate::composition::MAX_MESSAGE_BYTES;
use crate::composition::SavedMessage;
use crate::composition::TimedSpeechSegment;
use crate::composition::compose_interwoven;
use crate::live_microphone::StudioTranscriptEvent;
use chrono::DateTime;
use chrono::Utc;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use facet::Facet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;

const MAX_PREVIEW: u64 = 2 * 1024 * 1024;

/// Loaded on explicit selection only. Incomplete previews never masquerade
/// as the complete message in copy actions or the CLI.
#[derive(Default, Facet)]
pub(crate) struct Preview {
    pub entry: Entry,
    pub text: String,
    pub timeline: String,
    pub journal: String,
    pub typed: String,
    pub recovered: String,
    pub warnings: Vec<String>,
}

impl std::fmt::Debug for Preview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Preview")
            .field("state", &self.entry.state)
            .finish_non_exhaustive()
    }
}

impl Preview {
    pub(crate) fn load(root: &Path, entry: Entry) -> Result<Self> {
        let mut preview = Self {
            entry,
            ..Self::default()
        };
        if let Some(path) = preview.entry.message.clone() {
            preview.recover_message(root, &path)?;
            return Ok(preview);
        }
        if let Some(path) = &preview.entry.plain {
            match super::read(root, path, MAX_PREVIEW) {
                Ok((plain, cut)) => {
                    preview.text = plain;
                    if cut {
                        preview
                            .warnings
                            .push("Plain preview limited to 2 MiB.".into());
                    }
                }
                Err(_) => preview.warnings.push("Plain file unavailable.".into()),
            }
        }
        if let Some(path) = &preview.entry.detailed {
            match super::read(root, path, MAX_PREVIEW) {
                Ok((journal, cut)) => {
                    if cut {
                        preview
                            .warnings
                            .push("Journal preview limited to 2 MiB.".into());
                    }
                    let mut recovered = String::new();
                    let mut skipped = 0usize;
                    for line in journal.lines().filter(|s| !s.trim().is_empty()) {
                        match facet_json::from_str::<StudioTranscriptEvent>(line) {
                            Ok(StudioTranscriptEvent::SessionStart {
                                timestamp,
                                mic_label,
                                playback_label,
                            }) => {
                                let _ = writeln!(
                                    preview.timeline,
                                    "Started {timestamp} · {mic_label} / {playback_label}"
                                );
                            }
                            Ok(StudioTranscriptEvent::SessionEnd { timestamp }) => {
                                let _ = writeln!(preview.timeline, "Ended {timestamp}");
                            }
                            Ok(StudioTranscriptEvent::Utterance {
                                captured_at,
                                speaker,
                                is_playback,
                                words,
                                phonemes,
                                ..
                            }) => {
                                let source = speaker.as_deref().unwrap_or(if is_playback {
                                    "Playback"
                                } else {
                                    "Mic"
                                });
                                let text = if words.is_empty() {
                                    phonemes.join(" ")
                                } else {
                                    words.join(" ")
                                };
                                let _ =
                                    writeln!(preview.timeline, "[{captured_at}] {source}  {text}");
                                if !phonemes.is_empty() && !words.is_empty() {
                                    let _ =
                                        writeln!(preview.timeline, "  /{}/", phonemes.join(" "));
                                }
                                let _ = writeln!(recovered, "{text}");
                            }
                            Ok(_) => {}
                            Err(_) => skipped += 1,
                        }
                    }
                    if skipped != 0 {
                        preview.warnings.push(format!("{skipped} unrecognized or partial journal lines. Valid events are still available."));
                    }
                    if preview.text.trim().is_empty() {
                        preview.text = recovered;
                    } else if matches!(preview.entry.state.as_str(), "Unconfirmed" | "Incomplete")
                        && !recovered.trim().is_empty()
                        && preview.text.trim() != recovered.trim()
                    {
                        // Journal writes precede plain writes. After a crash an intact,
                        // nonempty plain file can still be missing the final words.
                        // Offer the alternate projection separately, never concatenate.
                        preview.recovered = recovered;
                    }
                    preview.journal = journal;
                }
                Err(_) => preview
                    .warnings
                    .push("Detailed journal unavailable.".into()),
            }
        }
        Ok(preview)
    }

    fn recover_message(&mut self, root: &Path, file: &Path) -> Result<()> {
        let (raw, cut) = super::read(root, file, MAX_MESSAGE_BYTES)?;
        ensure!(!cut, "Oversized saved message");
        let saved: SavedMessage = facet_json::from_str(&raw).map_err(|_invalid_file| {
            eyre!("Damaged appendix. The original dictation is unchanged.")
        })?;
        ensure!(
            self.entry.id == format!("message:{}", saved.document),
            "Invalid saved message"
        );
        let _ = saved
            .validated_typed_bytes()
            .map_err(|_invalid| eyre!("Invalid saved message"))?;
        let entries = saved.resolved_entries();
        let combined_typed = saved.combined_typed_text();
        let _ = writeln!(
            self.timeline,
            "Typed edit saved {} · revision {}",
            saved.updated_at, saved.revision
        );
        for entry in &entries {
            let preview_line = entry.text.lines().next().unwrap_or_default();
            let _ = writeln!(
                self.timeline,
                "[{}] Typed  {preview_line}",
                entry.created_at.to_rfc3339()
            );
        }
        let mut missing = saved.unavailable;
        let mut speech_segments: Vec<TimedSpeechSegment> = Vec::new();
        let mut speech_bytes = 0_usize;
        let mut remaining = 32 * MAX_PREVIEW;
        let mut seen = HashSet::new();
        let mut full = false;
        for (name, seqs) in saved.sources {
            if full {
                missing = missing.saturating_add(seqs.len());
                continue;
            }
            validate_journal_filename(&name)?;
            let mut by_seq = read_journal_utterances(
                root,
                &name,
                &seqs,
                &mut remaining,
                &mut full,
                &mut missing,
            );
            let _ = writeln!(self.timeline, "{name}");
            for seq in seqs {
                if !full
                    && seen.insert((name.clone(), seq))
                    && let Some(Some((at, source, text))) = by_seq.remove(&seq)
                    && reserve_segment_bytes(&mut speech_bytes, &text, MAX_PREVIEW)
                {
                    let _ = writeln!(self.timeline, "[{at}] {source}  {text}");
                    let parsed_ts = DateTime::parse_from_rfc3339(&at)
                        .ok()
                        .map(|dt| dt.with_timezone(&Utc));
                    speech_segments.push(TimedSpeechSegment::new(parsed_ts, text));
                } else {
                    // Never splice later words across a missing segment or a size cutoff.
                    full = true;
                    missing = missing.saturating_add(1);
                }
            }
        }
        if missing > 0 {
            self.warnings.push(format!("{missing} speech segments unavailable, ambiguous or outside the preview limit. Typed text preserved."));
        }
        self.typed = combined_typed;
        self.text = compose_interwoven(&speech_segments, &entries);
        Ok(())
    }

    pub fn initial_section(&self) -> usize {
        [
            &self.text,
            &self.timeline,
            &self.journal,
            &self.typed,
            &self.recovered,
        ]
        .into_iter()
        .position(|part| !part.is_empty())
        .unwrap_or(0)
    }
}

fn validate_journal_filename(name: &str) -> Result<()> {
    ensure!(name.len() <= 255, "Invalid journal name");
    ensure!(
        name.ends_with(".detailed.ndjson")
            && !name.contains([':', '/', '\\'])
            && Path::new(name).file_name().and_then(|s| s.to_str()) == Some(name),
        "Unsafe saved journal reference"
    );
    Ok(())
}

type JournalUtteranceMap = HashMap<u64, Option<(String, String, String)>>;

fn read_journal_utterances(
    root: &Path,
    name: &str,
    seqs: &[u64],
    remaining: &mut u64,
    full: &mut bool,
    missing: &mut usize,
) -> JournalUtteranceMap {
    let wanted: HashSet<_> = seqs.iter().copied().collect();
    let mut by_seq: JournalUtteranceMap = HashMap::new();
    if *remaining == 0 {
        return by_seq;
    }
    let Ok((journal, cut)) = super::read(root, &root.join(name), *remaining) else {
        return by_seq;
    };
    *remaining = remaining.saturating_sub(journal.len() as u64);
    if cut {
        // An unseen duplicate sequence could make this identity ambiguous.
        *remaining = 0;
        *missing = missing.saturating_add(seqs.len());
        *full = true;
        return by_seq;
    }
    for line in journal.lines() {
        if let Ok(StudioTranscriptEvent::Utterance {
            utterance_seq: Some(seq),
            captured_at,
            speaker,
            words,
            phonemes,
            is_playback,
            ..
        }) = facet_json::from_str(line)
            && wanted.contains(&seq)
        {
            let text = if words.is_empty() {
                phonemes.join(" ")
            } else {
                words.join(" ")
            };
            let source = speaker.unwrap_or_else(|| {
                if is_playback {
                    "Playback".into()
                } else {
                    "Mic".into()
                }
            });
            // Ambiguous identities must not substitute another utterance.
            by_seq
                .entry(seq)
                .and_modify(|slot| *slot = None)
                .or_insert(Some((captured_at, source, text)));
        }
    }
    by_seq
}

fn reserve_segment_bytes(speech_bytes: &mut usize, text: &str, limit: u64) -> bool {
    let bytes = *speech_bytes + usize::from(*speech_bytes > 0) + text.len();
    if bytes as u64 > limit {
        return false;
    }
    *speech_bytes = bytes;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_limit_counts_utf8_and_the_separator_before_mutation() {
        let mut bytes = 1_usize;
        assert!(!reserve_segment_bytes(&mut bytes, "β", 3));
        assert_eq!(bytes, 1);
        assert!(reserve_segment_bytes(&mut bytes, "β", 4));
        assert_eq!(bytes, 4);
        assert_eq!(
            Preview {
                journal: "{}".into(),
                ..Preview::default()
            }
            .initial_section(),
            2
        );
        assert_eq!(
            Preview {
                timeline: "start".into(),
                ..Preview::default()
            }
            .initial_section(),
            1
        );
    }
}
