//! Persist bounded audio windows, transcribe concurrently, and drain on capture stop.
use crate::capture::LiveAudioSource;
use crate::capture::live as live_capture;
use crate::daemon::BacklogJobKind;
use crate::daemon::InferencePriority;
use crate::daemon::LiveWordLease;
use crate::daemon::PriorityInferenceScheduler;
use crate::daemon::SharedModelHost;
use crate::daemon::WindowClient;
use crate::domain::AppState;
use crate::domain::AssetKind;
use crate::domain::Command;
use crate::domain::RecordingId;
use crate::domain::SourceAsset;
use crate::media::AudioProfile;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::native_whisper::cuda::LoadProgressCallback;
use crate::paths::PhoneModelDir;
#[cfg(test)]
use crate::paths::PhoneModelDirSelection;
use crate::paths::WhisperModelDir;
use crate::phone_runtime::PhoneChunk;
use crate::speech::SpeechEngine;
#[cfg(feature = "tinyasr-cpu")]
use crate::speech::tiny::load_vad;
use crate::storage::RecordingStore;
use crate::transcript::TranscriptSpeaker;
use crate::workflow::TranscriptionOptions;
use crate::workflow::TranscriptionSession;
use crate::workflow::prepare_recording;
use chrono::DateTime;
use chrono::TimeDelta;
use chrono::Utc;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use std::collections::VecDeque;
use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::sync::mpsc::TryRecvError;
use std::sync::mpsc::channel;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationScope;
use teamy_cancellation::CancellationToken;
use teamy_whisper_native::CudaDeviceIndex;

mod capture_input;
pub(crate) mod endpoint;
mod playback_control;
mod saved_window;
mod studio_transcript_event;
mod studio_transcript_file;
mod studio_transcript_paths;
#[cfg(all(test, feature = "tinyasr-cpu"))]
mod synthetic_cpu;
pub mod telemetry;
mod transcript_file;
mod transcript_output;
mod transcript_rotate_signal;
mod transcript_stream;
mod transcript_text;
mod transcription_options;

pub(crate) use capture_input::CaptureInput;
pub(crate) use playback_control::PlaybackControl;
pub(crate) use playback_control::PlaybackSelection;
use saved_window::SavedWindow;
pub use studio_transcript_event::StudioTranscriptEvent;
pub(crate) use studio_transcript_file::StudioTranscriptFile;
#[cfg(feature = "dot")]
pub(crate) use studio_transcript_file::append_studio_transcript_event;
pub(crate) use studio_transcript_file::write_plain_utterance;
pub use studio_transcript_paths::StudioTranscriptPaths;
pub use telemetry::LiveTelemetryEvent;
pub use telemetry::LiveTelemetrySink;
pub use telemetry::ModelComponent;
pub use telemetry::ModelLoadProgress;
pub use telemetry::ModelLoadStage;
pub use telemetry::SharedVadLevel;
pub(crate) use transcript_file::TranscriptFile;
use transcript_output::TranscriptOutput;
pub use transcript_rotate_signal::TranscriptRotateSignal;
pub(crate) use transcript_stream::TranscriptStream;
use transcript_text::TranscriptText;
pub(crate) use transcription_options::LiveTranscriptionOptions;
pub use transcription_options::SpeechFlushSignal;

#[derive(Clone, Copy)]
enum EmitKind {
    Words,
    Phonemes,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Recognition {
    Words,
    Phonemes(PhoneModelDir),
    WordsAndPhonemes(PhoneModelDir),
    /// Capture and stream levels/WAV windows without loading Whisper or phone models.
    MonitorOnly,
}

impl Recognition {
    pub(crate) fn includes_words(&self) -> bool {
        matches!(self, Self::Words | Self::WordsAndPhonemes(_))
    }

    pub(crate) fn includes_phonemes(&self) -> bool {
        self.phone_model_dir().is_some()
    }

    pub(crate) const fn is_monitor_only(&self) -> bool {
        matches!(self, Self::MonitorOnly)
    }

    pub(crate) fn phone_model_dir(&self) -> Option<&PhoneModelDir> {
        match self {
            Self::Words | Self::MonitorOnly => None,
            Self::Phonemes(path) | Self::WordsAndPhonemes(path) => Some(path),
        }
    }
}

/// Queue depth observed by the consumer when a saved window is dequeued.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct QueueSnapshot {
    pub(crate) queued_windows: usize,
    pub(crate) unprocessed_secs: f32,
    pub(crate) draining: Option<DrainProgress>,
}

/// Position of a window inside the post-cancellation drain.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DrainProgress {
    pub(crate) index: usize,
    pub(crate) total: usize,
}

#[expect(
    clippy::too_many_arguments,
    reason = "capture routing and the optional remote inference client are explicit"
)]
pub(crate) fn transcribe(
    store: &RecordingStore,
    model_dir: &WhisperModelDir,
    recognition: &Recognition,
    options: &LiveTranscriptionOptions,
    cancellation: &CancellationScope,
    captures: Vec<CaptureInput<'_>>,
    output: &mut (dyn Write + Send),
    remote: Option<WindowClient>,
) -> Result<()> {
    run_live_session_inner(
        store,
        model_dir,
        recognition,
        options,
        cancellation,
        captures,
        output,
        None,
        None,
        remote,
    )
}

struct LoadedModels {
    session: TranscriptionSession,
    phone_model: Option<PhoneModelWorker>,
}

enum LiveConsumerBackend {
    Local(LoadedModels),
    Remote(WindowClient),
    Shared(Arc<PriorityInferenceScheduler<SharedModelHost>>),
}

/// Key identifying the models a live session needs.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ModelCacheKey {
    engine: SpeechEngine,
    model_dir: WhisperModelDir,
    recognition: Recognition,
    cuda: CudaWhisperOptions,
}

struct CachedModels {
    key: ModelCacheKey,
    models: LoadedModels,
    detector: Option<endpoint::Detector>,
}

/// Thread-safe residency cache for loaded live models.
///
/// The cache is shared between the studio UI thread and the live-session worker.
/// Models are checked out for one capture session and returned when it stops, so
/// the microphone can close while Whisper, `PhoneticXeus`, and Silero stay warm.
#[derive(Default)]
pub struct LiveModelCache {
    home: Option<crate::paths::AppHome>,
    inner: Mutex<Option<CachedModels>>,
}

impl std::fmt::Debug for LiveModelCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveModelCache")
            .field("loaded", &self.is_loaded())
            .finish()
    }
}

impl LiveModelCache {
    /// Create an empty model cache.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            home: None,
            inner: Mutex::new(None),
        }
    }

    pub(crate) fn for_home(home: &crate::paths::AppHome) -> Self {
        Self {
            home: Some(home.clone()),
            ..Self::new()
        }
    }

    /// Whether any models are currently resident.
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.inner.lock().is_ok_and(|cached| cached.is_some())
    }

    /// Drop resident models, freeing RAM and VRAM.
    ///
    /// Returns `true` when models were actually dropped.
    #[must_use]
    pub fn unload(&self) -> bool {
        let Ok(mut cached) = self.inner.lock() else {
            return false;
        };
        let taken = cached.take();
        drop(cached);
        taken.is_some()
    }

    fn take_matching(
        &self,
        key: &ModelCacheKey,
    ) -> Option<(LoadedModels, Option<endpoint::Detector>)> {
        let Ok(mut cached) = self.inner.lock() else {
            return None;
        };
        if cached.as_ref().is_some_and(|entry| &entry.key == key) {
            return cached.take().map(|entry| (entry.models, entry.detector));
        }
        let stale = cached.take();
        drop(cached);
        drop(stale);
        None
    }

    fn store(
        &self,
        key: ModelCacheKey,
        models: LoadedModels,
        detector: Option<endpoint::Detector>,
    ) {
        let Ok(mut cached) = self.inner.lock() else {
            return;
        };
        let previous = cached.replace(CachedModels {
            key,
            models,
            detector,
        });
        drop(cached);
        drop(previous);
    }

    #[cfg(test)]
    pub(crate) fn load_for_test(&self) {
        self.store(
            ModelCacheKey {
                engine: SpeechEngine::Whisper,
                model_dir: WhisperModelDir::from(PathBuf::from("test-whisper")),
                recognition: Recognition::Words,
                cuda: CudaWhisperOptions::default(),
            },
            LoadedModels {
                session: TranscriptionSession::default(),
                phone_model: None,
            },
            None,
        );
    }
}

enum PhoneWorkerRequest {
    Recognize {
        path: PathBuf,
        reply: Sender<Result<Vec<PhoneChunk>>>,
    },
    Shutdown,
}

/// Owns the thread-confined `PhoneModel` while exposing a `Send` handle.
///
/// `PhoneModel` holds CUDA buffers backed by `Rc`, so it cannot move between
/// threads. The model is loaded and used on one dedicated thread; the cache and
/// live session only hold this handle.
struct PhoneModelWorker {
    requests: Sender<PhoneWorkerRequest>,
    join: Option<JoinHandle<()>>,
}

impl PhoneModelWorker {
    fn load(model_dir: &PhoneModelDir, telemetry: Option<&LiveTelemetrySink>) -> Result<Self> {
        let (ready_sender, ready_receiver) = channel();
        let (requests, request_receiver) = channel();
        let model_dir = model_dir.clone();
        let telemetry = telemetry.cloned();
        let join = std::thread::Builder::new()
            .name("studio-phone-model".to_owned())
            .spawn(
                move || match load_phone_model(Some(&model_dir), telemetry.as_ref()) {
                    Ok(Some(model)) => {
                        if ready_sender.send(Ok(())).is_ok() {
                            serve_phone_model(&model, &request_receiver);
                        }
                    }
                    Ok(None) => {
                        let _ = ready_sender.send(Ok(()));
                    }
                    Err(error) => {
                        let _ = ready_sender.send(Err(format!("{error:#}")));
                    }
                },
            )
            .map_err(|error| eyre::eyre!("could not start phone model thread: {error}"))?;
        match ready_receiver.recv() {
            Ok(Ok(())) => Ok(Self {
                requests,
                join: Some(join),
            }),
            Ok(Err(message)) => {
                let _ = join.join();
                Err(eyre::eyre!("{message}"))
            }
            Err(_) => {
                let _ = join.join();
                Err(eyre::eyre!("phone model thread stopped before loading"))
            }
        }
    }

    fn recognize(&self, path: &Path) -> Result<Vec<PhoneChunk>> {
        let (reply, response) = channel();
        self.requests
            .send(PhoneWorkerRequest::Recognize {
                path: path.to_path_buf(),
                reply,
            })
            .map_err(|_error| eyre::eyre!("phone model thread stopped"))?;
        response
            .recv()
            .map_err(|_error| eyre::eyre!("phone model thread stopped"))?
    }
}

