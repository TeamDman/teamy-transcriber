use super::model_residency_summary::ModelResidencySummary;
use crate::native_whisper::cuda::LoadProgressCallback;
use crate::native_whisper::speech::DIRECTORY as SPEECH_MODEL_DIRECTORY;
use crate::paths::AppHome;
use crate::paths::PhoneModelDir;
use crate::paths::WhisperModelDir;
use crate::phone_runtime::PhoneChunk;
use crate::speech::SpeechEngine;
#[cfg(feature = "tinyasr-cpu")]
use crate::speech::tiny::TinyModel;
use crate::storage::RecordingStore;
use crate::workflow::TranscriptionOptions;
use crate::workflow::TranscriptionReport;
use crate::workflow::TranscriptionSession;
use eyre::Result;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Weak;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::sync::mpsc::channel;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationScope;
use teamy_whisper_native::CudaDeviceIndex;

enum DaemonPhoneRequest {
    Samples {
        pcm: Arc<[f32]>,
        reply: Sender<Result<Vec<PhoneChunk>>>,
    },
    Recognize {
        path: PathBuf,
        reply: Sender<Result<Vec<PhoneChunk>>>,
    },
    Shutdown,
}

/// Dedicated thread hosting the `!Send` CUDA `PhoneModel` inside the resident daemon.
struct DaemonPhoneWorker {
    model_dir: PhoneModelDir,
    resident_device_bytes: usize,
    requests: Sender<DaemonPhoneRequest>,
    join: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for DaemonPhoneWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonPhoneWorker")
            .field("model_dir", &self.model_dir)
            .finish_non_exhaustive()
    }
}

impl DaemonPhoneWorker {
    fn load(model_dir: &PhoneModelDir) -> Result<Self> {
        Self::load_with_progress(model_dir, None)
    }

    fn load_with_progress(
        model_dir: &PhoneModelDir,
        progress: Option<LoadProgressCallback>,
    ) -> Result<Self> {
        let (ready_tx, ready_rx) = channel::<std::result::Result<usize, String>>();
        let (requests, request_rx) = channel();
        let dir_clone = model_dir.clone();
        let join = std::thread::Builder::new()
            .name("daemon-phone-model".to_owned())
            .spawn(move || {
                let loaded = if let Some(callback) = progress {
                    dir_clone.load_with_progress(CudaDeviceIndex::FIRST, &mut |step| {
                        callback(step);
                    })
                } else {
                    dir_clone.load(CudaDeviceIndex::FIRST)
                };
                match loaded {
                    Ok(model) => {
                        if ready_tx.send(Ok(model.resident_device_bytes())).is_ok() {
                            serve_phone_requests(&model, &request_rx);
                        }
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(format!("{error:#}")));
                    }
                }
            })
            .map_err(|error| eyre::eyre!("could not start daemon phone model thread: {error}"))?;
        match ready_rx.recv() {
            Ok(Ok(resident_device_bytes)) => Ok(Self {
                resident_device_bytes,
                model_dir: model_dir.clone(),
                requests,
                join: Some(join),
            }),
            Ok(Err(message)) => {
                let _ = join.join();
                Err(eyre::eyre!("{message}"))
            }
            Err(_) => {
                let _ = join.join();
                Err(eyre::eyre!("daemon phone model thread stopped during load"))
            }
        }
    }

    fn recognize_pcm(&self, pcm: Arc<[f32]>) -> Result<Vec<PhoneChunk>> {
        let (reply, response) = channel();
        self.requests
            .send(DaemonPhoneRequest::Samples { pcm, reply })
            .map_err(|_error| eyre::eyre!("daemon phone worker stopped"))?;
        response
            .recv()
            .map_err(|_error| eyre::eyre!("daemon phone worker stopped"))?
    }

    fn recognize(&self, path: &Path) -> Result<Vec<PhoneChunk>> {
        let (reply, response) = channel();
        self.requests
            .send(DaemonPhoneRequest::Recognize {
                path: path.to_path_buf(),
                reply,
            })
            .map_err(|_error| eyre::eyre!("daemon phone model thread stopped"))?;
        response
            .recv()
            .map_err(|_error| eyre::eyre!("daemon phone model thread stopped"))?
    }
}

