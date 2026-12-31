use crate::domain::ClipId;
use crate::domain::RecordingId;
use crate::domain::TimeRange;
use crate::domain::TranscriptProvenance;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::native_whisper::cuda::CudaWhisperRuntime;
use crate::native_whisper::cuda::LoadProgressCallback;
use crate::native_whisper::model::MODEL_DIMS_FILE_NAME;
use crate::native_whisper::model::MODEL_SAFETENSORS_FILE_NAME;
use crate::native_whisper::model::MODEL_SAFETENSORS_INDEX_FILE_NAME;
use crate::native_whisper::model::TOKENIZER_FILE_NAME;
use crate::native_whisper::model::WhisperModelArtifacts;
use crate::native_whisper::model::inspect_model_dir;
use crate::native_whisper::speech::DIRECTORY as SPEECH_MODEL_DIRECTORY;
use crate::native_whisper::speech::detect_pcm;
use crate::native_whisper::speech::detect_with_model as detect_speech_with_model;
use crate::native_whisper::speech::load as load_speech_model;
use facet::Facet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::OnceLock;
use teamy_whisper_native::MAX_BATCH_SIZE;
use teamy_whisper_native::vad::Silero;
use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, Facet, PartialEq)]
#[facet(rename_all = "snake_case")]
#[repr(u8)]
pub enum RuntimeAssetStatus {
    Present,
    Missing,
    WrongKind,
    Unavailable,
}

impl std::fmt::Display for RuntimeAssetStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = match self {
            Self::Present => "present",
            Self::Missing => "missing",
            Self::WrongKind => "wrong_kind",
            Self::Unavailable => "unavailable",
        };
        f.write_str(value)
    }
}

#[derive(Clone, Debug, Eq, Facet, PartialEq)]
pub struct NativeWhisperReadiness {
    pub model_dir: RuntimeAssetStatus,
    pub weights: RuntimeAssetStatus,
    pub dims: RuntimeAssetStatus,
    pub tokenizer: RuntimeAssetStatus,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendCapabilities {
    pub backend_id: String,
    pub local_only: bool,
    pub accepts_normalized_audio: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptionRequest {
    pub recording_id: RecordingId,
    pub clip_id: ClipId,
    pub audio_path: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptionResult {
    /// Model-produced clip-relative word times. Empty for backends without alignment.
    pub words: Vec<crate::speech::TimedWord>,
    pub provenance: TranscriptProvenance,
    pub text: String,
}

#[derive(Debug)]
pub enum SpeechPlan {
    Unavailable,
    Cancelled,
    Detected {
        ranges: Vec<TimeRange>,
        weights_sha256: String,
    },
}

pub trait TranscriptionBackend {
    /// Model provenance and byte ranges for the raw result, where available.
    fn recognition_info(
        &self,
        _words: &[crate::speech::TimedWord],
    ) -> Option<crate::speech::RecognitionInfo> {
        None
    }

    /// Plan speech windows when the backend has a prepared detector.
    /// # Errors
    /// Returns an error for corrupt detector assets or invalid audio.
    fn detect_speech(
        &self,
        audio: &Path,
        should_stop: &mut dyn FnMut() -> bool,
    ) -> Result<SpeechPlan, TranscriptionError> {
        let _ = (audio, should_stop);
        Ok(SpeechPlan::Unavailable)
    }
    /// Describe the backend without loading a model.
    fn capabilities(&self) -> BackendCapabilities;

    /// Transcribe one immutable clip.
    ///
    /// # Errors
    ///
    /// Returns an error when the backend cannot process the request.
    fn transcribe(
        &self,
        request: &TranscriptionRequest,
    ) -> Result<TranscriptionResult, TranscriptionError>;

    /// Maximum number of windows the caller should prepare at once.
    fn batch_capacity(&self) -> usize {
        1
    }

    /// Deliver completed windows in input order. A callback failure stops work;
    /// `true` reports cancellation. Completed callbacks are never replayed.
    ///
    /// # Errors
    /// Returns configuration, inference or callback errors.
    fn transcribe_batch(
        &self,
        requests: &[TranscriptionRequest],
        should_stop: &mut dyn FnMut() -> bool,
        on_complete: &mut dyn FnMut(usize, TranscriptionResult) -> Result<(), TranscriptionError>,
    ) -> Result<bool, TranscriptionError> {
        transcribe_serial(self, requests, should_stop, on_complete)
    }
}

fn transcribe_serial<B: TranscriptionBackend + ?Sized>(
    backend: &B,
    requests: &[TranscriptionRequest],
    should_stop: &mut dyn FnMut() -> bool,
    on_complete: &mut dyn FnMut(usize, TranscriptionResult) -> Result<(), TranscriptionError>,
) -> Result<bool, TranscriptionError> {
    for (index, request) in requests.iter().enumerate() {
        if should_stop() {
            return Ok(true);
        }
        on_complete(index, backend.transcribe(request)?)?;
    }
    Ok(should_stop())
}

#[derive(Clone, Debug)]
pub struct FakeTranscriptionBackend {
    text: String,
}

impl FakeTranscriptionBackend {
    #[must_use]
    pub fn with_text(text: impl Into<String>) -> Self {
        Self { text: text.into() }
    }
}

impl Default for FakeTranscriptionBackend {
    fn default() -> Self {
        Self::with_text("[fake transcription]")
    }
}

impl TranscriptionBackend for FakeTranscriptionBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            backend_id: "fake".to_string(),
            local_only: true,
            accepts_normalized_audio: true,
        }
    }