impl Drop for PhoneModelWorker {
    fn drop(&mut self) {
        let _ = self.requests.send(PhoneWorkerRequest::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn serve_phone_model(
    model: &teamy_whisper_native::phones::PhoneModel,
    requests: &Receiver<PhoneWorkerRequest>,
) {
    for request in requests {
        match request {
            PhoneWorkerRequest::Recognize { path, reply } => {
                let _ = reply.send(crate::phone_runtime::recognize_wav(model, &path, None));
            }
            PhoneWorkerRequest::Shutdown => break,
        }
    }
}

/// Run a live capture/transcription session with optional telemetry.
///
/// Audio capture starts immediately while Silero VAD, Whisper, and `PhoneticXeus`
/// load asynchronously in parallel. Speech captured before models finish loading
/// is buffered in the session queue and transcribed automatically once ready.
///
/// This is the entry point used by the `egui` front end through
/// [`LiveTranscriptionOptions::telemetry`].
///
/// # Errors
///
/// Returns an error when capture, model loading, transcription, or output fails.
pub fn run_live_session(
    store: &RecordingStore,
    model_dir: &WhisperModelDir,
    recognition: &Recognition,
    options: &LiveTranscriptionOptions,
    cancellation: &CancellationScope,
    captures: Vec<CaptureInput<'_>>,
    output: &mut (dyn Write + Send),
) -> Result<()> {
    run_live_session_with_cache(
        store,
        model_dir,
        recognition,
        options,
        cancellation,
        captures,
        output,
        None,
    )
}

/// Run a live capture session backed by the daemon's shared GPU model scheduler.
///
/// Whisper and `PhoneticXeus` inference execute directly on the daemon's single
/// [`SharedModelHost`] at [`InferencePriority::Live`], eliminating duplicate GPU VRAM
/// allocations across Studio, CLI, and CTMP callers. Never populates [`LiveModelCache`].
///
/// # Errors
///
/// Returns an error when capture, model warm-up, transcription, or output fails.
#[expect(
    clippy::too_many_arguments,
    reason = "live session coordinates store, model dir, recognition mode, options, cancellation, captures, output sink, and shared scheduler"
)]
pub fn run_live_session_with_shared_scheduler(
    store: &RecordingStore,
    model_dir: &WhisperModelDir,
    recognition: &Recognition,
    options: &LiveTranscriptionOptions,
    cancellation: &CancellationScope,
    captures: Vec<CaptureInput<'_>>,
    output: &mut (dyn Write + Send),
    shared_scheduler: &Arc<PriorityInferenceScheduler<SharedModelHost>>,
) -> Result<()> {
    run_live_session_inner(
        store,
        model_dir,
        recognition,
        options,
        cancellation,
        captures,
        output,
        None,
        Some(shared_scheduler),
        None,
    )
}

/// Run a live capture session, reusing models from `model_cache` when they match.
///
/// # Errors
///
/// Returns an error when capture, model loading, transcription, or output fails.
#[expect(
    clippy::too_many_arguments,
    reason = "the live session keeps model, capture, output routing, and cache handoff explicit"
)]
pub fn run_live_session_with_cache(
    store: &RecordingStore,
    model_dir: &WhisperModelDir,
    recognition: &Recognition,
    options: &LiveTranscriptionOptions,
    cancellation: &CancellationScope,
    captures: Vec<CaptureInput<'_>>,
    output: &mut (dyn Write + Send),
    model_cache: Option<&LiveModelCache>,
) -> Result<()> {
    run_live_session_inner(
        store,
        model_dir,
        recognition,
        options,
        cancellation,
        captures,
        output,
        model_cache,
        None,
        None,
    )
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "the live session keeps parallel model loading, capture, output routing, backend handoff, and telemetry ordering visible in one place"
)]
fn run_live_session_inner(
    store: &RecordingStore,
    model_dir: &WhisperModelDir,
    recognition: &Recognition,
    options: &LiveTranscriptionOptions,
    cancellation: &CancellationScope,
    captures: Vec<CaptureInput<'_>>,
    output: &mut (dyn Write + Send),
    model_cache: Option<&LiveModelCache>,
    shared_scheduler: Option<&Arc<PriorityInferenceScheduler<SharedModelHost>>>,
    mut remote: Option<WindowClient>,
) -> Result<()> {
    // A separate Studio may use an existing host. Only regular recordings
    // enter this path. A private store is never mapped to the regular one.
    if shared_scheduler.is_none()
        && remote.is_none()
        && let Some(cache) = model_cache
        && let Some(home) = &cache.home
        && home.as_ref() == store.root()
        && WindowClient::registered(home, recognition)?
    {
        // A previous private session can leave a local model (and its
        // word-model lock) in this cache. Release it before asking the host.
        let _ = cache.unload();
        remote = WindowClient::connect(
            home,
            None,
            options.engine,
            model_dir,
            recognition,
            options.cuda,
            cancellation,
        )?;
    }
    let model_cache = if shared_scheduler.is_some() || remote.is_some() {
        None
    } else {
        model_cache
    };
    let telemetry = options.telemetry.as_ref();
    let playback_control = captures
        .iter()
        .find_map(|capture| capture.playback_control.as_ref().map(Arc::clone));
    let static_multi_source = captures
        .iter()
        .filter(|capture| capture.playback_control.is_none())
        .count()
        > 1;
    let persist_windows = !recognition.is_monitor_only() || options.keep_recording;
    // Claim the shared word slot before creating a transcript or opening a
    // device. The guard stays alive until all queued audio is finalized.
    let live_words =
        if let Some(scheduler) = shared_scheduler.filter(|_| recognition.includes_words()) {
            let token = CancellationToken::new();
            let signal = token.clone();
            let _listener = cancellation.register_listener(move |_| {
                signal.request_cancel("Studio start cancelled");
            });
            Some(LiveWordLease::acquire(
                scheduler,
                options.word_options(model_dir),
                token,
            )?)
        } else {
            None
        };
    cancellation.bail_if_cancelled()?;
    let cache_key = ModelCacheKey {
        engine: options.engine,
        model_dir: model_dir.clone(),
        recognition: recognition.clone(),
        cuda: options.cuda,
    };
    let cached = model_cache.and_then(|cache| cache.take_matching(&cache_key));
    // A separate Studio process and playback-only/direct CLI sessions
    // cannot borrow the embedded scheduler. Claim the same app-home slot
    // before creating a transcript or starting any capture thread.
    let mut pending = if shared_scheduler.is_none()
        && remote.is_none()
        && cached.is_none()
        && recognition.includes_words()
    {
        let home = model_cache
            .and_then(|cache| cache.home.clone())
            .unwrap_or_else(|| crate::paths::AppHome(store.root().to_path_buf()));
        let mut local = TranscriptionSession::for_home(&home);
        local.slot.retain()?;
        Some(local)
    } else {
        None
    };
    let mut load_local = || {
        let session = if recognition.includes_words() {
            pending
                .take()
                .ok_or_else(|| eyre::eyre!("word engine not reserved"))?
        } else {
            TranscriptionSession::default()
        };
        load_recognition_models(session, model_dir, recognition, options, telemetry)
    };
    let mut transcript_file = options
        .transcript_file
        .as_deref()
        .map(TranscriptFile::create)
        .transpose()?;
    let mut studio_transcript_file = options
        .studio_transcript_dir
        .as_ref()
        .map(|(dir, labels)| StudioTranscriptFile::create_in_dir(dir, Utc::now(), labels.clone()))
        .transpose()?;
    let (phoneme_stream, word_stream) =
        if recognition.includes_words() && recognition.includes_phonemes() {
            (TranscriptStream::Phonemes, TranscriptStream::Words)
        } else {
            (TranscriptStream::Unnumbered, TranscriptStream::Unnumbered)
        };
    let cache_hit = cached.is_some();
    let (cached_models, mut base_detector) = match cached {
        Some((models, detector)) => (Some(models), detector),
        None => (None, None),
    };
    if let Some(models) = &cached_models {
        if recognition.includes_words() {
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage {
                    component: ModelComponent::Whisper,
                    stage: ModelLoadStage::Ready { elapsed_ms: 0 },
                },
            );
        }
        if models.phone_model.is_some() {
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage {
                    component: ModelComponent::Phone,
                    stage: ModelLoadStage::Ready { elapsed_ms: 0 },
                },
            );
        }
    }
    #[cfg(feature = "tinyasr-cpu")]
    let cached_models = if remote.is_some()
        && recognition.includes_words()
        && options.engine == SpeechEngine::Tinyasr
    {
        // Keep PCM local. A remote stream only returns final results.
        let vad = load_vad(model_dir)?;
        base_detector = Some(endpoint::Detector::remote_vad(Arc::new(vad)));
        telemetry::emit(telemetry, LiveTelemetryEvent::RemoteFinals);
        None
    } else if recognition.includes_words() && options.engine == SpeechEngine::Tinyasr {
        let (models, model) = if let Some(guard) = &live_words {
            (None, guard.tiny.as_ref().map(Arc::clone))
        } else {
            let models = match cached_models {
                Some(models) => models,
                None => load_local()?,
            };
            let model = models.session.tiny_model();
            (Some(models), model)
        };
        base_detector = Some(endpoint::Detector::tiny(
            model.ok_or_else(|| eyre::eyre!("TinyASR was not initialized"))?,
        ));
        models
    } else {
        cached_models
    };
    if let Some(file) = &studio_transcript_file {
        telemetry::emit(
            telemetry,
            LiveTelemetryEvent::StudioTranscriptOpened {
                plain_path: file.paths().plain.clone(),
                detailed_path: file.paths().detailed.clone(),
            },
        );
    }
    let capture_count = captures.len();
    let mut returned_models = None;
    let mut loaded_detector = None;
    // Capture starts immediately while models load concurrently; cancellation
    // stops capture while recognition drains saved windows.
    let result = TranscriptOutput::run(output, options.inactivity, cancellation, |output| {
        std::thread::scope(|vad_scope| {
            let (detector_states, detector_loader) = if cache_hit || base_detector.is_some() {
                if let Some(detector) = &base_detector {
                    telemetry::emit(
                        telemetry,
                        LiveTelemetryEvent::ModelStage {
                            component: ModelComponent::Vad,
                            stage: ModelLoadStage::Ready { elapsed_ms: 0 },
                        },
                    );
                    (
                        (0..capture_count)
                            .map(|_|{
                               let stream=detector.new_stream();
                               #[cfg(feature="tinyasr-cpu")]
                               let stream={
                                   let mut stream=stream;
                                   if telemetry.is_some() && recognition.includes_words(){stream.enable_preview()?;}
                                   stream
                               };
                               Ok(DetectorState::Ready(Some(Box::new(stream))))
                            })
                            .collect::<Result<Vec<_>>>()?,
                        None,
                    )
                } else {
                    telemetry::emit(
                        telemetry,
                        LiveTelemetryEvent::ModelStage {
                            component: ModelComponent::Vad,
                            stage: ModelLoadStage::Idle,
                        },
                    );
                    ((0..capture_count).map(|_| DetectorState::Ready(None)).collect(), None)
                }
            } else {
                let (states, receiver) =
                    spawn_vad_loader(vad_scope, capture_count, model_dir, telemetry);
                (states, Some(receiver))
            };
            let pipeline_result = pipeline_with_setup(
                store,
                options,
                detector_states,
                persist_windows,
                cancellation,
                captures,
                || {
                    if let Some(client) = remote {
                        return Ok(LiveConsumerBackend::Remote(client));
                    }
                    if let Some(scheduler) = shared_scheduler {
                        warm_up_shared_models(scheduler, model_dir, recognition, options, telemetry)?;
                        return Ok(LiveConsumerBackend::Shared(Arc::clone(scheduler)));
                    }
                    cached_models
                        .map_or_else(&mut load_local, Ok)
                        .map(LiveConsumerBackend::Local)
                },
                |backend, window, queue| {
                let id = window.id;
                let source = window.source;
                let started_at = window.started_at;
                let duration_ms = window.duration_ms;
                let peak_dbfs = window.peak_dbfs;
                let wav_path = window.wav_path.clone();
                let show_source = static_multi_source
                    || matches!(source, LiveAudioSource::Playback)
                    || playback_control
                        .as_ref()
                        .is_some_and(|control| control.is_enabled());
                let speaker = show_source.then(|| TranscriptSpeaker::from(source));
                let mut words = Vec::new();
                let mut phonemes = Vec::new();
                let mut emit = |kind: EmitKind, stream: TranscriptStream, text: &str, elapsed: TimeDelta| -> Result<()> {
                    if show_source && text.trim().is_empty() {
                        return Ok(());
                    }
                    if !text.trim().is_empty() {
                        match kind {
                            EmitKind::Words => words.push((elapsed, text.to_owned())),
                            EmitKind::Phonemes => phonemes.push((elapsed, text.to_owned())),
                        }
                    }
                    if speaker.is_some() || transcript_file.is_some() {
                        let started_at = started_at
                            .checked_add_signed(elapsed)
                            .ok_or_else(|| eyre::eyre!("transcript timestamp exceeds the supported range"))?;
                        if let Some(file) = &mut transcript_file {
                            file.write_entry(started_at, speaker, stream, text)?;
                        }
                        if let Some(speaker) = speaker {
                            output.write_sourced_line(started_at, speaker, stream, TranscriptText::new(text))?;
                            return Ok(());
                        }
                    }
                    output.write_line(stream, TranscriptText::new(text))?;
                    Ok(())
                };
                telemetry::emit(
                    telemetry,
                    LiveTelemetryEvent::WindowTranscribing {
                        recording_id: id,
                        source,
                        queued_windows: queue.queued_windows,
                        unprocessed_secs: queue.unprocessed_secs,
                    },
                );
                let mut phones_ms = None;
                let mut whisper_ms = None;
                let run = (|| -> Result<()> {
                    if !recognition.is_monitor_only() {
                        let audio = prepare_recording(store, id)?;
                        if let Some(phone_dir) = recognition.phone_model_dir() {
                            let chunks = run_phone_recognition_on_backend(
                                backend,
                                phone_dir,
                                &audio.normalized_path,
                                id,
                                telemetry,
                                &mut phones_ms,
                            )?;
                            if let Some(chunks) = chunks {
                                std::fs::write(
                                    store.recording_dir(id).join("phones.json"),
                                    facet_json::to_string_pretty(&chunks)?,
                                )?;
                                for chunk in chunks {
                                    if !chunk.ipa.is_empty() {
                                        emit(
                                            EmitKind::Phonemes,
                                            phoneme_stream,
                                            &chunk.ipa,
                                            TimeDelta::milliseconds(i64::try_from(chunk.start_ms)?),
                                        )?;
                                    }
                                }
                            }
                        }
                        if recognition.includes_words() {
                            let report = run_word_transcription_on_backend(
                                backend,
                                store,
                                id,
                                model_dir,
                                options,
                                telemetry,
                                &mut whisper_ms,
                            )?;
                            for (start_us, text) in report {
                                let text = text.trim();
                                if options.inactivity.is_none() || !text.is_empty() {
                                    emit(
                                        EmitKind::Words,
                                        word_stream,
                                        text,
                                        TimeDelta::microseconds(i64::try_from(
                                            start_us,
                                        )?),
                                    )?;
                                }
                            }
                        }
                    }
                    output.finish_chunk();
                    Ok(())
                })();
                drop(emit);
                let window_end = i64::try_from(duration_ms)
                    .ok()
                    .and_then(|ms| started_at.checked_add_signed(TimeDelta::milliseconds(ms)))
                    .unwrap_or(started_at);
                let rotation = if let (Some((dir, labels)), Some(rotate_signal)) = (
                    options.studio_transcript_dir.as_ref(),
                    options.rotate_signal.as_ref(),
                ) && rotate_signal.take_if_due(window_end).is_some()
                {
                    match StudioTranscriptFile::create_in_dir(dir, started_at, labels.clone()) {
                        Ok(rotated) => {
                            let paths = rotated.paths().clone();
                            if let Some(previous) = studio_transcript_file.replace(rotated) {
                                previous.finish_or_warn();
                            }
                            telemetry::emit(
                                telemetry,
                                LiveTelemetryEvent::StudioTranscriptOpened {
                                    plain_path: paths.plain,
                                    detailed_path: paths.detailed,
                                },
                            );
                            Ok(())
                        }
                        Err(error) => Err(error),
                    }
                } else {
                    Ok(())
                };
                let allocated_seq = (!words.is_empty() || !phonemes.is_empty())
                    .then(|| {
                        options
                            .utterance_sequence
                            .as_ref()
                            .map(|counter| counter.fetch_add(1, Ordering::Relaxed))
                    })
                    .flatten();
                let mut written_seq = allocated_seq;
                let journal = rotation.and_then(|()| {
                    studio_transcript_file
                        .as_mut()
                        .map(|file| {
                            file.write_chunk(
                                started_at,
                                duration_ms,
                                speaker,
                                phonemes.iter().map(|(_, text)| text),
                                words.iter().map(|(_, text)| text),
                                allocated_seq,
                            )
                        })
                        .transpose()
                        .map(|assigned| {
                            if let Some(Some(seq)) = assigned {
                                written_seq = Some(seq);
                            }
                        })
                });
                let run = run.and(journal);
                match &run {
                    Ok(()) => {
                        let words_count = words.len();
                        telemetry::emit(
                            telemetry,
                            LiveTelemetryEvent::WindowTranscribed {
                                recording_id: id,
                                utterance_seq: written_seq,
                                source,
                                started_at,
                                duration_ms,
                                phones_ms,
                                whisper_ms,
                                words,
                                phonemes,
                                wav_path,
                                retained: options.keep_recording,
                                queued_windows: queue.queued_windows,
                                unprocessed_secs: queue.unprocessed_secs,
                            },
                        );
                        tracing::debug!(
                            source = source.name(),
                            recording_id = %id,
                            duration_ms,
                            peak_dbfs = %format!("{peak_dbfs:.1}"),
                            phones_ms = ?phones_ms,
                            whisper_ms = ?whisper_ms,
                            words_count,
                            unprocessed_secs = %format!("{:.1}", queue.unprocessed_secs),
                            queued_windows = queue.queued_windows,
                            "Transcribed live audio window"
                        );
                        if let Some(drain) = queue.draining {
                            tracing::debug!(
                                window_index = drain.index,
                                window_count = drain.total,
                                window_duration_ms = duration_ms,
                                phones_ms = ?phones_ms,
                                whisper_ms = ?whisper_ms,
                                peak_dbfs = %format!("{peak_dbfs:.1}"),
                                "Draining window {}/{}...",
                                drain.index,
                                drain.total
                            );
                        }
                    }
                    Err(error) => {
                        telemetry::emit(
                            telemetry,
                            LiveTelemetryEvent::WindowFailed {
                                recording_id: id,
                                source,
                                error: format!("{error:#}"),
                                wav_path,
                            },
                        );
                    }
                }
                run.wrap_err_with(|| match recognition {
                    Recognition::Words => recovery(id),
                    Recognition::Phonemes(_) => format!("Phone recording {id} retained. Retry with teamy-transcriber phones <saved-source-wav> --model-dir <phone-model-folder>."),
                    Recognition::WordsAndPhonemes(_) => format!("{} To retry phones, use teamy-transcriber phones <saved-source-wav> --model-dir <phone-model-folder>.", recovery(id)),
                    Recognition::MonitorOnly => format!("Monitor-only recording {id} was retained."),
                })
            },
                |backend| {
                    if let LiveConsumerBackend::Local(models) = backend {
                        returned_models = Some(models);
                    }
                },
            );
            if model_cache.is_some() && !cache_hit {
                loaded_detector =
                    detector_loader.and_then(|receiver| receiver.recv().ok().flatten());
            }
            pipeline_result
        })
        .wrap_err("live transcription stopped; failed or unprocessed windows remain available through recording list")
    });
    if let (Some(cache), Some(models)) = (model_cache, returned_models) {
        let detector = if cache_hit || base_detector.is_some() {
            base_detector.take()
        } else {
            loaded_detector
        };
        cache.store(cache_key, models, detector);
    }
    if result.is_ok()
        && let Some(journal) = studio_transcript_file
    {
        journal.finish_or_warn();
    }
    drop(live_words);
    telemetry::emit(telemetry, LiveTelemetryEvent::SessionStopped);
    result
}

