//! Machine-readable event records written to `.detailed.ndjson` studio transcripts.

use facet::Facet;

/// One newline-delimited JSON event in a Studio `.detailed.ndjson` transcript.
#[derive(Clone, Debug, Eq, Facet, PartialEq)]
#[facet(tag = "event", rename_all = "snake_case")]
#[repr(u8)]
pub enum StudioTranscriptEvent {
    /// Opening header emitted when a Studio transcript pair is created.
    SessionStart {
        timestamp: String,
        mic_label: String,
        playback_label: String,
    },
    /// All audio windows drained normally. Dot receipts can still follow.
    SessionEnd { timestamp: String },
    /// Periodic elapsed-time anchor emitted hourly during long sessions.
    Anchor {
        timestamp: String,
        elapsed_secs: u64,
    },
    /// Silence gap of at least 50 ms between consecutive audio windows.
    Gap { timestamp: String, duration_ms: u64 },
    /// One transcribed audio window with exact capture timestamp, duration, and text.
    Utterance {
        #[facet(default)]
        utterance_seq: Option<u64>,
        captured_at: String,
        duration_ms: u64,
        #[facet(default)]
        speaker: Option<String>,
        is_playback: bool,
        words: Vec<String>,
        phonemes: Vec<String>,
    },
    /// Durable Dot delivery cursor acknowledgement appended after Dot accepts a batch.
    DotDelivery {
        acknowledged_at: String,
        session_id: String,
        batch_id: String,
        batch_sequence: u32,
        utterance_seqs: Vec<u64>,
        through_utterance_seq: u64,
        state: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use eyre::Result;

    #[test]
    fn studio_transcript_events_round_trip_as_tagged_json_lines() -> Result<()> {
        let events = [
            StudioTranscriptEvent::SessionStart {
                timestamp: "2026-12-23T07:10:00.000Z".into(),
                mic_label: "Mic".into(),
                playback_label: "System".into(),
            },
            StudioTranscriptEvent::Gap {
                timestamp: "2026-12-23T07:10:01.000Z".into(),
                duration_ms: 74_210,
            },
            StudioTranscriptEvent::Anchor {
                timestamp: "2026-12-23T08:10:00.000Z".into(),
                elapsed_secs: 3_600,
            },
            StudioTranscriptEvent::Utterance {
                utterance_seq: Some(1),
                captured_at: "2026-12-23T07:11:15.210Z".into(),
                duration_ms: 1_152,
                speaker: Some("System".into()),
                is_playback: true,
                words: vec!["I am back.".into()],
                phonemes: vec!["æ̃mbæk".into()],
            },
            StudioTranscriptEvent::Utterance {
                utterance_seq: Some(2),
                captured_at: "2026-12-23T07:11:17.000Z".into(),
                duration_ms: 960,
                speaker: None,
                is_playback: false,
                words: vec!["thinking about the".into()],
                phonemes: vec!["θɪ̃ŋkɪ̃ŋəbaʊtðiz".into()],
            },
            StudioTranscriptEvent::SessionEnd {
                timestamp: "2026-12-23T07:11:18.000Z".into(),
            },
            StudioTranscriptEvent::DotDelivery {
                acknowledged_at: "2026-12-23T07:11:18.040Z".into(),
                session_id: "session-1".into(),
                batch_id: "batch-1".into(),
                batch_sequence: 1,
                utterance_seqs: vec![2],
                through_utterance_seq: 2,
                state: "delivered".into(),
            },
        ];

        for expected in events {
            let line = facet_json::to_string(&expected)?;
            assert!(!line.contains('\n'), "NDJSON line must stay single-line");
            let decoded: StudioTranscriptEvent = facet_json::from_str(&line)?;
            assert_eq!(decoded, expected);
        }
        Ok(())
    }

    #[test]
    fn decodes_legacy_utterance_lines_without_utterance_seq() -> Result<()> {
        let legacy = r#"{"event":"utterance","captured_at":"2026-12-23T07:11:17.000Z","duration_ms":960,"is_playback":false,"words":["legacy line"],"phonemes":["lɛɡəsi"]}"#;
        let decoded: StudioTranscriptEvent = facet_json::from_str(legacy)?;
        assert_eq!(
            decoded,
            StudioTranscriptEvent::Utterance {
                utterance_seq: None,
                captured_at: "2026-12-23T07:11:17.000Z".into(),
                duration_ms: 960,
                speaker: None,
                is_playback: false,
                words: vec!["legacy line".into()],
                phonemes: vec!["lɛɡəsi".into()],
            }
        );
        Ok(())
    }
}
