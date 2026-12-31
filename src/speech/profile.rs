use super::PackageStatus;
use super::Selection;
use super::SpeechEngine;
use super::artifact::ASR;
use super::artifact::TINY_PACKAGE;
use super::artifact::TINY_REV;
use super::artifact::TINY_SOURCE;
use super::artifact::VAD;
use super::snapshot_revision;
use crate::cli::cuda_whisper_options::resolve_cuda_whisper_options;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::native_whisper::safetensors_manifest::validate_safetensors_files;
use crate::native_whisper::selection::validate_prepared;
use crate::native_whisper::speech::DIRECTORY as SPEECH_MODEL_DIRECTORY;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::WhisperModelDir;
use eyre::Result;
use eyre::ensure;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Profile {
    pub engine: SpeechEngine,
    pub dir: PathBuf,
    pub cuda_device: Option<u16>,
    expected_revision: Option<String>,
}

impl Profile {
    /// Snapshot the decision at submission. An old --model-dir without an
    /// engine remains an explicit Whisper override even after selecting `TinyASR`.
    pub fn resolve(
        home: &AppHome,
        cache: &CacheHome,
        engine: Option<SpeechEngine>,
        directory: Option<&str>,
    ) -> Result<Self> {
        let selected = Selection::read(home)?;
        let engine = engine.unwrap_or_else(|| {
            if directory.is_some() {
                SpeechEngine::Whisper
            } else {
                selected.engine
            }
        });
        Self::from_settings(home, cache, &selected, engine, directory)
    }

    pub fn from_settings(
        home: &AppHome,
        cache: &CacheHome,
        selected: &Selection,
        engine: SpeechEngine,
        directory: Option<&str>,
    ) -> Result<Self> {
        let mut dir = if let Some(directory) = directory {
            ensure!(!directory.trim().is_empty(), "choose a model directory");
            PathBuf::from(directory)
        } else {
            match engine {
                SpeechEngine::Tinyasr => selected.tinyasr_dir.as_ref().map_or_else(
                    || cache.join("models").join("tinyasr").join(TINY_REV),
                    PathBuf::from,
                ),
                SpeechEngine::Whisper => match &selected.whisper_dir {
                    Some(path) => PathBuf::from(path),
                    None => WhisperModelDir::resolve(home, cache)?.into(),
                },
            }
        };
        if engine == SpeechEngine::Tinyasr
            && !dir.join(ASR.name).is_file()
            && dir.join("models").join(ASR.name).is_file()
        {
            dir.push("models");
        }
        // Same path identity for a saved Windows package, caller-relative
        // overrides and daemon requests. Leave missing paths for diagnostics.
        if let Ok(normalized) = dir.canonicalize() {
            dir = normalized;
        }
        Ok(Self {
            dir,
            engine,
            expected_revision: if directory.is_none() && engine == SpeechEngine::Whisper {
                selected.whisper_revision.clone()
            } else {
                None
            },
            cuda_device: (engine == SpeechEngine::Whisper)
                .then_some(selected.cuda_device)
                .flatten(),
        })
    }

    /// Apply the same package validation and effective device at either capture entry point.
    pub fn live_words(
        home: &AppHome,
        cache: &CacheHome,
        engine: Option<SpeechEngine>,
        directory: Option<&str>,
    ) -> Result<(SpeechEngine, WhisperModelDir, CudaWhisperOptions)> {
        let profile = Self::resolve(home, cache, engine, directory)?;
        profile.validate()?;
        let cuda = profile.cuda()?;
        Ok((profile.engine, WhisperModelDir::from(profile.dir), cuda))
    }

    /// Phone-only and monitor paths can use a saved standalone Silero VAD.
    /// No speech model, `TinyASR` support or CUDA word settings are required.
    pub fn optional_vad(
        home: &AppHome,
        cache: &CacheHome,
        directory: Option<&str>,
    ) -> Result<WhisperModelDir> {
        let package = Self::resolve(home, cache, Some(SpeechEngine::Whisper), directory)?;
        Ok(WhisperModelDir::from(package.dir))
    }

    pub fn cuda(&self) -> Result<CudaWhisperOptions> {
        if self.engine == SpeechEngine::Tinyasr {
            return Ok(CudaWhisperOptions::default());
        }
        self.apply_device(resolve_cuda_whisper_options()?)
    }