impl LiveTranscriptionOptions {
    fn word_options(&self, model_dir: &WhisperModelDir) -> TranscriptionOptions {
        TranscriptionOptions {
            engine: self.engine,
            cuda: self.cuda,
            model_dir: model_dir.to_path_buf(),
            max_decode_tokens: 448,
            chunk_duration_us: None,
            profile: AudioProfile::Original,
        }
    }
}

fn warm_up_shared_models(
    scheduler: &Arc<PriorityInferenceScheduler<SharedModelHost>>,
    model_dir: &WhisperModelDir,
    recognition: &Recognition,
    options: &LiveTranscriptionOptions,
    telemetry: Option<&LiveTelemetrySink>,
) -> Result<()> {
    if recognition.is_monitor_only() {
        return Ok(());
    }
    if let Some(phone_dir) = recognition.phone_model_dir().cloned() {
        run_shared_model_warmup(
            scheduler,
            ModelComponent::Phone,
            "Studio phone warm-up",
            telemetry,
            move |model_host, progress| model_host.warm_up_phones(&phone_dir, progress),
        )?;
    }
    if recognition.includes_words() {
        let word_options = options.word_options(model_dir);
        run_shared_model_warmup(
            scheduler,
            ModelComponent::Whisper,
            "Studio word engine warm-up",
            telemetry,
            move |model_host, progress| model_host.warm_up_words(&word_options, progress),
        )?;
    }
    Ok(())
}

fn run_shared_model_warmup<F>(
    scheduler: &Arc<PriorityInferenceScheduler<SharedModelHost>>,
    component: ModelComponent,
    label: &'static str,
    telemetry: Option<&LiveTelemetrySink>,
    warm_up: F,
) -> Result<()>
where
    F: FnOnce(&mut SharedModelHost, Option<LoadProgressCallback>) -> Result<Duration>
        + Send
        + 'static,
{
    telemetry::emit(
        telemetry,
        LiveTelemetryEvent::ModelStage {
            component,
            stage: ModelLoadStage::Loading(ModelLoadProgress::from_fraction(0.0, "starting")),
        },
    );
    let progress = telemetry.cloned().map(|sink| {
        Arc::new(move |step: teamy_whisper_native::LoadProgress| {
            LiveTelemetryEvent::ModelStage {
                component,
                stage: ModelLoadStage::Loading(ModelLoadProgress::from_fraction(
                    step.fraction,
                    step.stage,
                )),
            }
            .send(Some(&sink));
        }) as LoadProgressCallback
    });
    let (_job_id, reply_rx) = scheduler.submit(
        InferencePriority::Live,
        BacklogJobKind::LiveUtterance,
        label,
        CancellationToken::new(),
        move |model_host, _scope| warm_up(model_host, progress),
    )?;
    match reply_rx
        .recv()
        .map_err(|_disconnected| eyre::eyre!("daemon inference scheduler stopped"))?
    {
        Ok(elapsed) => {
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage {
                    component,
                    stage: ModelLoadStage::Ready {
                        elapsed_ms: elapsed_millis(elapsed),
                    },
                },
            );
            Ok(())
        }
        Err(error) => {
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage {
                    component,
                    stage: ModelLoadStage::Failed(format!("{error:#}")),
                },
            );
            Err(error)
        }
    }
}

fn run_phone_recognition_on_backend(
    backend: &LiveConsumerBackend,
    phone_dir: &PhoneModelDir,
    normalized_path: &Path,
    id: RecordingId,
    telemetry: Option<&LiveTelemetrySink>,
    phones_ms: &mut Option<u64>,
) -> Result<Option<Vec<PhoneChunk>>> {
    let started = Instant::now();
    let chunks = match backend {
        LiveConsumerBackend::Remote(client) => client.phones(id)?,
        LiveConsumerBackend::Local(models) => {
            let Some(model) = &models.phone_model else {
                return Ok(None);
            };
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage {
                    component: ModelComponent::Phone,
                    stage: ModelLoadStage::Transcribing { recording_id: id },
                },
            );
            model.recognize(normalized_path)?
        }
        LiveConsumerBackend::Shared(scheduler) => {
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage {
                    component: ModelComponent::Phone,
                    stage: ModelLoadStage::Transcribing { recording_id: id },
                },
            );
            let phone_dir_owned = phone_dir.clone();
            let wav_path_owned = normalized_path.to_path_buf();
            let (_job_id, reply_rx) = scheduler.submit(
                InferencePriority::Live,
                BacklogJobKind::LiveUtterance,
                "Studio live (phones)",
                CancellationToken::new(),
                move |model_host, scope| {
                    model_host.recognize_phones(&phone_dir_owned, &wav_path_owned, scope)
                },
            )?;
            reply_rx
                .recv()
                .map_err(|_disconnected| eyre::eyre!("daemon inference scheduler stopped"))??
        }
    };
    *phones_ms = Some(elapsed_millis(started.elapsed()));
    telemetry::emit(
        telemetry,
        LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Phone,
            stage: ModelLoadStage::Idle,
        },
    );
    Ok(Some(chunks))
}

