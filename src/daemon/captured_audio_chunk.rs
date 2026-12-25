use chrono::DateTime;
use chrono::Utc;
use std::sync::Arc;

/// One timestamped mono PCM audio packet broadcast from a shared master microphone listener.
#[derive(Clone, Debug)]
pub struct CapturedAudioChunk {
    pub samples: Arc<[f32]>,
    pub sample_rate: u32,
    pub captured_at: DateTime<Utc>,
}
