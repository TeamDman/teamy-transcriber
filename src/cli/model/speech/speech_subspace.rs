use cloud_terrastodon_registry::ActionSubspace;
use facet::Facet;

/// Distinguish local package inspection from an explicit default change.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Facet)]
#[repr(u8)]
pub enum SpeechSubspace {
    Inspect,
    Select,
}
impl ActionSubspace for SpeechSubspace {}
