use super::candidate::Candidate;
use facet::Facet;

/// Bounded metadata for explicit review, never a target list supplied to the mover.
#[derive(Clone, Debug, Facet)]
pub(crate) struct PreviewItem {
    pub recording_id: String,
    pub source: String,
    pub duration_us: u64,
    pub bytes: u64,
    pub non_silent: bool,
}

impl From<&Candidate> for PreviewItem {
    fn from(c: &Candidate) -> Self {
        Self {
            recording_id: c.id.to_string(),
            source: if c.playback { "playback" } else { "microphone" }.to_owned(),
            duration_us: c.duration_us,
            bytes: c.size,
            non_silent: c.non_silent,
        }
    }
}
