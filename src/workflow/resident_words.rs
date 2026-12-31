use super::TranscriptionOptions;
use super::TranscriptionSession;
use crate::native_whisper::cuda::LoadProgressCallback;
use crate::speech::SpeechEngine;
#[cfg(feature = "tinyasr-cpu")]
use crate::speech::tiny::TinyModel;
use crate::transcription::NativeWhisperBackend;
use crate::transcription::NativeWhisperConfig;
use crate::transcription::TranscriptionBackend;
use eyre::Result;
use eyre::eyre;
use std::path::Path;
#[cfg(feature = "tinyasr-cpu")]
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

/// The owner has exactly one resident word recognizer. Phone weights are
/// managed independently. `TinyASR` live and file sessions share its Arc.
#[derive(Debug)]
pub(super) enum ResidentWords {
    Whisper(NativeWhisperBackend),
    #[cfg(feature = "tinyasr-cpu")]
    Tiny(Arc<TinyModel>),
}

impl TranscriptionSession {
    pub(super) fn backend(&self) -> Result<&dyn TranscriptionBackend> {
        match &self.backend {
            Some(ResidentWords::Whisper(model)) => Ok(model),
            #[cfg(feature = "tinyasr-cpu")]
            Some(ResidentWords::Tiny(model)) => Ok(model.as_ref()),
            None => Err(eyre!("no word recognizer loaded")),
        }
    }

    #[cfg(feature = "tinyasr-cpu")]
    pub(crate) fn tiny_model(&self) -> Option<Arc<TinyModel>> {
        match &self.backend {
            Some(ResidentWords::Tiny(model)) => Some(Arc::clone(model)),
            _ => None,
        }
    }

    pub(crate) fn resident(&self) -> Option<(SpeechEngine, &Path)> {
        match &self.backend {
            Some(ResidentWords::Whisper(model)) if model.loaded() => {
                Some((SpeechEngine::Whisper, &model.config().model_dir))
            }
            #[cfg(feature = "tinyasr-cpu")]
            Some(ResidentWords::Tiny(model)) => Some((SpeechEngine::Tinyasr, &model.dir)),
            _ => None,
        }
    }

    pub(super) fn activate(
        &mut self,
        options: &TranscriptionOptions,
        eager: bool,
        progress: Option<LoadProgressCallback>,
    ) -> Result<Duration> {
        self.slot.retain()?;
        let result = self.replace_backend(options, eager, progress);
        if self.backend.is_none() {
            self.slot.release();
        }
        result
    }

    fn replace_backend(
        &mut self,
        options: &TranscriptionOptions,
        eager: bool,
        progress: Option<LoadProgressCallback>,
    ) -> Result<Duration> {
        let started = Instant::now();
        if options.engine == SpeechEngine::Tinyasr {
            #[cfg(not(feature = "tinyasr-cpu"))]
            return Err(eyre!("TinyASR requires a build with -TinyAsr"));
            #[cfg(feature = "tinyasr-cpu")]
            {
                if matches!(&self.backend,Some(ResidentWords::Tiny(model)) if model.dir==options.model_dir)
                {
                    return Ok(Duration::ZERO);
                }
                let replacement = TinyModel::load(&options.model_dir)?;
                self.backend = Some(ResidentWords::Tiny(Arc::new(replacement)));
                return Ok(started.elapsed());
            }
        }

        let config = NativeWhisperConfig {
            model_dir: options.model_dir.clone(),
            cuda: options.cuda,
            max_decode_tokens: options.max_decode_tokens,
        };
        if let Some(ResidentWords::Whisper(model)) = &self.backend
            && model.config() == &config
        {
            eyre::ensure!(
                model.revision_unchanged(),
                "Whisper package changed while resident. Finish the session and unload idle models before retrying."
            );
            if eager && !model.loaded() {
                if let Err(error) = model.warm_up_with_progress(progress) {
                    self.backend = None;
                    return Err(error.into());
                }
                return Ok(started.elapsed());
            }
            return Ok(Duration::ZERO);
        }

        let next = NativeWhisperBackend::new(config);
        // Preflight the new package before releasing functioning weights.
        // Avoid a second GPU allocation, even transiently, on CUDA -> CUDA.
        let previous = match &self.backend {
            Some(ResidentWords::Whisper(old)) if old.loaded() => Some(old.config().clone()),
            _ => None,
        };
        if previous.is_some() {
            next.check_package()?;
            self.backend = None;
        }
        if (eager || previous.is_some() || self.backend.is_some())
            && let Err(error) = next.warm_up_with_progress(progress)
        {
            drop(next);
            if let Some(previous) = previous {
                let rollback = NativeWhisperBackend::new(previous);
                rollback.warm_up().map_err(|failure|eyre!(
                    "switch failed ({error}); restoring the previous Whisper model also failed ({failure})"))?;
                self.backend = Some(ResidentWords::Whisper(rollback));
                return Err(eyre!(
                    "switch failed ({error}); previous Whisper model restored"
                ));
            }
            return Err(error.into());
        }
        self.backend = Some(ResidentWords::Whisper(next));
        Ok(started.elapsed())
    }
}
