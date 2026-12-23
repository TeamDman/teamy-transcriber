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
    /// Periodic elapsed-time anchor emitted hourly during long sessions.
    Anchor {
        timestamp: String,
        elapsed_secs: u64,
    },
    /// Silence gap of at least 50 ms between consecutive audio windows.
    Gap { timestamp: String, duration_ms: u64 },
    /// One transcribed audio window with exact capture timestamp, duration, and text.
    Utterance {
        captured_at: String,
        duration_ms: u64,
        #[facet(default)]
        speaker: Option<String>,
        is_playback: bool,
        words: Vec<String>,
        phonemes: Vec<String>,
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
                captured_at: "2026-12-23T07:11:15.210Z".into(),
                duration_ms: 1_152,
                speaker: Some("System".into()),
                is_playback: true,
                words: vec!["I am back.".into()],
                phonemes: vec!["æ̃mbæk".into()],
            },
            StudioTranscriptEvent::Utterance {
                captured_at: "2026-12-23T07:11:17.000Z".into(),
                duration_ms: 960,
                speaker: None,
                is_playback: false,
                words: vec!["thinking about the".into()],
                phonemes: vec!["θɪ̃ŋkɪ̃ŋəbaʊtðiz".into()],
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
}