impl Drop for DaemonPhoneWorker {
    fn drop(&mut self) {
        let _ = self.requests.send(DaemonPhoneRequest::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn serve_phone_requests(
    model: &teamy_whisper_native::phones::PhoneModel,
    requests: &Receiver<DaemonPhoneRequest>,
) {
    for request in requests {
        match request {
            DaemonPhoneRequest::Samples { pcm, reply } => {
                let _ = reply.send(crate::phone_runtime::recognize_pcm(model, &pcm));
            }
            DaemonPhoneRequest::Recognize { path, reply } => {
                let _ = reply.send(crate::phone_runtime::recognize_wav(model, &path, None));
            }
            DaemonPhoneRequest::Shutdown => break,
        }
    }
}

/// Resident model owner shared across all live and batch transcription jobs in the daemon.
///
/// Loads Whisper and `PhoneticXeus` weights once on the scheduler's worker thread and reuses
/// them across concurrent CLI, CTMP, and Studio requests instead of duplicating GPU VRAM.
#[derive(Debug)]
pub struct SharedModelHost {
    words: TranscriptionSession,
    live_words: Weak<TranscriptionOptions>,
    whisper_model_dir: Option<WhisperModelDir>,
    phone: Option<DaemonPhoneWorker>,
    residency: Arc<Mutex<ModelResidencySummary>>,
}

impl SharedModelHost {
    /// Create an empty model host backed by the shared residency snapshot.
    #[must_use]
    pub fn new(residency: Arc<Mutex<ModelResidencySummary>>) -> Self {
        Self {
            words: TranscriptionSession::default(),
            live_words: Weak::new(),
            whisper_model_dir: None,
            phone: None,
            residency,
        }
    }

    pub(crate) fn for_home(residency: Arc<Mutex<ModelResidencySummary>>, home: &AppHome) -> Self {
        Self {
            words: TranscriptionSession::for_home(home),
            ..Self::new(residency)
        }
    }

    pub(crate) fn reserve_owner(&mut self) -> Result<Option<Arc<std::fs::File>>> {
        self.words.slot.reserve()
    }

    fn compatible(&self, options: &TranscriptionOptions) -> Result<()> {
        if let Some(held) = self.live_words.upgrade() {
            eyre::ensure!(
                held.engine == options.engine
                    && held.model_dir == options.model_dir
                    && held.cuda == options.cuda
                    && held.max_decode_tokens == options.max_decode_tokens,
                "another live session is using {}. Stop that session before switching word models or devices.",
                held.engine.label()
            );
        }
        Ok(())
    }

    /// The last lease is released only after every producer and queued final
    /// result has drained. Holding one does not grant microphone access.
    pub(crate) fn reserve_words(
        &mut self,
        options: TranscriptionOptions,
    ) -> Result<Arc<TranscriptionOptions>> {
        self.compatible(&options)?;
        if let Some(active) = self.live_words.upgrade() {
            return Ok(active);
        }
        let lease = Arc::new(options);
        self.live_words = Arc::downgrade(&lease);
        Ok(lease)
    }

    #[cfg(feature = "tinyasr-cpu")]
    pub(crate) fn tiny_model(&self) -> Option<Arc<TinyModel>> {
        self.words.tiny_model()
    }

    fn update_words(&mut self) {
        self.whisper_model_dir = self.words.resident().and_then(|(engine, dir)| {
            (engine == SpeechEngine::Whisper).then(|| WhisperModelDir::from(dir.to_path_buf()))
        });
        self.publish_residency();
    }

    /// Eagerly warm up the shared word model with optional progress reporting.
    ///
    /// Returns immediately without reallocating VRAM when the matching model is already resident.
    ///
    /// # Errors
    ///
    /// Returns an error if model validation or CUDA initialization fails.
    pub fn warm_up_words(
        &mut self,
        options: &TranscriptionOptions,
        progress: Option<LoadProgressCallback>,
    ) -> Result<Duration> {
        self.compatible(options)?;
        let result = self.words.warm_up_with_progress(options, progress);
        self.update_words();
        result
    }

    /// Eagerly warm up the shared resident `PhoneticXeus` model with optional progress reporting.
    ///
    /// Returns immediately without reallocating VRAM when `model_dir` is already resident.
    ///
    /// # Errors
    ///
    /// Returns an error if loading the phone checkpoint fails.
    pub(crate) fn warm_up_phones(
        &mut self,
        model_dir: &PhoneModelDir,
        progress: Option<LoadProgressCallback>,
    ) -> Result<Duration> {
        if self
            .phone
            .as_ref()
            .is_some_and(|worker| &worker.model_dir == model_dir)
        {
            return Ok(Duration::ZERO);
        }
        self.phone = None;
        self.publish_residency();
        let started = Instant::now();
        let loaded = DaemonPhoneWorker::load_with_progress(model_dir, progress)?;
        let elapsed = started.elapsed();
        self.phone = Some(loaded);
        self.publish_residency();
        Ok(elapsed)
    }

    /// Transcribe or resume using the same shared word-model owner.
    ///
    /// # Errors
    ///
    /// Returns an error if model validation, audio decoding, or inference fails.
    pub fn transcribe_words(
        &mut self,
        store: &RecordingStore,
        recording_id: crate::domain::RecordingId,
        options: TranscriptionOptions,
        resume: bool,
        cancellation: &CancellationScope,
    ) -> Result<TranscriptionReport> {
        self.compatible(&options)?;
        let result = self.words.transcribe_job(
            store,
            recording_id,
            options,
            Some(cancellation),
            None,
            resume,
        );
        self.update_words();
        result
    }

    pub(crate) fn window_words(
        &mut self,
        options: &TranscriptionOptions,
        pcm: &[f32],
        scope: &CancellationScope,
    ) -> Result<crate::workflow::WindowWords> {
        self.compatible(options)?;
        let result = self.words.recognize_pcm(pcm, options, Some(scope));
        self.update_words();
        result
    }

    pub(crate) fn window_phones(
        &mut self,
        dir: &PhoneModelDir,
        pcm: Arc<[f32]>,
        scope: &CancellationScope,
    ) -> Result<Vec<PhoneChunk>> {
        scope.bail_if_cancelled()?;
        self.warm_up_phones(dir, None)?;
        self.phone
            .as_ref()
            .ok_or_else(|| eyre::eyre!("daemon phone worker unavailable"))?
            .recognize_pcm(pcm)
    }

    /// Recognize IPA phonemes using the shared resident `PhoneticXeus` model.
    ///
    /// # Errors
    ///
    /// Returns an error if the phone model cannot be loaded or inference fails.
    pub(crate) fn recognize_phones(
        &mut self,
        model_dir: &PhoneModelDir,
        wav_path: &Path,
        cancellation: &CancellationScope,
    ) -> Result<Vec<PhoneChunk>> {
        cancellation.bail_if_cancelled()?;
        let needs_load = self
            .phone
            .as_ref()
            .is_none_or(|worker| &worker.model_dir != model_dir);
        if needs_load {
            self.phone = None;
            self.publish_residency();
            let loaded = DaemonPhoneWorker::load(model_dir)?;
            self.phone = Some(loaded);
            self.publish_residency();
        }
        let worker = self
            .phone
            .as_ref()
            .ok_or_else(|| eyre::eyre!("daemon phone worker unavailable"))?;
        worker.recognize(wav_path)
    }

    /// Unload all resident Whisper and `PhoneticXeus` models, freeing RAM and VRAM.
    pub fn unload_models(&mut self) -> bool {
        if self.live_words.strong_count() > 0 {
            return false;
        }
        let had_any = self.words.resident().is_some()
            || self.whisper_model_dir.is_some()
            || self.phone.is_some();
        self.words.unload();
        self.whisper_model_dir = None;
        self.phone = None;
        self.publish_residency();
        had_any
    }

    #[cfg(test)]
    pub(crate) fn mark_whisper_loaded_for_test(&mut self, dir: WhisperModelDir) {
        self.whisper_model_dir = Some(dir);
        self.publish_residency();
    }

    fn publish_residency(&self) {
        if let Ok(mut guard) = self.residency.lock() {
            guard.tinyasr_model_dir = self.words.resident().and_then(|(engine, dir)| {
                (engine == SpeechEngine::Tinyasr).then(|| dir.display().to_string())
            });
            guard.tinyasr_loaded = guard.tinyasr_model_dir.is_some();
            guard.whisper_loaded = self.whisper_model_dir.is_some();
            guard.whisper_model_dir = self
                .whisper_model_dir
                .as_ref()
                .map(|dir| dir.display().to_string());
            guard.phone_loaded = self.phone.is_some();
            guard.phone_device_bytes = self
                .phone
                .as_ref()
                .map(|worker| worker.resident_device_bytes);
            guard.phone_model_dir = self
                .phone
                .as_ref()
                .map(|worker| worker.model_dir.display().to_string());
            guard.vad_loaded = guard.tinyasr_loaded
                || self
                    .whisper_model_dir
                    .as_ref()
                    .is_some_and(|dir| dir.join(SPEECH_MODEL_DIRECTORY).exists());
        }
    }
}
