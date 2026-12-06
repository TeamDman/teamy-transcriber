use crate::domain::RecordingId;
use chrono::DateTime;
use chrono::Utc;

#[derive(Clone, Copy)]
pub(super) struct SavedWindow {
    pub(super) id: RecordingId,
    pub(super) started_at: DateTime<Utc>,
    pub(super) source: LiveAudioSource,
}
use crate::capture::LiveAudioSource;
