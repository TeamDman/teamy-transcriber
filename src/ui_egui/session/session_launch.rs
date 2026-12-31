//! The same launch path handles the main button and F23. The button
//! retains synchronous validation. An explicit hotkey starts its microphone
//! reader on the worker before loading or validating either speech engine.
use super::AppHome;
use super::Arc;
use super::AtomicU64;
use super::CacheHome;
use super::CancellationToken;
use super::CaptureInput;
use super::CudaWhisperOptions;
use super::DaemonEventMirror;
use super::DaemonHost;
use super::LiveAudioSource;
use super::LiveModelCache;
use super::LiveTelemetrySink;
use super::LiveTranscriptionOptions;
use super::MicDeviceKey;
use super::MicSessionKind;
use super::Mutex;
use super::Ordering;
use super::PhoneModelDir;
use super::PhoneModelDirSelection;
use super::Profile;
use super::Recognition;
use super::RecordingStore;
use super::RecoveryQueue;
use super::SessionController;
use super::SessionSettings;
use super::SessionStatus;
use super::SpeechEngine;
use super::SpeechFlushSignal;
use super::StudioData;
use super::StudioMode;
use super::TranscriptDirectory;
use super::TranscriptRotateSignal;
use super::WhisperModelDir;
use super::apply_event;
use super::live_worker::LiveWorker;
use super::live_worker::WorkerSlot;
use super::mirror_studio_telemetry_to_daemon;
use super::run_live_session_with_cache;
use super::run_live_session_with_shared_scheduler;
use crate::live_microphone::Activation;
use crate::live_microphone::recovery::CapturePlan;
use eyre::Result;
use eyre::eyre;

pub(super) type Models = (
    SpeechEngine,
    WhisperModelDir,
    CudaWhisperOptions,
    Recognition,
);

pub(super) struct SessionLaunch {
    pub(super) settings: SessionSettings,
    worker: WorkerSlot,
    app_home: AppHome,
    cache_home: CacheHome,
    cuda: CudaWhisperOptions,
    playback: Arc<crate::live_microphone::PlaybackControl>,
    flush_signal: Arc<SpeechFlushSignal>,
    rotate_signal: Arc<TranscriptRotateSignal>,
    utterance_sequence: Arc<AtomicU64>,
    model_cache: Arc<LiveModelCache>,
    daemon: Option<Arc<DaemonHost>>,
    recovery: Arc<RecoveryQueue>,
}

impl std::fmt::Debug for SessionLaunch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionLaunch")
    }
}

impl SessionLaunch {
    pub(super) fn new(session: &SessionController, settings: &SessionSettings) -> Arc<Self> {
        Arc::new(Self {
            settings: settings.clone(),
            worker: Arc::clone(&session.worker),
            app_home: session.app_home.clone(),
            cache_home: session.cache_home.clone(),
            cuda: session.cuda,
            playback: Arc::clone(&session.playback),
            flush_signal: Arc::clone(&session.flush_signal),
            rotate_signal: Arc::clone(&session.rotate_signal),
            utterance_sequence: Arc::clone(&session.utterance_sequence),
            model_cache: Arc::clone(&session.model_cache),
            daemon: session.daemon.clone(),
            recovery: session.recovery(settings.private),
        })
    }

    pub(super) fn resolve(&self) -> Result<Models> {
        let settings = &self.settings;
        let (engine, model, cuda) = if settings.mode.includes_words() {
            Profile::live_words(&self.app_home, &self.cache_home, None, None)?
        } else {
            let detector = Profile::optional_vad(&self.app_home, &self.cache_home, None)?;
            (SpeechEngine::Whisper, detector, self.cuda)
        };
        let recognition = match settings.mode {
            StudioMode::Words => Recognition::Words,
            StudioMode::Phonemes => {
                Recognition::Phonemes(PhoneModelDir::resolve(&self.app_home, None)?)
            }
            StudioMode::WordsAndPhonemes => {
                Recognition::WordsAndPhonemes(PhoneModelDir::resolve(&self.app_home, None)?)
            }
            StudioMode::MonitorOnly => Recognition::MonitorOnly,
        };
        Ok((engine, model, cuda, recognition))
    }

