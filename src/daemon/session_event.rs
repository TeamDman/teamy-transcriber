use facet::Facet;

/// Live event emitted by a daemon session and observable by attuned clients.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
#[facet(tag = "event", rename_all = "snake_case")]
#[repr(u8)]
pub enum SessionEvent {
    Utterance {
        session_id: String,
        timestamp: String,
        text: String,
        phonemes: Option<String>,
        is_playback: bool,
    },
    AudioLevel {
        session_id: String,
        /// Quantized peak amplitude in `0..=1000` (permille of full-scale PCM `0.0..=1.0`).
        peak_permille: u16,
        /// Quantized RMS amplitude in `0..=1000` (permille of full-scale PCM `0.0..=1.0`).
        rms_permille: u16,
    },
    Status {
        session_id: String,
        message: String,
    },
    Ended {
        session_id: String,
        reason: String,
    },
}
