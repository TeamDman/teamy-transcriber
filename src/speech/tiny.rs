//! Immutable CPU weights, one instance per word-model owner. Each decode
//! gets its own finite state. No CUDA, networking, training or text correction.
use super::TimedWord;
use super::artifact::ASR;
use super::artifact::VAD;
use crate::domain::TranscriptProvenance;
use crate::native_whisper::speech::detect_pcm;
use crate::native_whisper::speech::detect_windows;
use crate::transcription::BackendCapabilities;
use crate::transcription::SpeechPlan;
use crate::transcription::TranscriptionBackend;
use crate::transcription::TranscriptionError;
use crate::transcription::TranscriptionRequest;
use crate::transcription::TranscriptionResult;
use crate::transcription::read_normalized_wav;
use eyre::Result;
use eyre::ensure;
use std::fmt;
use std::path::Path;
use std::path::PathBuf;
use tinyasr::Files;
use tinyasr::Models;
use tinyasr::Transcription;
use tinyasr::VadState;
use tinyasr::Word;

pub(crate) struct TinyModel {
    pub dir: PathBuf,
    pub models: Models,
}

impl fmt::Debug for TinyModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TinyModel")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

/// Endpoint-only client for a separate host. Never parse or load ASR weights here.
pub(crate) fn load_vad(dir: &Path) -> Result<tinyasr::Vad> {
    tinyasr::Vad::from_onnx(&VAD.expand(dir)?).map_err(|e| eyre::eyre!("TinyASR VAD: {e}"))
}

pub(crate) fn text(words: &[Word]) -> String {
    let mut output = String::new();
    for word in words {
        if !word.join && !output.is_empty() {
            output.push(' ');
        }
        output.push_str(&word.text);
    }
    output
}

pub(crate) fn timed(words: &[Word], samples: usize) -> Vec<TimedWord> {
    let max_ms = u64::try_from(samples).unwrap_or(u64::MAX) / 16;
    words
        .iter()
        .map(|word| TimedWord::convert(word, max_ms))
        .collect()
}

impl TinyModel {
    pub fn load(dir: &Path) -> Result<Self> {
        // SHA-256 and length checks on both stored and expanded forms
        // precede the library parser. No environment-selected model code.
        let asr = ASR.expand(dir)?;
        let vad = VAD.expand(dir)?;
        let models = Models::load(Files {
            asr: &asr,
            vad: &vad,
        })
        .map_err(|error| eyre::eyre!("TinyASR: {error}"))?;
        ensure!(
            models.langs().contains(&"en"),
            "TinyASR model lacks English"
        );
        // The library defaults to one caller thread. Keep the optional
        // detached parallel pool off to bound CPU contention during capture.
        Ok(Self {
            dir: dir.into(),
            models,
        })
    }

    pub fn decode(&self, pcm: &[f32], stop: &mut dyn FnMut() -> bool) -> Result<Option<Vec<Word>>> {
        let mut decoder = Transcription::new(&self.models, "en", tinyasr::DEFAULT_BEAM)
            .map_err(|error| eyre::eyre!("TinyASR: {error}"))?;
        let mut words = Vec::new();
        for block in pcm.chunks(16_000) {
            if stop() {
                return Ok(None);
            }
            ensure!(block.iter().all(|s| s.is_finite()), "invalid PCM");
            decoder.push(block);
            // Drain available pieces before EOF as well as after finish.
            // The iterator can yield None while awaiting more audio.
            for piece in decoder.by_ref() {
                if stop() {
                    return Ok(None);
                }
                words.extend(piece);
            }
        }
        decoder.finish();
        for piece in decoder {
            if stop() {
                return Ok(None);
            }
            words.extend(piece);
        }
        Ok(Some(words))
    }

    pub(crate) fn plan_pcm(
        &self,
        pcm: &[f32],
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<SpeechPlan> {
        let mut state = VadState::new();
        detect_pcm(VAD.expanded_sha256, pcm, stop, &mut |window| {
            Ok(self.models.silero().chunk(&mut state, window))
        })
    }

    pub(crate) fn decode_pcm(
        &self,
        pcm: &[f32],
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<TranscriptionResult> {
        self.recognize_samples(pcm.to_vec(), stop)?
            .ok_or_else(|| eyre::eyre!("word recognition cancelled"))
    }

    fn recognize(
        &self,
        request: &TranscriptionRequest,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<TranscriptionResult>, TranscriptionError> {
        self.recognize_samples(read_normalized_wav(&request.audio_path)?, stop)
    }

    fn recognize_samples(
        &self,
        mut samples: Vec<f32>,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<TranscriptionResult>, TranscriptionError> {
        for sample in &mut samples {
            *sample = sample.clamp(-1.0, 1.0);
        }
        let Some(words) = self
            .decode(&samples, stop)
            .map_err(|e| TranscriptionError::Inference(e.to_string()))?
        else {
            return Ok(None);
        };
        let result = text(&words);
        // A detector may flag a cough or click. The workflow records this as
        // a completed no-speech clip, never an empty transcript or fatal error.
        Ok(Some(TranscriptionResult {
            provenance: TranscriptProvenance::RawAsr,
            text: result,
            words: timed(&words, samples.len()),
        }))
    }
}

impl TranscriptionBackend for TinyModel {
    fn recognition_info(&self, words: &[TimedWord]) -> Option<super::RecognitionInfo> {
        Some(super::RecognitionInfo::new(
            super::SpeechEngine::Tinyasr,
            Some(super::artifact::TINY_REV.into()),
            words,
        ))
    }
    fn detect_speech(
        &self,
        audio: &Path,
        should_stop: &mut dyn FnMut() -> bool,
    ) -> Result<SpeechPlan, TranscriptionError> {
        let mut state = VadState::new();
        detect_windows(VAD.expanded_sha256, audio, should_stop, &mut |window| {
            Ok(self.models.silero().chunk(&mut state, window))
        })
        .map_err(|error| TranscriptionError::Audio(error.to_string()))
    }
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            backend_id: "tinyasr-int4-cpu-en".into(),
            local_only: true,
            accepts_normalized_audio: true,
        }
    }
    fn transcribe(
        &self,
        request: &TranscriptionRequest,
    ) -> Result<TranscriptionResult, TranscriptionError> {
        self.recognize(request, &mut || false)?
            .ok_or(TranscriptionError::EmptyResult)
    }
    fn transcribe_batch(
        &self,
        requests: &[TranscriptionRequest],
        should_stop: &mut dyn FnMut() -> bool,
        on_complete: &mut dyn FnMut(usize, TranscriptionResult) -> Result<(), TranscriptionError>,
    ) -> Result<bool, TranscriptionError> {
        for (index, request) in requests.iter().enumerate() {
            if should_stop() {
                return Ok(true);
            }
            let Some(result) = self.recognize(request, should_stop)? else {
                return Ok(true);
            };
            if should_stop() {
                return Ok(true);
            }
            on_complete(index, result)?;
        }
        Ok(false)
    }
}