    fn transcribe(
        &self,
        request: &TranscriptionRequest,
    ) -> Result<TranscriptionResult, TranscriptionError> {
        if request.audio_path.as_os_str().is_empty() {
            return Err(TranscriptionError::EmptyAudioPath);
        }
        if self.text.trim().is_empty() {
            return Err(TranscriptionError::EmptyResult);
        }
        Ok(TranscriptionResult {
            provenance: TranscriptProvenance::RawAsr,
            text: self.text.clone(),
            words: Vec::new(),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeWhisperConfig {
    pub cuda: CudaWhisperOptions,
    pub model_dir: PathBuf,
    pub max_decode_tokens: usize,
}

struct CachedSpeechModel {
    model: Silero,
    hash: String,
}

impl std::fmt::Debug for CachedSpeechModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedSpeechModel")
            .field("hash", &self.hash)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub struct NativeWhisperBackend {
    config: NativeWhisperConfig,
    revision: Option<String>,
    model_artifacts: Arc<OnceLock<Result<WhisperModelArtifacts, String>>>,
    cuda_runtime: Arc<OnceLock<Result<CudaWhisperRuntime, String>>>,
    speech_model: Arc<OnceLock<Result<CachedSpeechModel, String>>>,
}

impl NativeWhisperBackend {
    #[must_use]
    pub fn new(config: NativeWhisperConfig) -> Self {
        Self {
            revision: crate::speech::snapshot_revision(&config.model_dir),
            config,
            model_artifacts: Arc::new(OnceLock::new()),
            cuda_runtime: Arc::new(OnceLock::new()),
            speech_model: Arc::new(OnceLock::new()),
        }
    }

    #[must_use]
    pub const fn config(&self) -> &NativeWhisperConfig {
        &self.config
    }

    pub(crate) fn revision_unchanged(&self) -> bool {
        self.revision == crate::speech::snapshot_revision(&self.config.model_dir)
    }

    pub(crate) fn loaded(&self) -> bool {
        self.cuda_runtime.get().is_some_and(Result::is_ok)
    }

    pub(crate) fn check_package(&self) -> Result<(), TranscriptionError> {
        self.validate_model_configuration()?;
        self.model_artifacts()?;
        Ok(())
    }

    #[must_use]
    pub fn readiness(&self) -> NativeWhisperReadiness {
        let root = &self.config.model_dir;
        let weights = if file_status(&root.join(MODEL_SAFETENSORS_FILE_NAME))
            == RuntimeAssetStatus::Present
            || file_status(&root.join(MODEL_SAFETENSORS_INDEX_FILE_NAME))
                == RuntimeAssetStatus::Present
        {
            RuntimeAssetStatus::Present
        } else {
            RuntimeAssetStatus::Missing
        };
        let dims = if file_status(&root.join(MODEL_DIMS_FILE_NAME)) == RuntimeAssetStatus::Present {
            RuntimeAssetStatus::Present
        } else {
            RuntimeAssetStatus::Missing
        };
        NativeWhisperReadiness {
            model_dir: directory_status(root),
            weights,
            dims,
            tokenizer: file_status(&root.join(TOKENIZER_FILE_NAME)),
        }
    }

    fn validate_configuration(&self, audio_path: &Path) -> Result<(), TranscriptionError> {
        if audio_path.as_os_str().is_empty() {
            return Err(TranscriptionError::EmptyAudioPath);
        }
        if !audio_path.is_file() {
            return Err(TranscriptionError::Configuration(format!(
                "normalized audio is missing: {}",
                audio_path.display()
            )));
        }
        self.validate_model_configuration()
    }

    fn validate_model_configuration(&self) -> Result<(), TranscriptionError> {
        if self.config.max_decode_tokens == 0 {
            return Err(TranscriptionError::Configuration(
                "max decode tokens must be greater than zero".to_string(),
            ));
        }
        let readiness = self.readiness();
        if readiness.model_dir != RuntimeAssetStatus::Present {
            return Err(TranscriptionError::Configuration(format!(
                "native model directory is {status}: {}",
                self.config.model_dir.display(),
                status = readiness.model_dir
            )));
        }
        if readiness.tokenizer != RuntimeAssetStatus::Present
            || readiness.weights != RuntimeAssetStatus::Present
            || readiness.dims != RuntimeAssetStatus::Present
        {
            return Err(TranscriptionError::Configuration(format!(
                "native model package is incomplete (weights={}, dims={}, tokenizer={}); supply canonical model.safetensors or indexed shards with dims.json + tokenizer.json",
                readiness.weights, readiness.dims, readiness.tokenizer
            )));
        }
        self.model_artifacts().map(|_| ())
    }

    /// Load model artifacts and the resident CUDA runtime without transcribing.
    ///
    /// # Errors
    ///
    /// Returns an error when the model package is incomplete or CUDA cannot
    /// initialize on the selected device.
    pub fn warm_up(&self) -> Result<(), TranscriptionError> {
        self.warm_up_with_progress(None)
    }

    /// Load model artifacts and the resident CUDA runtime while emitting
    /// fractional progress updates.
    ///
    /// # Errors
    ///
    /// Returns an error when the model package is incomplete or CUDA cannot
    /// initialize on the selected device.
    pub fn warm_up_with_progress(
        &self,
        on_progress: Option<LoadProgressCallback>,
    ) -> Result<(), TranscriptionError> {
        self.validate_model_configuration()?;
        let artifacts = self.model_artifacts()?;
        self.cuda_runtime
            .get_or_init(|| {
                CudaWhisperRuntime::load_with_progress(
                    artifacts.root.clone(),
                    self.config.cuda.device,
                    self.config.cuda.tf32,
                    self.config.cuda.batch_size,
                    on_progress,
                )
            })
            .as_ref()
            .map(|_runtime| ())
            .map_err(|error| TranscriptionError::Inference(error.clone()))
    }

    fn model_artifacts(&self) -> Result<WhisperModelArtifacts, TranscriptionError> {
        self.model_artifacts
            .get_or_init(|| {
                inspect_model_dir(&self.config.model_dir).map_err(|error| error.to_string())
            })
            .clone()
            .map_err(TranscriptionError::Configuration)
    }
}

impl NativeWhisperBackend {
    fn speech_weights(&self, vad_dir: &Path) -> Result<&CachedSpeechModel, TranscriptionError> {
        self.speech_model
            .get_or_init(|| {
                load_speech_model(vad_dir)
                    .map(|(model, hash)| CachedSpeechModel { model, hash })
                    .map_err(|error| format!("speech detection: {error:#}"))
            })
            .as_ref()
            .map_err(|error| TranscriptionError::Configuration(error.clone()))
    }

    pub(crate) fn plan_pcm(
        &self,
        samples: &[f32],
        stop: &mut dyn FnMut() -> bool,
    ) -> eyre::Result<SpeechPlan> {
        let dir = self.config.model_dir.join(SPEECH_MODEL_DIRECTORY);
        if !dir.try_exists()? {
            return Ok(SpeechPlan::Unavailable);
        }
        let cached = self.speech_weights(&dir)?;
        let mut stream = cached.model.new_stream();
        stream.reset();
        detect_pcm(&cached.hash, samples, stop, &mut |window| {
            stream.step(window).map_err(|e| eyre::eyre!(e.to_string()))
        })
    }

    pub(crate) fn decode_pcm(
        &self,
        samples: &[f32],
        stop: &mut dyn FnMut() -> bool,
    ) -> eyre::Result<TranscriptionResult> {
        let mut output = None;
        let cancelled = self.decode_windows(vec![samples.to_vec()], stop, &mut |_, result| {
            output = Some(result);
            Ok(())
        })?;
        eyre::ensure!(!cancelled, "word recognition cancelled");
        output.ok_or_else(|| TranscriptionError::EmptyResult.into())
    }

    fn decode_windows(
        &self,
        windows: Vec<Vec<f32>>,
        should_stop: &mut dyn FnMut() -> bool,
        on_complete: &mut dyn FnMut(usize, TranscriptionResult) -> Result<(), TranscriptionError>,
    ) -> Result<bool, TranscriptionError> {
        let artifacts = self.model_artifacts()?;
        let runtime = self
            .cuda_runtime
            .get_or_init(|| {
                CudaWhisperRuntime::load(
                    artifacts.root.clone(),
                    self.config.cuda.device,
                    self.config.cuda.tf32,
                    self.config.cuda.batch_size,
                )
            })
            .as_ref()
            .map_err(|error| TranscriptionError::Inference(error.clone()))?;
        let mut callback_error = None;
        let outcome = runtime.transcribe_batch(
            windows,
            self.config.max_decode_tokens,
            should_stop,
            &mut |index, text| {
                let result = if text.trim().is_empty() {
                    Err(TranscriptionError::EmptyResult)
                } else {
                    on_complete(
                        index,
                        TranscriptionResult {
                            provenance: TranscriptProvenance::RawAsr,
                            text,
                            words: Vec::new(),
                        },
                    )
                };
                result.map_err(|error| {
                    let message = error.to_string();
                    callback_error = Some(error);
                    message
                })
            },
        );
        if let Some(error) = callback_error {
            return Err(error);
        }
        outcome.map_err(TranscriptionError::Inference)
    }
}

impl TranscriptionBackend for NativeWhisperBackend {
    fn recognition_info(
        &self,
        words: &[crate::speech::TimedWord],
    ) -> Option<crate::speech::RecognitionInfo> {
        Some(crate::speech::RecognitionInfo::new(
            crate::speech::SpeechEngine::Whisper,
            self.revision.clone(),
            words,
        ))
    }
    fn detect_speech(
        &self,
        audio: &Path,
        should_stop: &mut dyn FnMut() -> bool,
    ) -> Result<SpeechPlan, TranscriptionError> {
        let vad_dir = self.config.model_dir.join(SPEECH_MODEL_DIRECTORY);
        if vad_dir.exists() {
            self.validate_configuration(audio)?;
            let cached = self.speech_weights(&vad_dir)?;
            return detect_speech_with_model(&cached.model, &cached.hash, audio, should_stop)
                .map_err(|e| {
                    TranscriptionError::Configuration(format!("speech detection: {e:#}"))
                });
        }
        Ok(SpeechPlan::Unavailable)
    }

    fn batch_capacity(&self) -> usize {
        MAX_BATCH_SIZE
    }

    fn transcribe_batch(
        &self,
        requests: &[TranscriptionRequest],
        should_stop: &mut dyn FnMut() -> bool,
        on_complete: &mut dyn FnMut(usize, TranscriptionResult) -> Result<(), TranscriptionError>,
    ) -> Result<bool, TranscriptionError> {
        if should_stop() {
            return Ok(true);
        }
        if requests.is_empty() {
            return Ok(false);
        }
        for request in requests {
            self.validate_configuration(&request.audio_path)?;
        }
        let windows = requests
            .iter()
            .map(|request| read_normalized_wav(&request.audio_path))
            .collect::<Result<Vec<_>, _>>()?;
        self.decode_windows(windows, should_stop, on_complete)
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            backend_id: "whisper-source-cuda".to_string(),
            local_only: true,
            accepts_normalized_audio: true,
        }
    }

    fn transcribe(
        &self,
        request: &TranscriptionRequest,
    ) -> Result<TranscriptionResult, TranscriptionError> {
        let mut result = None;
        self.transcribe_batch(
            std::slice::from_ref(request),
            &mut || false,
            &mut |_, text| {
                result = Some(text);
                Ok(())
            },
        )?;
        result.ok_or(TranscriptionError::EmptyResult)
    }
}

pub(crate) fn read_normalized_wav(path: &Path) -> Result<Vec<f32>, TranscriptionError> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|error| TranscriptionError::Audio(error.to_string()))?;
    let spec = reader.spec();
    if spec.sample_rate != crate::media::WHISPER_SAMPLE_RATE_HZ || spec.channels != 1 {
        return Err(TranscriptionError::Audio(format!(
            "word recognition expects 16 kHz mono WAV, found {} Hz / {} channels",
            spec.sample_rate, spec.channels
        )));
    }
    match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| TranscriptionError::Audio(error.to_string())),
        hound::SampleFormat::Int => {
            if spec.bits_per_sample > 16 {
                return Err(TranscriptionError::Audio(format!(
                    "word recognition does not accept integer WAVs wider than 16 bits (found {})",
                    spec.bits_per_sample
                )));
            }
            let scale = 2_f32.powi(i32::from(spec.bits_per_sample.saturating_sub(1)));
            reader
                .samples::<i16>()
                .map(|sample| {
                    sample
                        .map(|sample| f32::from(sample) / scale)
                        .map_err(|error| TranscriptionError::Audio(error.to_string()))
                })
                .collect()
        }
    }
}

