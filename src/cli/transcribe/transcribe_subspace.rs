use cloud_terrastodon_registry::ActionSubspace;
use facet::Facet;

/// Action subspaces distinguishing read-only transcription from explicit file writes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Facet)]
#[repr(u8)]
pub enum TranscribeSubspace {
    /// Read media files and return structured transcript data without writing output files.
    ReadOnly,
    /// Read media files and write an explicit output file or retain recording artifacts.
    WriteOutput,
}

impl ActionSubspace for TranscribeSubspace {}
