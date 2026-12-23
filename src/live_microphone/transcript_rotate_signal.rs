//! Synchronized signal requesting mid-session Studio transcript file rotation.

use chrono::DateTime;
use chrono::Utc;
use std::sync::Mutex;

/// Signals an active live session to open a fresh paired transcript file set
/// for audio windows finishing at or after the requested rotation timestamp.
#[derive(Debug, Default)]
pub struct TranscriptRotateSignal {
    pending_since: Mutex<Option<DateTime<Utc>>>,
}

impl TranscriptRotateSignal {
    /// Request rotation to a fresh transcript pair for audio finishing at or after `at`.
    pub fn request_rotate(&self, at: DateTime<Utc>) {
        if let Ok(mut pending) = self.pending_since.lock() {
            *pending = Some(at);
        }
    }

    /// Clear any stale pending rotation when a brand-new live session starts.
    pub fn clear(&self) {
        if let Ok(mut pending) = self.pending_since.lock() {
            *pending = None;
        }
    }

    /// Consume and return the pending cutoff when `window_end` reaches or passes it.
    #[must_use]
    pub fn take_if_due(&self, window_end: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let mut pending = self.pending_since.lock().ok()?;
        let cutoff = (*pending)?;
        (window_end >= cutoff).then(|| {
            *pending = None;
            cutoff
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;

    #[test]
    fn rotation_triggers_only_once_window_reaches_cutoff() {
        let signal = TranscriptRotateSignal::default();
        let cutoff = Utc::now();
        signal.request_rotate(cutoff);

        assert_eq!(
            signal.take_if_due(cutoff - TimeDelta::milliseconds(1)),
            None
        );
        assert_eq!(signal.take_if_due(cutoff), Some(cutoff));
        assert_eq!(
            signal.take_if_due(cutoff + TimeDelta::seconds(1)),
            None,
            "consumed rotation should not fire twice"
        );
    }

    #[test]
    fn clear_discards_pending_rotation() {
        let signal = TranscriptRotateSignal::default();
        let cutoff = Utc::now();
        signal.request_rotate(cutoff);
        signal.clear();
        assert_eq!(signal.take_if_due(cutoff + TimeDelta::seconds(5)), None);
    }
}