fn run_word_transcription_on_backend(
    backend: &mut LiveConsumerBackend,
    store: &RecordingStore,
    id: RecordingId,
    model_dir: &WhisperModelDir,
    options: &LiveTranscriptionOptions,
    telemetry: Option<&LiveTelemetrySink>,
    whisper_ms: &mut Option<u64>,
) -> Result<Vec<(u64, String)>> {
    telemetry::emit(
        telemetry,
        LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Whisper,
            stage: ModelLoadStage::Transcribing { recording_id: id },
        },
    );
    let started = Instant::now();
    let word_options = options.word_options(model_dir);
    let chunks = |report: crate::workflow::TranscriptionReport| {
        report
            .chunks
            .into_iter()
            .map(|c| (c.source_range.start_us, c.text))
            .collect::<Vec<_>>()
    };
    let report = match backend {
        LiveConsumerBackend::Remote(client) => client.words(id)?,
        LiveConsumerBackend::Local(models) => {
            chunks(
                models
                    .session
                    .transcribe(store, id, word_options, None, None)?,
            )
        }
        LiveConsumerBackend::Shared(scheduler) => {
            let store_owned = RecordingStore::new(store.root());
            let (_job_id, reply_rx) = scheduler.submit(
                InferencePriority::Live,
                BacklogJobKind::LiveUtterance,
                "Studio live",
                CancellationToken::new(),
                move |model_host, scope| {
                    model_host.transcribe_words(&store_owned, id, word_options, false, scope)
                },
            )?;
            chunks(
                reply_rx
                    .recv()
                    .map_err(|_disconnected| eyre::eyre!("daemon inference scheduler stopped"))??,
            )
        }
    };
    *whisper_ms = Some(elapsed_millis(started.elapsed()));
    telemetry::emit(
        telemetry,
        LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Whisper,
            stage: ModelLoadStage::Idle,
        },
    );
    Ok(report)
}

fn load_recognition_models(
    mut session: TranscriptionSession,
    model_dir: &WhisperModelDir,
    recognition: &Recognition,
    options: &LiveTranscriptionOptions,
    telemetry: Option<&LiveTelemetrySink>,
) -> Result<LoadedModels> {
    if recognition.includes_words() && recognition.includes_phonemes() {
        let phone_model = std::thread::scope(|scope| -> Result<_> {
            let words =
                scope.spawn(|| load_word_model(&mut session, model_dir, options, telemetry));
            let phones = load_phone_worker(recognition.phone_model_dir(), telemetry);
            words
                .join()
                .map_err(|_panic| eyre::eyre!("Word model loader thread panicked"))??;
            phones
        })?;
        return Ok(LoadedModels {
            session,
            phone_model,
        });
    }
    let phone_model = load_phone_worker(recognition.phone_model_dir(), telemetry)?;
    if recognition.includes_words() {
        load_word_model(&mut session, model_dir, options, telemetry)?;
    }
    Ok(LoadedModels {
        session,
        phone_model,
    })
}

fn load_word_model(
    session: &mut TranscriptionSession,
    model_dir: &WhisperModelDir,
    options: &LiveTranscriptionOptions,
    telemetry: Option<&LiveTelemetrySink>,
) -> Result<()> {
    telemetry::emit(
        telemetry,
        LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Whisper,
            stage: ModelLoadStage::Loading(ModelLoadProgress::from_fraction(0.0, "starting")),
        },
    );
    let word_options = options.word_options(model_dir);
    let progress_callback = telemetry.cloned().map(|sink| {
        Arc::new(move |step: teamy_whisper_native::LoadProgress| {
            LiveTelemetryEvent::ModelStage {
                component: ModelComponent::Whisper,
                stage: ModelLoadStage::Loading(ModelLoadProgress::from_fraction(
                    step.fraction,
                    step.stage,
                )),
            }
            .send(Some(&sink));
        }) as LoadProgressCallback
    });
    match session.warm_up_with_progress(&word_options, progress_callback) {
        Ok(elapsed) => {
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage {
                    component: ModelComponent::Whisper,
                    stage: ModelLoadStage::Ready {
                        elapsed_ms: elapsed_millis(elapsed),
                    },
                },
            );
            Ok(())
        }
        Err(error) => {
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage {
                    component: ModelComponent::Whisper,
                    stage: ModelLoadStage::Failed(format!("{error:#}")),
                },
            );
            Err(error)
        }
    }
}

fn load_phone_worker(
    model_dir: Option<&PhoneModelDir>,
    telemetry: Option<&LiveTelemetrySink>,
) -> Result<Option<PhoneModelWorker>> {
    model_dir
        .map(|model_dir| PhoneModelWorker::load(model_dir, telemetry))
        .transpose()
}

fn load_phone_model(
    model_dir: Option<&PhoneModelDir>,
    telemetry: Option<&LiveTelemetrySink>,
) -> Result<Option<teamy_whisper_native::phones::PhoneModel>> {
    let Some(model_dir) = model_dir else {
        return Ok(None);
    };
    tracing::info!(model_dir = %model_dir.display(), "Loading phone model...");
    telemetry::emit(
        telemetry,
        LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Phone,
            stage: ModelLoadStage::Loading(ModelLoadProgress::from_fraction(0.0, "starting")),
        },
    );
    let started = Instant::now();
    match model_dir.load_with_progress(CudaDeviceIndex::FIRST, &mut |step| {
        telemetry::emit(
            telemetry,
            LiveTelemetryEvent::ModelStage {
                component: ModelComponent::Phone,
                stage: ModelLoadStage::Loading(ModelLoadProgress::from_fraction(
                    step.fraction,
                    step.stage,
                )),
            },
        );
    }) {
        Ok(model) => {
            let elapsed_ms = elapsed_millis(started.elapsed());
            tracing::info!(
                elapsed_ms,
                model_dir = %model_dir.display(),
                "Phone model ready"
            );
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage {
                    component: ModelComponent::Phone,
                    stage: ModelLoadStage::Ready { elapsed_ms },
                },
            );
            Ok(Some(model))
        }
        Err(error) => {
            let message = format!("{error:#}");
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage {
                    component: ModelComponent::Phone,
                    stage: ModelLoadStage::Failed(message.clone()),
                },
            );
            Err(eyre::eyre!("{message}"))
        }
    }
}

fn load_detector(
    model_dir: &WhisperModelDir,
    telemetry: Option<&LiveTelemetrySink>,
) -> Result<Option<endpoint::Detector>> {
    tracing::info!(model_dir = %model_dir.display(), "Loading Silero VAD model...");
    telemetry::emit(
        telemetry,
        LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Vad,
            stage: ModelLoadStage::Loading(ModelLoadProgress::from_fraction(0.0, "starting")),
        },
    );
    let started = Instant::now();
    let detector =
        match endpoint::Detector::load_with_progress(model_dir, &mut |fraction, stage| {
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage {
                    component: ModelComponent::Vad,
                    stage: ModelLoadStage::Loading(ModelLoadProgress::from_fraction(
                        fraction, stage,
                    )),
                },
            );
        }) {
            Ok(detector) => detector,
            Err(error) => {
                telemetry::emit(
                    telemetry,
                    LiveTelemetryEvent::ModelStage {
                        component: ModelComponent::Vad,
                        stage: ModelLoadStage::Failed(format!("{error:#}")),
                    },
                );
                return Err(error);
            }
        };
    let elapsed_ms = elapsed_millis(started.elapsed());
    tracing::info!(elapsed_ms, "Silero VAD ready");
    telemetry::emit(
        telemetry,
        LiveTelemetryEvent::ModelStage {
            component: ModelComponent::Vad,
            stage: if detector.is_some() {
                ModelLoadStage::Ready { elapsed_ms }
            } else {
                ModelLoadStage::Idle
            },
        },
    );
    Ok(detector)
}

fn elapsed_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn recovery(id: RecordingId) -> String {
    format!(
        "Recording {id} was retained. Retry: teamy-transcriber transcribe --resume {id} --keep-recording"
    )
}

enum DetectorState {
    Loading {
        receiver: Receiver<Result<Option<Box<endpoint::Detector>>>>,
        pending: Vec<(Vec<f32>, u32, DateTime<Utc>)>,
    },
    Ready(Option<Box<endpoint::Detector>>),
}

impl DetectorState {
    fn ready_mut(&mut self) -> Option<&mut endpoint::Detector> {
        match self {
            Self::Ready(detector) => detector.as_deref_mut(),
            Self::Loading { .. } => None,
        }
    }

    fn ready_ref(&self) -> Option<&endpoint::Detector> {
        match self {
            Self::Ready(detector) => detector.as_deref(),
            Self::Loading { .. } => None,
        }
    }
}

fn spawn_vad_loader<'scope, 'env>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    capture_count: usize,
    model_dir: &'env WhisperModelDir,
    telemetry: Option<&'env LiveTelemetrySink>,
) -> (Vec<DetectorState>, Receiver<Option<endpoint::Detector>>) {
    let mut senders = Vec::with_capacity(capture_count);
    let mut states = Vec::with_capacity(capture_count);
    for _ in 0..capture_count {
        let (vad_tx, vad_rx) = channel();
        senders.push(vad_tx);
        states.push(DetectorState::Loading {
            receiver: vad_rx,
            pending: Vec::new(),
        });
    }
    let (detector_sender, detector_receiver) = channel();
    scope.spawn(move || match load_detector(model_dir, telemetry) {
        Ok(detector) => {
            for vad_tx in senders {
                let _ = vad_tx.send(Ok(detector.as_ref().map(|det| Box::new(det.new_stream()))));
            }
            let _ = detector_sender.send(detector);
        }
        Err(error) => {
            let message = format!("{error:#}");
            for vad_tx in senders {
                let _ = vad_tx.send(Err(eyre::eyre!("{message}")));
            }
            let _ = detector_sender.send(None);
        }
    });
    (states, detector_receiver)
}

