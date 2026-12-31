use facet::Facet;

#[derive(Clone, Debug, Default, Facet)]
pub(crate) struct PruneReport {
    pub action: String,
    pub private: bool,
    pub below_ms: Option<u32>,
    pub include_untranscribed: bool,
    pub inspected: usize,
    pub protected: usize,
    pub non_silent: usize,
    pub eligible: usize,
    pub eligible_bytes: u64,
    /// Up to 32 of the eligible recordings, sorted by ID, only in a dry run.
    pub sample: Vec<super::PreviewItem>,
    pub preview_id: Option<String>,
    pub batch_id: Option<String>,
    pub available_batches: Vec<String>,
    pub moved: usize,
    pub skipped: usize,
    pub cancelled: bool,
}
