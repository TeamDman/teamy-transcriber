use super::model_residency_summary::ModelResidencySummary;
use crate::native_whisper::speech::DIRECTORY as SPEECH_MODEL_DIRECTORY;
use crate::paths::PhoneModelDir;
use crate::paths::WhisperModelDir;
use crate::phone_runtime::PhoneChunk;
use crate::storage::RecordingStore;
use crate::workflow::TranscriptionOptions;
use crate::workflow::TranscriptionReport;
use crate::workflow::TranscriptionSession;
use eyre::Result;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::sync::mpsc::channel;
use std::thread::JoinHandle;
use teamy_cancellation::CancellationScope;
use teamy_whisper_native::CudaDeviceIndex;

enum DaemonPhoneRequest {
    Recognize {
        path: PathBuf,
        reply: Sender<Result<Vec<PhoneChunk>>>,
    },
    Shutdown,
}

/// Dedicated thread hosting the `!Send` CUDA `PhoneModel` inside the resident daemon.
struct DaemonPhoneWorker {
    model_dir: PhoneModelDir,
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
        let (ready_tx, ready_rx) = channel::<std::result::Result<(), String>>();
        let (requests, request_rx) = channel();
        let dir_clone = model_dir.clone();
        let join = std::thread::Builder::new()
            .name("daemon-phone-model".to_owned())
            .spawn(move || match dir_clone.load(CudaDeviceIndex::FIRST) {
                Ok(model) => {
                    if ready_tx.send(Ok(())).is_ok() {
                        serve_phone_requests(&model, &request_rx);
                    }
                }
                Err(error) => {
                    let _ = ready_tx.send(Err(format!("{error:#}")));
                }
            })
            .map_err(|error| eyre::eyre!("could not start daemon phone model thread: {error}"))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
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
    whisper: TranscriptionSession,
    whisper_model_dir: Option<WhisperModelDir>,
    phone: Option<DaemonPhoneWorker>,
    residency: Arc<Mutex<ModelResidencySummary>>,
}

impl SharedModelHost {
    /// Create an empty model host backed by the shared residency snapshot.
    #[must_use]
    pub fn new(residency: Arc<Mutex<ModelResidencySummary>>) -> Self {
        Self {
            whisper: TranscriptionSession::default(),
            whisper_model_dir: None,
            phone: None,
            residency,
        }
    }

    /// Transcribe a recording using the shared resident Whisper model.
    ///
    /// # Errors
    ///
    /// Returns an error if model validation, audio decoding, or inference fails.
    pub fn transcribe_whisper(
        &mut self,
        store: &RecordingStore,
        recording_id: crate::domain::RecordingId,
        options: TranscriptionOptions,
        resume: bool,
        cancellation: &CancellationScope,
    ) -> Result<TranscriptionReport> {
        let dir = WhisperModelDir::from(options.model_dir.clone());
        let result = if resume {
            crate::workflow::resume_recording(store, recording_id, options, Some(cancellation))
        } else {
            self.whisper
                .transcribe(store, recording_id, options, Some(cancellation), None)
        };
        if result.is_ok() {
            self.whisper_model_dir = Some(dir);
            self.publish_residency();
        }
        result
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
        let had_any = self.whisper_model_dir.is_some() || self.phone.is_some();
        self.whisper = TranscriptionSession::default();
        self.whisper_model_dir = None;
        self.phone = None;
        self.publish_residency();
        had_any
    }

    fn publish_residency(&self) {
        if let Ok(mut guard) = self.residency.lock() {
            guard.whisper_loaded = self.whisper_model_dir.is_some();
            guard.whisper_model_dir = self
                .whisper_model_dir
                .as_ref()
                .map(|dir| dir.display().to_string());
            guard.phone_loaded = self.phone.is_some();
            guard.phone_model_dir = self
                .phone
                .as_ref()
                .map(|worker| worker.model_dir.display().to_string());
            guard.vad_loaded = self
                .whisper_model_dir
                .as_ref()
                .is_some_and(|dir| dir.join(SPEECH_MODEL_DIRECTORY).exists());
        }
    }
}
