use facet::Facet;

/// Offsets into the immutable raw transcript. Never a second copy of user speech.
#[derive(Clone, Debug, Eq, Facet, PartialEq)]
pub struct WordOffset {
    pub start_ms: u64,
    pub end_ms: u64,
    pub start_byte: usize,
    pub end_byte: usize,
    pub join: bool,
}