    fn capture_plan(&self) -> Result<CapturePlan, String> {
        let settings = &self.settings;
        let (root, folder) = settings.destination(&self.app_home);
        let target = if (settings.keep_transcripts || settings.keep_recording)
            && settings.mode != StudioMode::MonitorOnly
        {
            let directory = match folder {
                TranscriptDirectory::Default => root.file_path("transcripts"),
                TranscriptDirectory::Custom(path) if path.is_absolute() => path,
                TranscriptDirectory::Custom(_) => {
                    return Err("Choose an absolute transcript folder before starting.".into());
                }
            };
            Some((directory, settings.labels()))
        } else {
            None
        };
        Ok(CapturePlan {
            store: RecordingStore::new(root.as_ref()),
            queue: Arc::clone(&self.recovery),
            target,
            words: settings.mode.includes_words(),
            phones: matches!(
                settings.mode,
                StudioMode::Phonemes | StudioMode::WordsAndPhonemes
            ),
            keep: settings.keep_recording,
            sequence: Arc::clone(&self.utterance_sequence),
            session: uuid::Uuid::new_v4(),
        })
    }

    pub(super) fn launch(
        self: Arc<Self>,
        studio: &Arc<Mutex<StudioData>>,
        data: &mut StudioData,
        activation: Option<Arc<Activation>>,
        prepared: Option<Models>,
    ) -> Result<(), String> {
        let slot = Arc::clone(&self.worker);
        // Ordered locks: Studio projection first, then just the worker slot.
        // Neither model loading, device I/O nor joining a worker runs under this lock.
        let mut running = slot
            .lock()
            .map_err(|_poison| "Session state unavailable.")?;
        // A second shortcut can arrive while Studio is minimized, before
        // another UI poll. Retire only the completed handle. Its worker
        // already settled all recovery and model state before returning.
        if running.as_ref().is_some_and(|run| run.thread.is_finished()) {
            running.take();
        }
        if running.is_some() {
            return Err("A live session is already running.".into());
        }
        if self.recovery.high() || self.recovery.busy() {
            return Err("Finish recovery before starting a new session.".into());
        }
        let plan = self.capture_plan()?;
        let settings = &self.settings;
        self.playback.select(playback_selection(settings));
        self.rotate_signal.clear();
        // An explicit shortcut can be used again without an intervening
        // UI frame. This retains configuration, never an input or a lease.
        data.overlay_offer =
            (activation.is_some() && settings.listen_only_in_overlay).then(|| Arc::clone(&self));
        data.playback_notice = None;
        if data.private != settings.private {
            data.new_document();
        }
        data.private = settings.private;
        if settings.private {
            data.dot_tracking_after_drop = false;
        }
        self.utterance_sequence
            .fetch_max(data.next_utterance_seq, Ordering::Relaxed);
        data.labels = settings.computer_audio.then(|| settings.labels());
        data.active_transcript = None;
        data.active_detailed_transcript = None;
        data.remote_finals = false;
        if let Some((engine, ..)) = &prepared {
            data.word_engine = *engine;
        }
        if let Some(timer) = &activation {
            timer
                .overlay_only
                .store(settings.listen_only_in_overlay, Ordering::Release);
            data.waveform_bins.clear();
            data.waveform_clock_head = None;
            data.levels.clear();
            data.device = None;
        } else {
            data.activation = None;
        }
        data.mark_starting(settings.mode);
        let token = CancellationToken::new();
        let thread_token = token.clone();
        let studio = Arc::clone(studio);
        let thread = std::thread::Builder::new()
            .name("studio-live-session".into())
            .spawn(move || {
                let result = thread_token.with_scope(|scope| {
                    self.run(
                        &studio,
                        &thread_token,
                        &scope,
                        activation.as_ref(),
                        prepared,
                        plan,
                    )
                });
                self.finish(&studio, activation.as_deref(), result);
            })
            .map_err(|error| {
                data.session = SessionStatus::Idle;
                format!("could not start the live session thread: {error}")
            })?;
        *running = Some(LiveWorker { token, thread });
        Ok(())
    }

    fn microphone(
        &self,
        token: &CancellationToken,
        clock: Option<&Activation>,
    ) -> Result<(CaptureInput<'static>, Option<DaemonEventMirror>)> {
        let settings = &self.settings;
        if let Some(timer) = clock {
            timer.mark(&timer.requested);
        }
        if let Some(host) = &self.daemon {
            let lease = host.multiplexer().acquire_session(
                MicDeviceKey::new(settings.microphone.clone()),
                MicSessionKind::Studio,
                "Studio",
                settings.mode.label(),
            )?;
            let mirror = (!settings.private).then(|| {
                (
                    lease.session_id(),
                    lease.event_sender(),
                    Arc::clone(host.multiplexer()),
                )
            });
            Ok((
                CaptureInput::from_multiplexed_lease(
                    lease,
                    Some(token.clone()),
                    clock.map(|t| t.start),
                ),
                mirror,
            ))
        } else {
            Ok((
                CaptureInput::device(
                    LiveAudioSource::Microphone,
                    settings.microphone.clone(),
                    None,
                ),
                None,
            ))
        }
    }

