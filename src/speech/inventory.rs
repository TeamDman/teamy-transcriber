use super::PackageStatus;
use super::SpeechEngine;
use facet::Facet;

#[derive(Clone, Debug, Facet)]
pub struct Inventory {
    pub schema_version: u16,
    pub selected: SpeechEngine,
    pub saved: bool,
    pub packages: Vec<PackageStatus>,
}
