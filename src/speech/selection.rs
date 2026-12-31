use super::SpeechEngine;
use super::artifact::TINY_REV;
use crate::paths::AppHome;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use std::io::Write;
use std::path::Path;

const FILE: &str = "speech-model.json";
const VERSION: u16 = 1;

/// Stored only after explicit validation and selection. Unset packages
/// preserve the pre-existing model-selection.json and cache lookup rules.
#[derive(Clone, Debug, Facet, PartialEq, Eq)]
pub(crate) struct Selection {
    pub schema_version: u16,
    pub engine: SpeechEngine,
    pub language: String,
    pub tinyasr_dir: Option<String>,
    pub tinyasr_revision: String,
    pub whisper_dir: Option<String>,
    pub whisper_revision: Option<String>,
    pub cuda_device: Option<u16>,
}

impl Default for Selection {
    fn default() -> Self {
        Self {
            schema_version: VERSION,
            engine: SpeechEngine::Whisper,
            language: "en".into(),
            tinyasr_dir: None,
            tinyasr_revision: TINY_REV.into(),
            whisper_dir: None,
            whisper_revision: None,
            cuda_device: None,
        }
    }
}

impl Selection {
    pub fn read(home: &AppHome) -> Result<Self> {
        let path = home.join(FILE);
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let settings: Self =
            facet_json::from_slice(&std::fs::read(path)?).wrap_err("invalid speech-model.json")?;
        ensure!(
            settings.schema_version == VERSION
                && settings.language == "en"
                && settings.tinyasr_revision == TINY_REV,
            "unsupported speech model settings or revision; review speech-model.json"
        );
        for dir in [&settings.whisper_dir, &settings.tinyasr_dir]
            .into_iter()
            .flatten()
        {
            ensure!(Path::new(dir).is_absolute(), "invalid speech package path");
        }
        Ok(settings)
    }

    pub(super) fn save(&self, home: &AppHome, previous: &Self) -> Result<()> {
        home.ensure_dir()?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(home.join("speech-model.lock"))?;
        lock.try_lock()
            .wrap_err("another model selection is in progress")?;
        ensure!(
            &Self::read(home)? == previous,
            "model selection changed; refresh before saving"
        );
        let mut file = tempfile::NamedTempFile::new_in(home.as_ref())?;
        file.write_all(facet_json::to_string_pretty(self)?.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(home.join(FILE))
            .wrap_err("could not atomically save speech settings")?;
        Ok(())
    }
}