#[cfg(test)]
fn pipeline(
    store: &RecordingStore,
    options: &LiveTranscriptionOptions,
    detector: Option<&endpoint::Detector>,
    persist_windows: bool,
    cancellation: &CancellationScope,
    captures: Vec<CaptureInput<'_>>,
    mut consume: impl FnMut(SavedWindow, QueueSnapshot) -> Result<()>,
) -> Result<()> {
    let detector_states = (0..captures.len())
        .map(|_| DetectorState::Ready(detector.map(|det| Box::new(det.new_stream()))))
        .collect();
    pipeline_with_setup(
        store,
        options,
        detector_states,
        persist_windows,
        cancellation,
        captures,
        || Ok(()),
        |(), window, queue| consume(window, queue),
        |()| {},
    )
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "the pipeline coordinates immediate capture, async VAD/model loading, queue accounting, draining, and cleanup in one scoped flow"
)]
fn pipeline_with_setup<T>(
    store: &RecordingStore,
    options: &LiveTranscriptionOptions,
    detector_states: Vec<DetectorState>,
    persist_windows: bool,
    cancellation: &CancellationScope,
    captures: Vec<CaptureInput<'_>>,
    setup_consumer: impl FnOnce() -> Result<T>,
    mut consume: impl FnMut(&mut T, SavedWindow, QueueSnapshot) -> Result<()>,
    finish_consumer: impl FnOnce(T),
) -> Result<()> {
    // Each source saves its own windows. Capture starts immediately while
    // Silero VAD and recognition models load in parallel; the single consumer
    // drains every buffered and live window even after capture is cancelled.
    let (sender, receiver) = channel();
    let queued_windows = Arc::new(AtomicUsize::new(0));
    let queued_audio_ms = Arc::new(AtomicU64::new(0));
    let drain_announced = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        if let Some(signal) = &options.flush_signal {
            signal.set_recorder_count(captures.len());
        }
        let producers: Vec<_> = captures
            .into_iter()
            .zip(detector_states)
            .map(|(input, detector_state)| {
                let vad_gating = detector_state.ready_ref().is_some() && !options.keep_recording;
                let mut recorder = WindowRecorder {
                    source: input.source,
                    store,
                    options,
                    sender: sender.clone(),
                    detector: detector_state,
                    rate: None,
                    samples: Vec::new(),
                    pre_roll: VecDeque::new(),
                    capturing_speech: false,
                    vad_gating,
                    persist_windows,
                    started_at: None,
                    next_packet_at: None,
                    queued_windows: Arc::clone(&queued_windows),
                    queued_audio_ms: Arc::clone(&queued_audio_ms),
                    vad_level: Some(SharedVadLevel::default()),
                    seen_flush_epoch: 0,
                };
                let source = input.source.name();
                let queued_windows = Arc::clone(&queued_windows);
                let queued_audio_ms = Arc::clone(&queued_audio_ms);
                let drain_announced = Arc::clone(&drain_announced);
                scope.spawn(move || {
                    if cancellation.is_cancelled() {
                        return Ok(());
                    }
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        let telemetry = recorder.options.telemetry.clone();
                        let vad_level = recorder.vad_level.clone();
                        if let Some(control) = input.playback_control {
                            recorder.run_switchable_playback(&control, cancellation);
                            return Ok(());
                        }
                        let device_result = (input.capture)(
                            cancellation,
                            &mut |samples, rate, started_at| {
                                recorder.push(samples, rate, started_at)
                            },
                            telemetry.as_ref(),
                            vad_level.as_ref(),
                        );
                        // Flush already accepted audio even when capture reports an error.
                        let flushed = recorder.finish();
                        device_result.and(flushed)
                    }))
                    .map_err(|_panic| eyre::eyre!("{source} capture thread panicked"))
                    .flatten()
                    .wrap_err_with(|| format!("{source} capture failed"));
                    if cancellation.is_cancelled()
                        && !drain_announced.swap(true, Ordering::AcqRel)
                    {
                        let queued_windows = queued_windows.load(Ordering::Acquire);
                        let unprocessed_secs =
                            millis_to_secs(queued_audio_ms.load(Ordering::Acquire));
                        tracing::info!(
                            "Capture stopping; draining {queued_windows} queued window(s) ({unprocessed_secs:.1}s unprocessed audio)..."
                        );
                        telemetry::emit(
                            options.telemetry.as_ref(),
                            LiveTelemetryEvent::SessionDraining {
                                queued_windows,
                                unprocessed_secs,
                            },
                        );
                    }
                    if let Err(error) = &result {
                        cancellation.request_cancel(error.to_string());
                    }
                    result
                })
            })
            .collect();
        drop(sender);
        let mut drain_total = None;
        let mut drained = 0_usize;
        let consumed = catch_unwind(AssertUnwindSafe(|| {
            let mut consumer_state = setup_consumer()?;
            for window in &receiver {
                let remaining_windows = queued_windows
                    .fetch_sub(1, Ordering::AcqRel)
                    .saturating_sub(1);
                let remaining_ms = queued_audio_ms
                    .fetch_sub(window.duration_ms, Ordering::AcqRel)
                    .saturating_sub(window.duration_ms);
                let unprocessed_secs = millis_to_secs(remaining_ms);
                let draining_now = cancellation.is_cancelled()
                    || drain_announced.load(Ordering::Acquire);
                if draining_now && !drain_announced.swap(true, Ordering::AcqRel) {
                    tracing::info!(
                        "Capture stopping; draining {remaining_windows} queued window(s) ({unprocessed_secs:.1}s unprocessed audio)..."
                    );
                    telemetry::emit(
                        options.telemetry.as_ref(),
                        LiveTelemetryEvent::SessionDraining {
                            queued_windows: remaining_windows,
                            unprocessed_secs,
                        },
                    );
                }
                let draining = draining_now.then(|| {
                    let total = *drain_total.get_or_insert(remaining_windows);
                    drained += 1;
                    DrainProgress {
                        index: drained,
                        total,
                    }
                });
                let id = window.id;
                consume(
                    &mut consumer_state,
                    window,
                    QueueSnapshot {
                        queued_windows: remaining_windows,
                        unprocessed_secs,
                        draining,
                    },
                )?;
                if options.keep_recording {
                    crate::recording_cleanup::acknowledge(store,id)?;
                } else {
                    crate::recording_cleanup::remove_completed_capture(store, id).wrap_err_with(|| {
                        format!("output was emitted but cleanup of recording {id} failed; the recording was retained")
                    })?;
                }
            }
            finish_consumer(consumer_state);
            Ok(())
        }))
        .map_err(|_panic| eyre::eyre!("live transcription consumer panicked"))
        .flatten();
        if let Err(error) = &consumed {
            cancellation.request_cancel(error.to_string());
        }
        drop(receiver);
        producers.into_iter().fold(consumed, |result, producer| {
            let producer_result = producer
                .join()
                .map_err(|_panic| eyre::eyre!("live capture thread panicked"))
                .flatten();
            result.and(producer_result)
        })
    })
}

fn millis_to_secs(millis: u64) -> f32 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "millisecond counters are displayed with sub-second precision"
    )]
    let secs = millis as f32 / 1000.0;
    secs
}

const PRE_ROLL_MILLISECONDS: u64 = 320;

struct WindowRecorder<'a> {
    source: LiveAudioSource,
    store: &'a RecordingStore,
    options: &'a LiveTranscriptionOptions,
    sender: Sender<SavedWindow>,
    rate: Option<u32>,
    samples: Vec<f32>,
    pre_roll: VecDeque<f32>,
    capturing_speech: bool,
    vad_gating: bool,
    persist_windows: bool,
    detector: DetectorState,
    started_at: Option<DateTime<Utc>>,
    next_packet_at: Option<DateTime<Utc>>,
    queued_windows: Arc<AtomicUsize>,
    queued_audio_ms: Arc<AtomicU64>,
    vad_level: Option<SharedVadLevel>,
    seen_flush_epoch: u64,
}

