//! Document-local text. No transport, clipboard, microphone or replay API.
mod appendix;
mod appendix_entry;
mod composer_command;
mod composer_status;
mod draft_writer;
mod saved_appendix_entry;
mod saved_message;
mod timed_speech_segment;

pub(crate) use appendix::Appendix;
pub(crate) use appendix_entry::AppendixEntry;
use chrono::Local;
pub use composer_command::ComposerCommand;
pub use composer_status::ComposerStatus;
pub(crate) use draft_writer::DraftWriter;
pub(crate) use saved_appendix_entry::SavedAppendixEntry;
pub(crate) use saved_message::SavedMessage;
use std::fmt::Write as _;
pub(crate) use timed_speech_segment::TimedSpeechSegment;

pub(crate) const MAX_TYPED_BYTES: usize = 64 * 1024;
pub(crate) const MAX_MESSAGE_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const MESSAGE_SUFFIX: &str = ".appendix.json";

/// Keep a long note from displacing the rolling voice preview. This bounded
/// summary is used only by the translucent overlay, never for copy or storage.
pub(crate) fn overlay_preview(mut speech: String, typed: &str) -> String {
    let trimmed = typed.trim();
    if !trimmed.is_empty() {
        let first = trimmed.lines().next().unwrap_or_default();
        let mut chars = first.chars();
        let prefix: String = chars.by_ref().take(41).collect();
        if !speech.is_empty() {
            speech.push('\n');
        }
        speech.push_str("Typed · ");
        speech.push_str(&prefix);
        if chars.next().is_some() || first.len() < trimmed.len() {
            speech.push('…');
        }
    }
    speech
}

/// Keep authored text distinct from timestamped dictation in every local output.
pub(crate) fn compose(mut speech: String, typed: &str) -> String {
    if !typed.trim().is_empty() {
        if !speech.is_empty() {
            if !speech.ends_with('\n') {
                speech.push('\n');
            }
            speech.push('\n');
        }
        speech.push_str("Appendix (typed)\n");
        speech.push_str(typed);
    }
    speech
}

/// Interweave timestamped appendix blocks chronologically among spoken speech segments.
///
/// Placement rules (deterministic):
/// - Spoken segments keep their original document order.
/// - Non-empty appendix entries are ordered stably by `(created_at, original_index)`.
/// - Each appendix entry is inserted before the first speech segment whose capture timestamp
///   is strictly greater than `entry.created_at`.
/// - On an exact timestamp tie (`utterance.timestamp == entry.created_at`), speech comes first
///   and the appendix block follows immediately after it.
/// - If no speech segment has a strictly greater timestamp (including when utterances have no
///   comparable timestamps or the entry was added at the end), the entry appears at the end.
/// - Consecutive appendix entries in the same chronological slot share one `Appendix (typed)`
///   header, preserving exact byte-for-byte compatibility with legacy end-of-document appendices.
#[must_use]
pub(crate) fn compose_interwoven(
    speech: &[TimedSpeechSegment],
    entries: &[AppendixEntry],
) -> String {
    compose_interwoven_with_timestamps(speech, entries, false)
}

/// Same as [`compose_interwoven`], optionally prefixing each appendix entry with its local
/// `[HH:MM:SS]` creation timestamp when `show_timestamps` is enabled.
#[must_use]
pub(crate) fn compose_interwoven_with_timestamps(
    speech: &[TimedSpeechSegment],
    entries: &[AppendixEntry],
    show_timestamps: bool,
) -> String {
    let active_speech: Vec<&TimedSpeechSegment> = speech
        .iter()
        .filter(|segment| !segment.text.is_empty())
        .collect();
    let mut active_entries: Vec<(usize, &AppendixEntry)> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.has_content())
        .collect();

    if active_entries.is_empty() {
        return join_speech_run(&active_speech);
    }

    active_entries.sort_by(|(idx_a, a), (idx_b, b)| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| idx_a.cmp(idx_b))
    });

    // Slot `i` holds appendix entries inserted immediately before `active_speech[i]`;
    // slot `active_speech.len()` holds entries placed after all speech segments.
    let mut slots: Vec<Vec<&AppendixEntry>> = vec![Vec::new(); active_speech.len() + 1];
    let has_comparable_speech = active_speech.iter().any(|s| s.timestamp.is_some());
    for (_, entry) in active_entries {
        let slot_index = if has_comparable_speech {
            active_speech
                .iter()
                .position(|segment| segment.timestamp.is_some_and(|ts| ts > entry.created_at))
                .unwrap_or(active_speech.len())
        } else {
            active_speech.len()
        };
        slots[slot_index].push(entry);
    }

    let mut out = String::new();
    let mut pending_speech: Vec<&TimedSpeechSegment> = Vec::new();
    for (index, segment) in active_speech.iter().enumerate() {
        if !slots[index].is_empty() {
            flush_speech_run(&mut out, &mut pending_speech);
            append_appendix_run(&mut out, &slots[index], show_timestamps);
        }
        pending_speech.push(segment);
    }
    flush_speech_run(&mut out, &mut pending_speech);
    if !slots[active_speech.len()].is_empty() {
        append_appendix_run(&mut out, &slots[active_speech.len()], show_timestamps);
    }
    out
}

fn join_speech_run(segments: &[&TimedSpeechSegment]) -> String {
    let mut out = String::new();
    for segment in segments {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&segment.text);
    }
    out
}

fn flush_speech_run(out: &mut String, run: &mut Vec<&TimedSpeechSegment>) {
    if run.is_empty() {
        return;
    }
    let joined = join_speech_run(run);
    run.clear();
    if !out.is_empty() {
        push_blank_line_separator(out);
    }
    out.push_str(&joined);
}

