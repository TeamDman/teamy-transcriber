use super::RecoveryItem;
use facet::Facet;

#[derive(Clone, Debug, Default, Eq, PartialEq, Facet)]
pub struct RecoveryReport {
    pub pending: Vec<RecoveryItem>,
    pub attempt: Option<RecoveryItem>,
    pub pcm_bytes: usize,
    pub high_water: bool,
    pub pending_journals: usize,
    pub issue: Option<String>,
}

impl RecoveryReport {
    #[must_use]
    pub(crate) fn attention(&self) -> bool {
        self.high_water
            || self.issue.is_some()
            || self
                .pending
                .iter()
                .any(|row| row.can_retry || row.can_flush)
    }

    #[must_use]
    pub fn unsaved(&self) -> bool {
        self.pending_journals != 0 || !self.pending.is_empty()
    }
}