impl WindowRecorder<'_> {
    fn poll_detector(&mut self, wait: bool) -> Result<bool> {
        let resolved = match &mut self.detector {
            DetectorState::Ready(_) => return Ok(true),
            DetectorState::Loading { receiver, .. } => {
                if wait {
                    match receiver.recv() {
                        Ok(detector) => Some(detector?),
                        Err(_) => {
                            return Err(eyre::eyre!("VAD loader stopped before finishing"));
                        }
                    }
                } else {
                    match receiver.try_recv() {
                        Ok(detector) => Some(detector?),
                        Err(TryRecvError::Empty) => None,
                        Err(TryRecvError::Disconnected) => {
                            return Err(eyre::eyre!("VAD loader stopped before finishing"));
                        }
                    }
                }
            }
        };
        let Some(detector) = resolved else {
            return Ok(false);
        };
        self.vad_gating = detector.is_some() && !self.options.keep_recording;
        let pending = match std::mem::replace(&mut self.detector, DetectorState::Ready(detector)) {
            DetectorState::Loading { pending, .. } => pending,
            DetectorState::Ready(_) => Vec::new(),
        };
        for (samples, rate, packet_at) in pending {
            self.push_ready(&samples, rate, packet_at)?;
        }
        Ok(true)
    }

    fn push(&mut self, samples: &[f32], rate: u32, packet_at: DateTime<Utc>) -> Result<()> {
        ensure!(
            rate > 0 && samples.iter().all(|sample| sample.is_finite()),
            "invalid live capture PCM"
        );
        ensure!(
            *self.rate.get_or_insert(rate) == rate,
            "audio sample rate changed during capture"
        );
        if samples.is_empty() {
            return Ok(());
        }
        if !self.poll_detector(false)? {
            if let DetectorState::Loading { pending, .. } = &mut self.detector
                && (self.persist_windows || pending.len() < 128)
            {
                pending.push((samples.to_vec(), rate, packet_at));
            }
            return Ok(());
        }
        self.push_ready(samples, rate, packet_at)
    }

    fn detect_endpoint(&mut self, sample: f32, rate: u32) -> Result<bool> {
        let Some(detector) = self.detector.ready_mut() else {
            return Ok(false);
        };
        let endpoint = detector.push(sample, rate)?;
        if let Some(probability) = detector.last_probability()
            && let Some(vad_level) = &self.vad_level
        {
            vad_level.update(probability);
        }
        Ok(endpoint)
    }

    fn push_ready(&mut self, samples: &[f32], rate: u32, packet_at: DateTime<Utc>) -> Result<()> {
        let size = usize::try_from(u64::from(rate) * self.options.chunk_ms.get() / 1000)?;
        ensure!(size > 0, "audio window is empty");
        if samples.is_empty() {
            return Ok(());
        }
        // A disconnected audio interval has no samples to map to timestamps.
        // Split across such gaps while tolerating small differences in device clocks.
        if self
            .next_packet_at
            .is_some_and(|expected| (packet_at - expected).abs() >= TimeDelta::milliseconds(50))
        {
            if !self.vad_gating || self.capturing_speech {
                self.finish_ready()?;
            } else {
                self.pre_roll.clear();
            }
            if let Some(detector) = self.detector.ready_mut() {
                detector.reset_stream();
            }
        }
        self.next_packet_at = Some(packet_sample_time(packet_at, samples.len(), rate)?);
        let pre_roll_cap = usize::try_from(u64::from(rate) * PRE_ROLL_MILLISECONDS / 1000)
            .unwrap_or(0)
            .min(size);
        for (index, &sample) in samples.iter().enumerate() {
            let endpoint = self.detect_endpoint(sample, rate)?;
            if !self.persist_windows {
                continue;
            }
            if !self.vad_gating {
                if self.samples.is_empty() {
                    self.started_at = Some(packet_sample_time(packet_at, index, rate)?);
                }
                self.samples.push(sample);
                if endpoint || self.samples.len() == size {
                    self.finish_ready()?;
                } else if let Some(detector) = self.detector.ready_mut()
                    && detector.is_stale_noise_blip()
                {
                    // Keep the requested raw audio. Only the preview and endpoint reset.
                    detector.boundary();
                }
                continue;
            }
            if self.capturing_speech {
                self.samples.push(sample);
                if endpoint || self.samples.len() == size {
                    self.finish_ready()?;
                } else if self
                    .detector
                    .ready_ref()
                    .is_some_and(endpoint::Detector::is_stale_noise_blip)
                {
                    self.samples.clear();
                    self.started_at = None;
                    self.capturing_speech = false;
                    if let Some(detector) = self.detector.ready_mut() {
                        detector.boundary();
                    }
                }
            } else {
                if pre_roll_cap > 0 {
                    if self.pre_roll.len() >= pre_roll_cap {
                        self.pre_roll.pop_front();
                    }
                    self.pre_roll.push_back(sample);
                }
                if self
                    .detector
                    .ready_ref()
                    .is_some_and(endpoint::Detector::should_buffer_speech)
                {
                    self.capturing_speech = true;
                    self.samples.extend(self.pre_roll.drain(..));
                    if self.samples.is_empty() {
                        self.samples.push(sample);
                    }
                    let end_at = packet_sample_time(packet_at, index + 1, rate)?;
                    let span = sample_span_delta(self.samples.len(), rate)?;
                    self.started_at = Some(
                        end_at
                            .checked_sub_signed(span)
                            .ok_or_else(|| eyre::eyre!("window start time underflow"))?,
                    );
                    if endpoint || self.samples.len() >= size {
                        self.finish_ready()?;
                    }
                }
            }
        }
        if let Some(signal) = &self.options.flush_signal
            && let Some(target_epoch) = signal.pending_epoch(self.seen_flush_epoch)
        {
            self.finish_ready()?;
            self.seen_flush_epoch = target_epoch;
            signal.ack_recorder(target_epoch);
        }
        self.emit_preview();
        Ok(())
    }

    fn emit_preview(&self) {
        #[cfg(feature = "tinyasr-cpu")]
        if let Some(text) = self
            .detector
            .ready_ref()
            .and_then(endpoint::Detector::take_preview)
        {
            telemetry::emit(
                self.options.telemetry.as_ref(),
                LiveTelemetryEvent::WordPreview {
                    source: self.source,
                    text,
                },
            );
        }
    }

    fn run_switchable_playback(
        &mut self,
        control: &Arc<PlaybackControl>,
        parent: &CancellationScope,
    ) {
        let notify_control = Arc::clone(control);
        let _wake_on_cancel = parent.register_listener(move |_| notify_control.notify());
        let mut seen = 0;
        while !parent.is_cancelled() {
            let Some((endpoint, token)) = control.wait_next(&mut seen, Duration::from_millis(200))
            else {
                // A stopped recorder has no pending speech but still acknowledges overlay flush.
                if let Some(signal) = &self.options.flush_signal
                    && let Some(epoch) = signal.pending_epoch(self.seen_flush_epoch)
                {
                    self.seen_flush_epoch = epoch;
                    signal.ack_recorder(epoch);
                }
                continue;
            };
            let child = token.clone();
            let _parent_link =
                parent.register_listener(move |_| child.request_cancel("Studio stopped"));
            let telemetry = self.options.telemetry.clone();
            let vad_level = self.vad_level.clone();
            let result = token.with_scope(|scope| {
                live_capture::capture(
                    LiveAudioSource::Playback,
                    endpoint.as_deref(),
                    None,
                    &scope,
                    &mut |samples, rate, started| {
                        if scope.is_cancelled() {
                            return Ok(());
                        }
                        self.push(samples, rate, started)
                    },
                    telemetry.as_ref(),
                    vad_level.as_ref(),
                )
            });
            let finish_result = self.finish();
            self.clear_buffers(true);
            if let Some(detector) = self.detector.ready_mut() {
                detector.reset_stream();
            }
            self.emit_preview();
            self.rate = None;
            self.next_packet_at = None;
            let failure = result.err().or_else(|| finish_result.err());
            if (!token.is_cancelled() || failure.is_some()) && !parent.is_cancelled() {
                if let Some(error) = failure {
                    telemetry::emit(
                        telemetry.as_ref(),
                        LiveTelemetryEvent::StudioPlaybackUnavailable {
                            message: format!(
                                "Computer audio stopped: {error:#}. Toggle Computer Audio to retry."
                            ),
                        },
                    );
                } else if !token.is_cancelled() {
                    telemetry::emit(
                        telemetry.as_ref(),
                        LiveTelemetryEvent::StudioPlaybackUnavailable {
                            message: "Computer audio stopped unexpectedly. Toggle Computer Audio to retry.".to_owned(),
                        },
                    );
                }
            }
        }
    }

    fn clear_buffers(&mut self, reset_detector: bool) {
        self.samples.clear();
        self.pre_roll.clear();
        self.capturing_speech = false;
        self.started_at = None;
        if reset_detector && let Some(detector) = self.detector.ready_mut() {
            detector.boundary();
        }
    }

    fn finish(&mut self) -> Result<()> {
        let outcome = self.poll_detector(true).and_then(|_| self.finish_ready());
        // A stopped source may never get another capture callback to deliver the reset.
        if let Some(detector) = self.detector.ready_mut() {
            detector.boundary();
        }
        self.emit_preview();
        outcome
    }

    fn finish_ready(&mut self) -> Result<()> {
        if !self.persist_windows {
            self.clear_buffers(false);
            return Ok(());
        }
        if self.vad_gating
            && !self
                .detector
                .ready_ref()
                .is_some_and(endpoint::Detector::has_speech)
        {
            self.clear_buffers(true);
            return Ok(());
        }
        if self.samples.is_empty() {
            self.capturing_speech = false;
            return Ok(());
        }
        self.capturing_speech = false;
        if let Some(detector) = self.detector.ready_mut() {
            detector.boundary();
        }
        let samples = std::mem::take(&mut self.samples);
        let started_at = self
            .started_at
            .take()
            .ok_or_else(|| eyre::eyre!("missing audio window start time"))?;
        let rate = self
            .rate
            .ok_or_else(|| eyre::eyre!("missing capture sample rate"))?;
        if matches!(self.source, LiveAudioSource::Microphone)
            && crate::recording_cleanup::empty_mic_fragment(&samples, rate)
        {
            return Ok(());
        }
        let sample_count = samples.len();
        let (peak, _) = telemetry::level_stats(&samples);
        let peak_dbfs = telemetry::amplitude_to_dbfs(peak);
        let duration_ms = u64::try_from(sample_count)? * 1000 / u64::from(rate);
        let (id, path) = self.persist_window_wav(samples, rate)?;
        self.enqueue_saved_window(id, started_at, duration_ms, peak_dbfs, path)
    }

    fn persist_window_wav(&self, samples: Vec<f32>, rate: u32) -> Result<(RecordingId, PathBuf)> {
        let id = RecordingId::new();
        let source = self.source;
        let path = self
            .store
            .recording_dir(id)
            .join(format!("source/{}.wav", source.name()));
        let kind = match source {
            LiveAudioSource::Microphone => AssetKind::MicrophoneRecording,
            LiveAudioSource::Playback => AssetKind::PlaybackRecording,
        };
        let mut state = AppState::new();
        let saved: Result<()> = (|| {
            self.store.apply_command(
                &mut state,
                Command::CreateRecording {
                    recording_id: id,
                    source: SourceAsset::new(kind, &path)?,
                },
            )?;
            self.store
                .apply_command(&mut state, Command::StartRecording { recording_id: id })?;
            std::fs::create_dir_all(
                path.parent()
                    .ok_or_else(|| eyre::eyre!("missing capture directory"))?,
            )?;
            let mut writer = hound::WavWriter::create(
                &path,
                hound::WavSpec {
                    channels: 1,
                    sample_rate: rate,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                },
            )?;
            for sample in samples {
                writer.write_sample(sample)?;
            }
            writer.finalize()?;
            crate::recording_cleanup::mark_pending(self.store, id)?;
            self.store
                .apply_command(&mut state, Command::CompleteRecording { recording_id: id })?;
            Ok(())
        })();
        saved.wrap_err_with(|| recovery(id))?;
        Ok((id, path))
    }

    fn enqueue_saved_window(
        &self,
        id: RecordingId,
        started_at: DateTime<Utc>,
        duration_ms: u64,
        peak_dbfs: f32,
        path: PathBuf,
    ) -> Result<()> {
        self.queued_windows.fetch_add(1, Ordering::AcqRel);
        self.queued_audio_ms
            .fetch_add(duration_ms, Ordering::AcqRel);
        let sent = self.sender.send(SavedWindow {
            id,
            started_at,
            source: self.source,
            duration_ms,
            peak_dbfs,
            wav_path: path.clone(),
        });
        if let Err(error) = sent {
            self.queued_windows.fetch_sub(1, Ordering::AcqRel);
            self.queued_audio_ms
                .fetch_sub(duration_ms, Ordering::AcqRel);
            return Err(error).wrap_err_with(|| {
                format!(
                    "transcription consumer stopped before accepting saved audio; {}",
                    recovery(id)
                )
            });
        }
        telemetry::emit(
            self.options.telemetry.as_ref(),
            LiveTelemetryEvent::WindowQueued {
                recording_id: id,
                source: self.source,
                started_at,
                duration_ms,
                peak_dbfs,
                wav_path: path,
                queued_windows: self.queued_windows.load(Ordering::Acquire),
                unprocessed_secs: millis_to_secs(self.queued_audio_ms.load(Ordering::Acquire)),
            },
        );
        Ok(())
    }
}

fn sample_span_delta(sample_count: usize, rate: u32) -> Result<TimeDelta> {
    let nanos = (sample_count as u128) * 1_000_000_000 / u128::from(rate);
    Ok(TimeDelta::nanoseconds(i64::try_from(nanos)?))
}