    fn run(
        &self,
        studio: &Arc<Mutex<StudioData>>,
        token: &CancellationToken,
        scope: &teamy_cancellation::CancellationScope,
        activation: Option<&Arc<Activation>>,
        prepared: Option<Models>,
        plan: CapturePlan,
    ) -> Result<()> {
        scope.bail_if_cancelled()?;
        if activation.is_some_and(|clock| clock.input_stop.is_cancelled()) {
            return Ok(());
        }
        let (input, mirror) = self.microphone(token, activation.map(AsRef::as_ref))?;
        let target = Arc::clone(studio);
        let telemetry: LiveTelemetrySink = Arc::new(move |event| {
            if let Some((id, sender, mux)) = &mirror {
                mirror_studio_telemetry_to_daemon(*id, sender, mux, &event);
            }
            apply_event(&target, event);
        });
        let store = plan.store.clone();
        let directory = plan.target.clone();
        let _stop = activation.map(|timer| {
            let cancel = timer.input_stop.clone();
            scope.register_listener(move |_| {
                cancel.request_cancel("Studio stopped");
            })
        });
        // In overlay-only mode do not open a late loopback stream or keep
        // collecting it while a slow model consumes the microphone tail.
        let _close_playback = activation.map(|timer| {
            let playback = Arc::clone(&self.playback);
            timer.input_stop.register_listener(move |_| {
                playback.select(crate::live_microphone::PlaybackSelection::Off);
            })
        });
        let mic = if let Some(timer) = activation {
            input.start_at_hotkey(Arc::clone(timer), Arc::clone(&telemetry), plan)?
        } else {
            input
        };
        let (engine, model, cuda, recognition) = match prepared {
            Some(ready) => ready,
            None => self.resolve()?,
        };
        if let Some(timer) = activation {
            timer.mark(&timer.checked);
        }
        studio
            .lock()
            .map_err(|_poison| eyre!("Studio closed during startup"))?
            .word_engine = engine;
        let captures = vec![
            mic,
            CaptureInput::switchable_playback(Arc::clone(&self.playback)),
        ];
        let options = LiveTranscriptionOptions {
            recovery: Some(Arc::clone(&self.recovery)),
            engine,
            cuda,
            chunk_ms: self.settings.chunk_ms,
            keep_recording: self.settings.keep_recording,
            inactivity: None,
            transcript_file: None,
            studio_transcript_dir: directory,
            telemetry: Some(telemetry),
            flush_signal: Some(Arc::clone(&self.flush_signal)),
            rotate_signal: Some(Arc::clone(&self.rotate_signal)),
            utterance_sequence: Some(Arc::clone(&self.utterance_sequence)),
        };
        tracing::info!(
            mode = self.settings.mode.label(),
            "Studio live session starting"
        );
        if let Some(daemon) = &self.daemon {
            run_live_session_with_shared_scheduler(
                &store,
                &model,
                &recognition,
                &options,
                scope,
                captures,
                &mut std::io::sink(),
                daemon.scheduler(),
            )
        } else {
            run_live_session_with_cache(
                &store,
                &model,
                &recognition,
                &options,
                scope,
                captures,
                &mut std::io::sink(),
                Some(self.model_cache.as_ref()),
            )
        }
    }

    fn finish(
        &self,
        studio: &Arc<Mutex<StudioData>>,
        activation: Option<&Activation>,
        result: Result<()>,
    ) {
        self.flush_signal.clear_recorders();
        self.rotate_signal.clear();

        let cached = self.daemon.as_ref().map_or_else(
            || self.model_cache.is_loaded(),
            |host| host.has_loaded_models(),
        );
        if let Ok(mut data) = studio.lock() {
            match result {
                Ok(()) => tracing::info!("Studio live session stopped"),
                Err(error) => {
                    let message = format!("{error:#}");
                    tracing::error!(error = %message, "Studio live session failed");
                    data.last_error = Some(message);
                }
            }
            data.active_transcript = None;
            data.active_detailed_transcript = None;
            data.session = SessionStatus::Idle;
            data.word_previews = Default::default();
            data.saving_text = None;
            data.speech_active = false;
            data.vad_probability = None;
            data.queue.draining = false;
            data.queue.remaining_windows = 0;
            data.settle_model_statuses(cached);
            if let Some(clock) = data.activation.take() {
                clock.ended.store(true, Ordering::Release);
            }
        }
        if let Some(timer) = activation {
            timer.ended.store(true, Ordering::Release);
            timer.report();
        }
    }
}

pub(super) fn playback_selection(
    settings: &SessionSettings,
) -> crate::live_microphone::PlaybackSelection {
    use crate::live_microphone::PlaybackSelection;
    if settings.computer_audio {
        PlaybackSelection::Device(settings.playback.clone())
    } else {
        PlaybackSelection::Off
    }
}