fn file_status(path: &Path) -> RuntimeAssetStatus {
    if !path.exists() {
        RuntimeAssetStatus::Missing
    } else if path.is_file() {
        RuntimeAssetStatus::Present
    } else {
        RuntimeAssetStatus::WrongKind
    }
}

fn directory_status(path: &Path) -> RuntimeAssetStatus {
    if !path.exists() {
        RuntimeAssetStatus::Missing
    } else if path.is_dir() {
        RuntimeAssetStatus::Present
    } else {
        RuntimeAssetStatus::WrongKind
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalModelInventory {
    pub root: PathBuf,
    pub exists: bool,
    pub file_count: usize,
}

impl LocalModelInventory {
    /// # Errors
    ///
    /// Returns an error when the model directory exists but cannot be read.
    pub fn inspect(root: impl Into<PathBuf>) -> Result<Self, std::io::Error> {
        let root = root.into();
        if !root.exists() {
            return Ok(Self {
                root,
                exists: false,
                file_count: 0,
            });
        }

        let file_count = count_files(&root)?;
        Ok(Self {
            root,
            exists: true,
            file_count,
        })
    }
}

fn count_files(root: &Path) -> Result<usize, std::io::Error> {
    let mut count = 0;
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            count += count_files(&entry.path())?;
        } else if entry.file_type()?.is_file() {
            count += 1;
        }
    }
    Ok(count)
}

#[derive(Debug, Error)]
pub enum TranscriptionError {
    #[error("audio path cannot be empty")]
    EmptyAudioPath,
    #[error("transcription returned empty text")]
    EmptyResult,
    #[error("word recognition configuration is invalid: {0}")]
    Configuration(String),
    #[error("word recognition audio decoding failed: {0}")]
    Audio(String),
    #[error("word recognition inference failed: {0}")]
    Inference(String),
}
