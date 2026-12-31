use chrono::DateTime;
use chrono::Utc;
use std::sync::Arc;
use std::time::Instant;

/// One timestamped mono PCM audio packet broadcast from a shared master microphone listener.
#[derive(Clone, Debug)]
pub struct CapturedAudioChunk {
    pub samples: Arc<[f32]>,
    pub sample_rate: u32,
    /// Wall clock for transcript and journal timestamps.
    pub captured_at: DateTime<Utc>,
    /// First sample in the local monotonic clock domain, before any queuing.
    pub first_frame: Instant,
}
