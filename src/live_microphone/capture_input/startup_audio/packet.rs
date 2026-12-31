use chrono::DateTime;
use chrono::Utc;

/// Sole-owner packet after any shared-device cut, ready for recording.
pub(super) struct Packet {
    pub(super) samples: Box<[f32]>,
    pub(super) sample_rate: u32,
    pub(super) captured_at: DateTime<Utc>,
}
