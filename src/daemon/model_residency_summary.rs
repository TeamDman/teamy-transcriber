use facet::Facet;

/// Summary of shared models currently loaded inside the resident daemon.
#[derive(Clone, Debug, Default, Eq, PartialEq, Facet)]
pub struct ModelResidencySummary {
    pub whisper_loaded: bool,
    pub whisper_model_dir: Option<String>,
    pub phone_loaded: bool,
    pub phone_model_dir: Option<String>,
    pub vad_loaded: bool,
}
