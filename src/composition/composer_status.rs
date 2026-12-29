use facet::Facet;
use uuid::Uuid;

/// Acknowledgement only. No dictated or typed text crosses back through IPC.
#[derive(Clone, Debug, Eq, Facet, PartialEq)]
pub struct ComposerStatus {
    pub document: Uuid,
    pub revision: u64,
    pub typed_bytes: usize,
    pub storage: String,
    pub history_id: Option<String>,
}
