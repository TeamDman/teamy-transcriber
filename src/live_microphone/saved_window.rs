use crate::capture::LiveAudioSource;
use crate::domain::RecordingId;
use chrono::DateTime;
use chrono::Utc;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub(super) struct SavedWindow {
    pub(super) pending: Option<std::sync::Arc<super::recovery::PendingCapture>>,
    pub(super) id: RecordingId,
    pub(super) started_at: DateTime<Utc>,
    pub(super) source: LiveAudioSource,
    pub(super) duration_ms: u64,
    pub(super) peak_dbfs: f32,
    pub(super) wav_path: PathBuf,
}