fn packet_sample_time(
    packet_at: DateTime<Utc>,
    sample_index: usize,
    rate: u32,
) -> Result<DateTime<Utc>> {
    packet_at
        .checked_add_signed(sample_span_delta(sample_index, rate)?)
        .ok_or_else(|| eyre::eyre!("packet time exceeds the supported range"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
    use crate::paths::AppHome;
    use std::io::Error;
    use std::sync::mpsc;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("live-microphone-{}", uuid::Uuid::new_v4())))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn pipeline_options(keep_recording: bool) -> LiveTranscriptionOptions {
        LiveTranscriptionOptions {
            engine: SpeechEngine::Whisper,
            cuda: CudaWhisperOptions::default(),
            chunk_ms: MicrophoneChunkMilliseconds::try_from(500).unwrap(),
            keep_recording,
            inactivity: None,
            transcript_file: None,
            studio_transcript_dir: None,
            telemetry: None,
            flush_signal: None,
            rotate_signal: None,
            utterance_sequence: None,
        }
    }

    #[test]
    fn monitor_only_loads_no_models() {
        let recognition = Recognition::MonitorOnly;
        assert!(!recognition.includes_words());
        assert!(!recognition.includes_phonemes());
        assert!(recognition.is_monitor_only());
    }

    fn cache_key(name: &str) -> ModelCacheKey {
        ModelCacheKey {
            engine: SpeechEngine::Whisper,
            model_dir: WhisperModelDir::from(PathBuf::from(name)),
            recognition: Recognition::Words,
            cuda: CudaWhisperOptions::default(),
        }
    }

    fn cache_models() -> LoadedModels {
        LoadedModels {
            session: TranscriptionSession::default(),
            phone_model: None,
        }
    }

    #[test]
    fn model_cache_tracks_residency_and_unload() {
        let cache = LiveModelCache::new();
        assert!(!cache.is_loaded());
        assert!(!cache.unload());
        cache.store(cache_key("a"), cache_models(), None);
        assert!(cache.is_loaded());
        assert!(cache.unload());
        assert!(!cache.is_loaded());
        assert!(!cache.unload());
    }

    #[test]
    fn model_cache_drops_entries_when_the_key_changes() {
        let cache = LiveModelCache::new();
        cache.store(cache_key("a"), cache_models(), None);
        assert!(cache.take_matching(&cache_key("a")).is_some());
        cache.store(cache_key("a"), cache_models(), None);
        assert!(cache.take_matching(&cache_key("b")).is_none());
        assert!(!cache.is_loaded());
    }

    #[test]
    fn monitor_mode_without_keep_recording_persists_no_windows() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let mut consumed = 0usize;
        CancellationToken::new().with_scope(|cancellation| {
            pipeline(
                &store,
                &pipeline_options(false),
                None,
                false,
                &cancellation,
                vec![CaptureInput::new(LiveAudioSource::Microphone, |_, sink| {
                    sink(&vec![0.1; 1_200], 1_000, Utc::now())
                })],
                |_, _| {
                    consumed += 1;
                    Ok(())
                },
            )
        })?;
        assert_eq!(consumed, 0);
        assert_eq!(store.list_recordings()?.len(), 0);
        Ok(())
    }

    #[test]
    fn consumes_before_stop_and_drains_final_partial_window_in_order() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let (done, visible) = mpsc::channel();
        let stopped = &AtomicBool::new(false);
        let mut lengths = Vec::new();
        let mut starts = Vec::new();
        let start = Utc::now();
        CancellationToken::new().with_scope(|cancellation| {
            pipeline(
                &store,
                &pipeline_options(true),
                None,
                true,
                &cancellation,
                vec![CaptureInput::new(
                    LiveAudioSource::Microphone,
                    move |cancellation, sink| {
                        sink(&vec![0.; 1200], 1000, start)?;
                        visible.recv_timeout(Duration::from_secs(5))?;
                        ensure!(cancellation.is_cancelled());
                        stopped.store(true, Ordering::Relaxed);
                        Ok(())
                    },
                )],
                |window, _queue| {
                    let recording = store.load_recording(window.id)?;
                    lengths.push(hound::WavReader::open(recording.source.path)?.duration());
                    starts.push((window.started_at - start).num_milliseconds());
                    if lengths.len() == 1 {
                        ensure!(
                            !stopped.load(Ordering::Relaxed),
                            "output waited for capture to stop"
                        );
                        cancellation.request_cancel("Ctrl+C");
                        done.send(())?;
                    }
                    Ok(())
                },
            )
        })?;
        assert_eq!(lengths, [500, 500, 200]);
        assert_eq!(starts, [0, 500, 1000]);
        assert_eq!(store.list_recordings()?.len(), 3);
        Ok(())
    }

    #[test]
    fn consumer_failure_stops_and_joins_capture_and_retains_tail() {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let joined = AtomicBool::new(false);
        let error = CancellationToken::new()
            .with_scope(|cancellation| {
                pipeline(
                    &store,
                    &pipeline_options(false),
                    None,
                    true,
                    &cancellation,
                    vec![CaptureInput::new(
                        LiveAudioSource::Microphone,
                        |cancellation, sink| {
                            sink(&vec![0.; 700], 1000, Utc::now())?;
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while !cancellation.is_cancelled() && Instant::now() < deadline {
                                std::thread::sleep(Duration::from_millis(1));
                            }
                            ensure!(cancellation.is_cancelled());
                            joined.store(true, Ordering::Relaxed);
                            Ok(())
                        },
                    )],
                    |_, _queue| Err(eyre::eyre!("broken stdout")),
                )
            })
            .unwrap_err();
        assert!(error.to_string().contains("broken stdout"));
        assert!(joined.load(Ordering::Relaxed));
        assert_eq!(store.list_recordings().unwrap().len(), 2);
    }

    #[test]
    fn tiny_silent_mic_tails_are_skipped_but_one_quiet_sample_survives() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let first = Utc::now();
        let mut saved = Vec::new();
        CancellationToken::new().with_scope(|cancellation| {
            pipeline(
                &store,
                &pipeline_options(true),
                None,
                true,
                &cancellation,
                vec![CaptureInput::new(LiveAudioSource::Microphone, |_, sink| {
                    sink(&[0.0; 10], 1000, first)?;
                    sink(&[0.0; 110], 1000, first + TimeDelta::seconds(1))?;
                    sink(&[0.0; 121], 1000, first + TimeDelta::seconds(2))?;
                    let mut quiet = [0.0; 10];
                    quiet[9] = 0.000_001;
                    sink(&quiet, 1000, first + TimeDelta::seconds(3))
                })],
                |window, _| {
                    assert!(
                        store
                            .recording_dir(window.id)
                            .join(".capture-pending")
                            .exists()
                    );
                    saved.push((window.id, window.duration_ms));
                    Ok(())
                },
            )
        })?;
        assert_eq!(saved.iter().map(|x| x.1).collect::<Vec<_>>(), [121, 10]);
        for (id, _) in saved {
            assert!(!store.recording_dir(id).join(".capture-pending").exists());
        }
        Ok(())
    }

    #[test]
    fn playback_gap_starts_a_new_window_at_the_next_packet_time() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let first = Utc::now();
        let second = first + TimeDelta::seconds(2);
        let mut starts = Vec::new();
        CancellationToken::new().with_scope(|cancellation| {
            pipeline(
                &store,
                &pipeline_options(true),
                None,
                true,
                &cancellation,
                vec![CaptureInput::new(LiveAudioSource::Playback, |_, sink| {
                    sink(&[0.; 100], 1000, first)?;
                    sink(&[0.; 100], 1000, second)
                })],
                |window, _queue| {
                    let recording = store.load_recording(window.id)?;
                    assert_eq!(recording.source.kind, AssetKind::PlaybackRecording);
                    assert_eq!(
                        hound::WavReader::open(recording.source.path)?.duration(),
                        100
                    );
                    starts.push(window.started_at);
                    Ok(())
                },
            )
        })?;
        assert_eq!(starts, [first, second]);
        Ok(())
    }

    #[test]
    fn capture_both_sources_drains_distinct_windows_on_cancel() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let start = Utc::now();
        let mut windows = Vec::new();
        CancellationToken::new().with_scope(|cancellation| {
            let captures = [
                (LiveAudioSource::Microphone, 1000, 0.25_f32),
                (LiveAudioSource::Playback, 2000, -0.5_f32),
            ]
            .into_iter()
            .map(|(source, rate, value)| {
                CaptureInput::new(source, move |cancellation, sink| {
                    sink(&vec![value; usize::try_from(rate * 3 / 5)?], rate, start)?;
                    wait_for_capture_stop(cancellation)
                })
            })
            .collect();
            pipeline(
                &store,
                &pipeline_options(true),
                None,
                true,
                &cancellation,
                captures,
                |window, _queue| {
                    let asset = store.load_recording(window.id)?.source;
                    let mut audio = hound::WavReader::open(asset.path)?;
                    let spec = audio.spec();
                    let pcm = audio.samples::<f32>().collect::<Result<Vec<_>, _>>()?;
                    let (expected_kind, expected_pcm): (AssetKind, f32) = match window.source {
                        LiveAudioSource::Microphone => (AssetKind::MicrophoneRecording, 0.25),
                        LiveAudioSource::Playback => (AssetKind::PlaybackRecording, -0.5),
                    };
                    assert_eq!(asset.kind, expected_kind);
                    assert!(
                        pcm.iter()
                            .all(|value| value.to_bits() == expected_pcm.to_bits())
                    );
                    windows.push((
                        window.source.name(),
                        spec.sample_rate,
                        pcm.len(),
                        window.started_at,
                    ));
                    if windows.len() == 2 {
                        cancellation.request_cancel("simulated Ctrl+C");
                    }
                    Ok(())
                },
            )
        })?;
        windows.sort_unstable();
        let tail = start + TimeDelta::milliseconds(500);
        assert_eq!(
            windows,
            [
                ("microphone", 1000, 100, tail),
                ("microphone", 1000, 500, start),
                ("playback", 2000, 200, tail),
                ("playback", 2000, 1000, start),
            ]
        );
        Ok(())
    }

    #[test]
    fn capture_failure_stops_peer_and_drains_its_accepted_audio() {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let (ready, wait) = mpsc::channel();
        let mut saved_kinds = Vec::new();
        let error = CancellationToken::new()
            .with_scope(|cancellation| {
                pipeline(
                    &store,
                    &pipeline_options(true),
                    None,
                    true,
                    &cancellation,
                    vec![
                        CaptureInput::new(
                            LiveAudioSource::Microphone,
                            move |cancellation, sink| {
                                sink(&[0.5; 100], 1000, Utc::now())?;
                                ready.send(())?;
                                wait_for_capture_stop(cancellation)
                            },
                        ),
                        CaptureInput::new(LiveAudioSource::Playback, move |_, _| {
                            wait.recv_timeout(Duration::from_secs(5))?;
                            eyre::bail!("fixture device disconnected");
                        }),
                    ],
                    |window, _queue| {
                        saved_kinds.push(store.load_recording(window.id)?.source.kind);
                        Ok(())
                    },
                )
            })
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("playback capture failed: fixture device disconnected")
        );
        assert_eq!(saved_kinds, [AssetKind::MicrophoneRecording]);
    }

    fn wait_for_capture_stop(cancellation: &CancellationScope) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cancellation.is_cancelled() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        ensure!(cancellation.is_cancelled(), "capture did not stop");
        Ok(())
    }

    #[test]
    fn successful_output_removes_completed_windows() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let mut emitted = Vec::new();
        CancellationToken::new().with_scope(|cancellation| {
            pipeline(
                &store,
                &pipeline_options(false),
                None,
                true,
                &cancellation,
                vec![CaptureInput::new(LiveAudioSource::Microphone, |_, sink| {
                    sink(&vec![0.; 700], 1000, Utc::now())
                })],
                |window, _queue| {
                    let id = window.id;
                    ensure!(store.recording_dir(id).is_dir());
                    std::fs::write(store.recording_dir(id).join("phones.json"), "[]")?;
                    writeln!(&mut emitted, "recognized")?;
                    emitted.flush()?;
                    Ok(())
                },
            )
        })?;
        assert_eq!(std::str::from_utf8(&emitted)?, "recognized\nrecognized\n");
        assert_eq!(store.list_recordings()?.len(), 0);
        Ok(())
    }

    #[test]
    fn slow_consumer_drains_all_saved_windows() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let (done, blocked) = mpsc::channel();
        let mut waited = false;
        let mut consumed = 0;
        CancellationToken::new().with_scope(|cancellation| {
            pipeline(
                &store,
                &pipeline_options(true),
                None,
                true,
                &cancellation,
                vec![CaptureInput::new(LiveAudioSource::Microphone, |_, sink| {
                    sink(&vec![0.; 10000], 1000, Utc::now())?;
                    done.send(())?;
                    Ok(())
                })],
                |_, _queue| {
                    if !waited {
                        blocked.recv_timeout(Duration::from_secs(5))?;
                        waited = true;
                    }
                    consumed += 1;
                    Ok(())
                },
            )
        })?;
        assert_eq!(consumed, 20);
        assert_eq!(store.list_recordings()?.len(), 20);
        Ok(())
    }

    #[test]
    fn early_audio_captured_before_models_finish_loading_is_buffered_and_transcribed_in_order()
    -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let (captured_tx, captured_rx) = mpsc::channel();
        let models_ready = Arc::new(AtomicBool::new(false));
        let models_ready_in_capture = Arc::clone(&models_ready);
        let start = Utc::now();
        let mut transcribed_lengths = Vec::new();
        let mut transcribed_starts = Vec::new();
        CancellationToken::new().with_scope(|cancellation| {
            pipeline_with_setup(
                &store,
                &pipeline_options(true),
                vec![DetectorState::Ready(None)],
                true,
                &cancellation,
                vec![CaptureInput::new(
                    LiveAudioSource::Microphone,
                    move |_, sink| {
                        ensure!(
                            !models_ready_in_capture.load(Ordering::Acquire),
                            "capture should begin before models finish loading"
                        );
                        sink(&vec![0.25; 1_200], 1_000, start)?;
                        captured_tx.send(())?;
                        Ok(())
                    },
                )],
                || {
                    // Simulate slow Whisper/PhoneticXeus loading completing AFTER early speech.
                    captured_rx.recv_timeout(Duration::from_secs(5))?;
                    models_ready.store(true, Ordering::Release);
                    Ok("loaded-model")
                },
                |model, window, _queue| {
                    ensure!(*model == "loaded-model");
                    let recording = store.load_recording(window.id)?;
                    transcribed_lengths
                        .push(hound::WavReader::open(recording.source.path)?.duration());
                    transcribed_starts.push((window.started_at - start).num_milliseconds());
                    Ok(())
                },
                |_| {},
            )
        })?;
        assert_eq!(transcribed_lengths, [500, 500, 200]);
        assert_eq!(transcribed_starts, [0, 500, 1_000]);
        Ok(())
    }

    #[test]
    fn audio_arriving_before_async_detector_resolves_is_buffered_and_replayed() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let (vad_tx, vad_rx) = channel();
        let (early_pushed_tx, early_pushed_rx) = channel();
        let start = Utc::now();
        let mut durations = Vec::new();
        let mut starts = Vec::new();
        std::thread::scope(|scope| -> Result<()> {
            let loader = scope.spawn(move || -> Result<()> {
                early_pushed_rx.recv_timeout(Duration::from_secs(5))?;
                vad_tx.send(Ok(None))?;
                Ok(())
            });
            CancellationToken::new().with_scope(|cancellation| {
                pipeline_with_setup(
                    &store,
                    &pipeline_options(true),
                    vec![DetectorState::Loading {
                        receiver: vad_rx,
                        pending: Vec::new(),
                    }],
                    true,
                    &cancellation,
                    vec![CaptureInput::new(
                        LiveAudioSource::Microphone,
                        move |_, sink| {
                            // First packet arrives before the async VAD loader responds.
                            sink(&vec![0.3; 300], 1_000, start)?;
                            early_pushed_tx.send(())?;
                            // Remaining audio arrives as or after the detector finishes loading.
                            sink(&vec![0.3; 400], 1_000, start + TimeDelta::milliseconds(300))?;
                            Ok(())
                        },
                    )],
                    || Ok(()),
                    |(), window, _queue| {
                        durations.push(window.duration_ms);
                        starts.push((window.started_at - start).num_milliseconds());
                        Ok(())
                    },
                    |()| {},
                )
            })?;
            loader
                .join()
                .map_err(|_panic| eyre::eyre!("test VAD loader panicked"))??;
            Ok(())
        })?;
        assert_eq!(durations, [500, 200]);
        assert_eq!(starts, [0, 500]);
        Ok(())
    }

    fn speech_samples() -> Result<(Vec<f32>, u32)> {
        let mut reader = hound::WavReader::open(std::env::var("TEST_WAV")?)?;
        let spec = reader.spec();
        ensure!(spec.channels == 1);
        let count = spec.sample_rate as usize * 3;
        let mut samples: Vec<f32> = if spec.sample_format == hound::SampleFormat::Float {
            reader
                .samples::<f32>()
                .take(count)
                .collect::<Result<_, _>>()?
        } else {
            ensure!(spec.bits_per_sample == 16);
            reader
                .samples::<i16>()
                .take(count)
                .map(|sample| sample.map(|value| f32::from(value) / 32768.0))
                .collect::<Result<_, _>>()?
        };
        ensure!(samples.len() == count);
        samples.extend(std::iter::repeat_n(0., spec.sample_rate as usize));
        Ok((samples, spec.sample_rate))
    }

    #[test]
    #[ignore = "requires CUDA, PHONE_TEST_MODEL, TEST_MODEL and a speech TEST_WAV"]
    fn combined_capture_transcribes_both_sources_with_words_and_phonemes() -> Result<()> {
        let fixture = Fixture::new();
        std::fs::create_dir(&fixture.0)?;
        let store = RecordingStore::new(&fixture.0);
        let model = WhisperModelDir::from(PathBuf::from(std::env::var("TEST_MODEL")?));
        let phone_model = PhoneModelDir::resolve(
            &AppHome(fixture.0.clone()),
            Some(&std::env::var("PHONE_TEST_MODEL")?),
        )?;
        let (samples, rate) = speech_samples()?;
        let samples = samples.as_slice();
        let start = Utc::now();
        let journal = fixture.0.join("combined.jsonl");
        let mut output = Vec::new();
        CancellationToken::new().with_scope(|cancellation| {
            run_live_session(
                &store,
                &model,
                &Recognition::WordsAndPhonemes(phone_model),
                &LiveTranscriptionOptions {
                    chunk_ms: MicrophoneChunkMilliseconds::default(),
                    transcript_file: Some(journal.clone()),
                    ..pipeline_options(false)
                },
                &cancellation,
                vec![
                    CaptureInput::new(LiveAudioSource::Microphone, |_, sink| {
                        sink(samples, rate, start)
                    }),
                    CaptureInput::new(LiveAudioSource::Playback, |_, sink| {
                        sink(samples, rate, start + TimeDelta::seconds(1))
                    }),
                ],
                &mut output,
            )
        })?;
        let output = String::from_utf8(output)?;
        let journal = std::fs::read_to_string(journal)?;
        let entries = journal
            .lines()
            .map(facet_json::from_str::<crate::transcript::TranscriptEntry>)
            .collect::<Result<Vec<_>, _>>()?;
        for prefix in ["Mic: 1| ", "Mic: 2| ", "Playback: 1| ", "Playback: 2| "] {
            let entry = entries
                .iter()
                .find(|entry| entry.text.starts_with(prefix))
                .ok_or_else(|| eyre::eyre!("missing {prefix} in combined transcript"))?;
            assert!(output.lines().any(|line| line.ends_with(&entry.text)));
        }
        assert_eq!(store.list_recordings()?.len(), 0);
        Ok(())
    }

    #[test]
    #[ignore = "requires CUDA, TEST_MODEL and a speech TEST_WAV"]
    fn speech_is_flushed_before_stop_and_tail_is_drained() -> Result<()> {
        struct Output {
            bytes: Vec<u8>,
            visible: mpsc::Sender<()>,
            sent: bool,
        }
        impl Write for Output {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                if !self.sent {
                    self.visible.send(()).map_err(Error::other)?;
                    self.sent = true;
                }
                Ok(())
            }
        }
        let fixture = Fixture::new();
        std::fs::create_dir(&fixture.0)?;
        let store = RecordingStore::new(&fixture.0);
        let model = WhisperModelDir::from(PathBuf::from(std::env::var("TEST_MODEL")?));
        let (samples, rate) = speech_samples()?;
        let (visible, wait) = mpsc::channel();
        let mut output = Output {
            bytes: Vec::new(),
            visible,
            sent: false,
        };
        CancellationToken::new().with_scope(|cancellation| {
            run_live_session(
                &store,
                &model,
                &Recognition::Words,
                &LiveTranscriptionOptions {
                    chunk_ms: MicrophoneChunkMilliseconds::default(),
                    transcript_file: Some(fixture.0.join("speech.jsonl")),
                    ..pipeline_options(false)
                },
                &cancellation,
                vec![CaptureInput::new(
                    LiveAudioSource::Microphone,
                    move |cancellation, sink| {
                        let start = Utc::now();
                        sink(&samples, rate, start)?;
                        // Capture cannot finish until actual inference has printed text.
                        wait.recv_timeout(Duration::from_mins(2))?;
                        sink(
                            &samples[..rate as usize / 2],
                            rate,
                            packet_sample_time(start, samples.len(), rate)?,
                        )?;
                        cancellation.request_cancel("simulated Ctrl+C after live output");
                        ensure!(cancellation.is_cancelled());
                        Ok(())
                    },
                )],
                &mut output,
            )
        })?;
        ensure!(!std::str::from_utf8(&output.bytes)?.trim().is_empty());
        let journal = std::fs::read_to_string(fixture.0.join("speech.jsonl"))?;
        assert!(journal.lines().next().is_some());
        for line in journal.lines() {
            let entry: crate::transcript::TranscriptEntry = facet_json::from_str(line)?;
            assert!(std::str::from_utf8(&output.bytes)?.contains(&entry.text));
        }
        assert_eq!(store.list_recordings()?.len(), 0);
        Ok(())
    }
    #[test]
    #[ignore = "requires CUDA, PHONE_TEST_MODEL, TEST_MODEL for VAD and TEST_WAV"]
    fn phones_are_flushed_before_stop_and_tail_is_drained() -> Result<()> {
        struct Output {
            bytes: Vec<u8>,
            visible: mpsc::Sender<()>,
            sent: bool,
        }
        impl Write for Output {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                if !self.sent {
                    self.visible.send(()).map_err(Error::other)?;
                    self.sent = true;
                }
                Ok(())
            }
        }
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let model = PhoneModelDir::resolve(
            &AppHome(fixture.0.clone()),
            Some(&std::env::var("PHONE_TEST_MODEL")?),
        )?;
        let vad = WhisperModelDir::from(PathBuf::from(std::env::var("TEST_MODEL")?));
        let (samples, rate) = speech_samples()?;
        let (visible, wait) = mpsc::channel();
        let mut output = Output {
            bytes: Vec::new(),
            visible,
            sent: false,
        };
        CancellationToken::new().with_scope(|cancellation| {
            run_live_session(
                &store,
                &vad,
                &Recognition::Phonemes(model),
                &LiveTranscriptionOptions {
                    chunk_ms: MicrophoneChunkMilliseconds::default(),
                    ..pipeline_options(false)
                },
                &cancellation,
                vec![CaptureInput::new(
                    LiveAudioSource::Microphone,
                    move |cancellation, sink| {
                        let start = Utc::now();
                        sink(&samples, rate, start)?;
                        // Capture cannot finish until actual inference has printed text.
                        wait.recv_timeout(Duration::from_mins(2))?;
                        sink(
                            &samples[..rate as usize / 2],
                            rate,
                            packet_sample_time(start, samples.len(), rate)?,
                        )?;
                        cancellation.request_cancel("simulated Ctrl+C after live output");
                        ensure!(cancellation.is_cancelled());
                        Ok(())
                    },
                )],
                &mut output,
            )
        })?;
        ensure!(!std::str::from_utf8(&output.bytes)?.trim().is_empty());
        assert_eq!(store.list_recordings()?.len(), 0);
        Ok(())
    }

    #[test]
    fn shared_scheduler_live_session_never_populates_local_cache_and_stops_on_lease_cancel()
    -> Result<()> {
        use crate::daemon::AudioChunkPublisher;
        use crate::daemon::CapturedAudioChunk;
        use crate::daemon::MicCaptureDriver;
        use crate::daemon::MicDeviceKey;
        use crate::daemon::MicSessionKind;
        use crate::daemon::MicrophoneMultiplexer;
        use crate::daemon::ModelResidencySummary;

        struct SilentTestDriver;
        impl MicCaptureDriver for SilentTestDriver {
            fn start_capture(
                &self,
                _device_key: MicDeviceKey,
                cancellation: CancellationToken,
                publish: AudioChunkPublisher,
            ) -> Result<JoinHandle<()>> {
                Ok(std::thread::spawn(move || {
                    while !cancellation.is_cancelled() {
                        publish(CapturedAudioChunk {
                            samples: Arc::from([0.0_f32; 160]),
                            sample_rate: 16_000,
                            captured_at: Utc::now(),
                        });
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }))
            }
        }

        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let residency = Arc::new(Mutex::new(ModelResidencySummary::default()));
        let scheduler = Arc::new(PriorityInferenceScheduler::start_shared(Arc::clone(
            &residency,
        ))?);
        let multiplexer = MicrophoneMultiplexer::with_driver(Arc::new(SilentTestDriver));
        let local_cache = LiveModelCache::new();
        let token = CancellationToken::new();

        let lease = multiplexer.acquire_session(
            MicDeviceKey::new(None),
            MicSessionKind::Studio,
            "Studio test",
            "monitor-only",
        )?;
        let session_id = lease.session_id();
        let capture = CaptureInput::from_multiplexed_lease(lease, Some(token.clone()));

        let stop_mux = Arc::clone(&multiplexer);
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            assert!(stop_mux.stop_session(session_id));
        });

        let mut output = Vec::new();
        let model_dir = WhisperModelDir::from(fixture.0.join("unused-whisper"));
        token.with_scope(|cancellation| {
            run_live_session_inner(
                &store,
                &model_dir,
                &Recognition::MonitorOnly,
                &pipeline_options(false),
                &cancellation,
                vec![capture],
                &mut output,
                Some(&local_cache),
                Some(&scheduler),
                None,
            )
        })?;
        stopper.join().expect("stopper thread joined");

        assert!(
            token.is_cancelled(),
            "stopping the daemon session lease must cancel the Studio capture token"
        );
        assert!(
            !local_cache.is_loaded(),
            "shared-scheduler live sessions must never populate LiveModelCache"
        );
        scheduler.shutdown();
        Ok(())
    }
}
