use super::SpeechEngine;
use facet::Facet;

/// Asset validation never starts a GPU, loads a recognizer or changes the selection.
#[derive(Clone, Debug, Facet)]
pub struct PackageStatus {
    pub engine: SpeechEngine,
    pub package: String,
    pub revision: Option<String>,
    pub source_revision: Option<String>,
    pub directory: String,
    pub language: String,
    pub device: String,
    pub requested_device: String,
    pub built_in: bool,
    pub available: bool,
    pub vad_present: bool,
    pub error: Option<String>,
}

impl PackageStatus {
    pub(crate) fn files(&self) -> std::io::Result<crate::transcription::LocalModelInventory> {
        use crate::transcription::LocalModelInventory;
        let model_home = &self.directory;
        if self.engine == SpeechEngine::Tinyasr {
            let root = std::path::PathBuf::from(model_home);
            // A checkout can also contain other languages or LFS pointers.
            // Only inspect the two files used by this package.
            let file_count = [super::artifact::ASR.name, super::artifact::VAD.name]
                .into_iter()
                .filter(|name| root.join(name).is_file())
                .count();
            Ok(LocalModelInventory {
                exists: root.is_dir(),
                root,
                file_count,
            })
        } else {
            LocalModelInventory::inspect(model_home)
        }
    }
}