    pub fn apply_device(&self, mut options: CudaWhisperOptions) -> Result<CudaWhisperOptions> {
        if let Some(id) = self.cuda_device {
            options.device = id
                .to_string()
                .parse()
                .map_err(|err| eyre::eyre!("invalid CUDA device: {err}"))?;
        }
        Ok(options)
    }

    pub fn validate(&self) -> Result<String> {
        ensure!(
            self.engine.compiled(),
            "TinyASR support is not in this build. Rebuild with -TinyAsr or select Whisper."
        );
        match self.engine {
            SpeechEngine::Tinyasr => {
                ASR.checked(&self.dir)?;
                VAD.checked(&self.dir)?;
                Ok(TINY_PACKAGE.to_owned())
            }
            SpeechEngine::Whisper => {
                if let Some(expected) = &self.expected_revision {
                    ensure!(
                        self.revision().as_ref() == Some(expected),
                        "Whisper package revision changed. Check and explicitly select a model folder again."
                    );
                }
                let model = validate_prepared(&WhisperModelDir::from(self.dir.clone()))?;
                let dims = model
                    .dims
                    .ok_or_else(|| eyre::eyre!("missing Whisper dimensions"))?;
                validate_safetensors_files(&model.safetensors_paths, &dims)?;
                let a = &dims.audio;
                let t = &dims.text;
                let name = match (
                    a.n_audio_state,
                    a.n_audio_layer,
                    t.n_text_layer,
                    a.n_mels,
                    t.n_vocab,
                ) {
                    (768, 12, 12, 80, 51865) => "Whisper small",
                    (1280, 32, 32, 128, 51866) => "Whisper large-v3",
                    _ => "Whisper",
                };
                Ok(format!(
                    "{name} · {} mels · {} layers · width {}",
                    a.n_mels, a.n_audio_layer, a.n_audio_state
                ))
            }
        }
    }

    pub fn revision(&self) -> Option<String> {
        if self.engine == SpeechEngine::Tinyasr {
            return Some(TINY_REV.to_owned());
        }
        snapshot_revision(&self.dir)
    }

    pub fn status(&self) -> PackageStatus {
        let validation = self.validate();
        let device = match self.engine {
            SpeechEngine::Tinyasr => "cpu".to_owned(),
            SpeechEngine::Whisper => self.cuda().map_or_else(
                |_| "invalid CUDA settings".into(),
                |options| format!("cuda:{}", options.device),
            ),
        };
        let status = validation.and_then(|s| {
            self.cuda()?;
            Ok(s)
        });
        PackageStatus {
            engine: self.engine,
            package: status.as_ref().map_or_else(
                |_| match self.engine {
                    SpeechEngine::Tinyasr => TINY_PACKAGE.to_owned(),
                    SpeechEngine::Whisper => "Whisper".into(),
                },
                Clone::clone,
            ),
            revision: self.revision(),
            source_revision: (self.engine == SpeechEngine::Tinyasr).then(|| TINY_SOURCE.into()),
            directory: self.dir.display().to_string(),
            language: "en".into(),
            device,
            built_in: self.engine.compiled(),
            requested_device: match self.engine {
                SpeechEngine::Tinyasr => "cpu".into(),
                SpeechEngine::Whisper => self
                    .cuda_device
                    .map_or_else(|| "auto".into(), |id| format!("cuda:{id}")),
            },
            vad_present: status.is_ok()
                && (self.engine == SpeechEngine::Tinyasr
                    || self.dir.join(SPEECH_MODEL_DIRECTORY).exists()),
            available: status.is_ok(),
            error: status.err().map(|e| format!("{e:#}")),
        }
    }
}

#[cfg(test)]
mod optional_vad_tests {
    use super::*;

    #[test]
    fn monitor_and_phones_keep_optional_vad_without_a_word_model() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = AppHome(dir.path().join("home"));
        let cache = CacheHome(dir.path().join("cache"));
        let custom = dir.path().join("standalone-vad");
        let saved = Selection {
            engine: SpeechEngine::Tinyasr,
            whisper_dir: Some(custom.display().to_string()),
            ..Selection::default()
        };
        saved.save(&home, &Selection::default())?;
        let optional = Profile::optional_vad(&home, &cache, None)?;
        assert_eq!(optional.to_path_buf(), custom);
        assert!(!optional.exists());
        let other = dir.path().join("alternate");
        assert_eq!(
            Profile::optional_vad(&home, &cache, other.to_str())?.to_path_buf(),
            other
        );
        Ok(())
    }
}