fn append_appendix_run(out: &mut String, entries: &[&AppendixEntry], show_timestamps: bool) {
    if entries.is_empty() {
        return;
    }
    if !out.is_empty() {
        push_blank_line_separator(out);
    }
    out.push_str("Appendix (typed)\n");
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 && !out.ends_with('\n') {
            out.push('\n');
        }
        if show_timestamps {
            let local_time = entry.created_at.with_timezone(&Local).format("%H:%M:%S");
            let _ = write!(out, "[{local_time}] ");
        }
        out.push_str(&entry.text);
    }
}

fn push_blank_line_separator(out: &mut String) {
    if out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;
    use chrono::Utc;
    use uuid::Uuid;

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn entry(ts: &str, text: &str) -> AppendixEntry {
        let at = utc(ts);
        AppendixEntry {
            id: Uuid::new_v4(),
            created_at: at,
            updated_at: at,
            text: text.to_owned(),
        }
    }

    #[test]
    fn legacy_saved_message_json_without_entries_synthesizes_timestamped_entry() {
        let doc_id = Uuid::new_v4();
        let legacy_json = format!(
            r#"{{"document":"{doc_id}","revision":2,"updated_at":"2026-12-23T11:01:02Z","typed":"legacy note\nline 2","sources":[],"unavailable":0}}"#
        );
        let parsed: SavedMessage = facet_json::from_str(&legacy_json).unwrap();
        assert_eq!(parsed.entries.len(), 0);
        let resolved = parsed.resolved_entries();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].id, doc_id);
        assert_eq!(resolved[0].created_at, utc("2026-12-23T11:01:02Z"));
        assert_eq!(resolved[0].updated_at, utc("2026-12-23T11:01:02Z"));
        assert_eq!(resolved[0].text, "legacy note\nline 2");
        assert_eq!(parsed.combined_typed_text(), "legacy note\nline 2");
    }

    #[test]
    fn interweaving_places_entries_before_between_and_after_utterances() {
        let speech = vec![
            TimedSpeechSegment::new(Some(utc("2026-12-30T10:00:10Z")), "First spoken line."),
            TimedSpeechSegment::new(Some(utc("2026-12-30T10:00:30Z")), "Second spoken line."),
        ];
        let entries = vec![
            entry("2026-12-30T10:00:05Z", "Prep link before speech"),
            entry("2026-12-30T10:00:20Z", "Middle snippet A"),
            entry("2026-12-30T10:00:22Z", "Middle snippet B"),
            entry("2026-12-30T10:00:40Z", "Closing note"),
        ];

        let composed = compose_interwoven(&speech, &entries);
        assert_eq!(
            composed,
            concat!(
                "Appendix (typed)\n",
                "Prep link before speech\n\n",
                "First spoken line.\n\n",
                "Appendix (typed)\n",
                "Middle snippet A\n",
                "Middle snippet B\n\n",
                "Second spoken line.\n\n",
                "Appendix (typed)\n",
                "Closing note",
            )
        );
    }

    #[test]
    fn interweaving_breaks_exact_timestamp_ties_deterministically_speech_before_appendix() {
        let t = utc("2026-12-30T10:00:10Z");
        let speech = vec![
            TimedSpeechSegment::new(Some(t), "Utterance at t"),
            TimedSpeechSegment::new(Some(utc("2026-12-30T10:00:20Z")), "Later utterance"),
        ];
        let entries = vec![
            AppendixEntry {
                id: Uuid::from_u128(2),
                created_at: t,
                updated_at: t,
                text: "First tie note".to_owned(),
            },
            AppendixEntry {
                id: Uuid::from_u128(1),
                created_at: t,
                updated_at: t,
                text: "Second tie note".to_owned(),
            },
        ];

        let composed = compose_interwoven(&speech, &entries);
        assert_eq!(
            composed,
            concat!(
                "Utterance at t\n\n",
                "Appendix (typed)\n",
                "First tie note\n",
                "Second tie note\n\n",
                "Later utterance",
            )
        );
    }

    #[test]
    fn interweaving_appends_at_end_when_utterances_have_no_comparable_timestamps() {
        let speech = vec![
            TimedSpeechSegment::new(None, "First"),
            TimedSpeechSegment::new(None, "Second"),
        ];
        let entries = vec![entry("2026-12-30T10:00:01Z", "Typed note")];
        assert_eq!(
            compose_interwoven(&speech, &entries),
            "First\nSecond\n\nAppendix (typed)\nTyped note"
        );
    }

    #[test]
    fn editing_existing_entry_preserves_created_at_while_append_records_fresh_timestamp() {
        let mut appendix = Appendix::default();
        let t1 = utc("2026-12-30T10:00:05Z");
        let t2 = utc("2026-12-30T10:00:20Z");
        let t3 = utc("2026-12-30T10:00:35Z");

        let first_id = appendix
            .append_entry("initial typo".into(), t1)
            .unwrap()
            .unwrap();
        let second_id = appendix
            .append_entry("second block".into(), t2)
            .unwrap()
            .unwrap();
        assert_ne!(first_id, second_id);

        appendix
            .edit_entry(first_id, "fixed typo".into(), t3)
            .unwrap();

        assert_eq!(appendix.entries().len(), 2);
        assert_eq!(appendix.entries()[0].id, first_id);
        assert_eq!(appendix.entries()[0].created_at, t1);
        assert_eq!(appendix.entries()[0].updated_at, t3);
        assert_eq!(appendix.entries()[0].text, "fixed typo");
        assert_eq!(appendix.entries()[1].created_at, t2);
        assert_eq!(appendix.text(), "fixed typo\nsecond block");
    }
}
