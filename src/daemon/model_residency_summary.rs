use facet::Facet;

/// Summary of shared models currently loaded inside the resident daemon.
#[derive(Clone, Debug, Default, Eq, PartialEq, Facet)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent IPC residency indicators preserve existing status fields"
)]
pub struct ModelResidencySummary {
    #[facet(default)]
    pub tinyasr_loaded: bool,
    pub tinyasr_model_dir: Option<String>,
    pub whisper_loaded: bool,
    pub whisper_model_dir: Option<String>,
    pub phone_loaded: bool,
    /// Bytes of model allocations owned by the phone worker at the end of loading.
    #[facet(default)]
    pub phone_device_bytes: Option<usize>,
    pub phone_model_dir: Option<String>,
    pub vad_loaded: bool,
}

impl ModelResidencySummary {
    #[must_use]
    pub const fn has_words(&self) -> bool {
        self.whisper_loaded || self.tinyasr_loaded
    }
    #[must_use]
    pub const fn word_label(&self) -> &'static str {
        if self.tinyasr_loaded {
            "TinyASR · CPU"
        } else if self.whisper_loaded {
            "Whisper · CUDA"
        } else {
            "Words"
        }
    }
    #[must_use]
    pub fn word_dir(&self) -> Option<&str> {
        self.tinyasr_model_dir
            .as_deref()
            .or(self.whisper_model_dir.as_deref())
    }
}
