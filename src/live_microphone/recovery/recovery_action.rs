use crate::domain::RecordingId;
use facet::Facet;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Facet)]
#[facet(tag = "action", rename_all = "snake_case")]
#[repr(u8)]
pub enum RecoveryAction {
    Status,
    Flush {
        recording_id: Option<RecordingId>,
    },
    RetryMissing {
        recording_id: RecordingId,
    },
    RetryRecording {
        recording_id: RecordingId,
        words: bool,
        phonemes: bool,
    },
}

impl RecoveryAction {
    pub(crate) const fn inference(self) -> bool {
        matches!(
            self,
            Self::RetryMissing { .. } | Self::RetryRecording { .. }
        )
    }
}
