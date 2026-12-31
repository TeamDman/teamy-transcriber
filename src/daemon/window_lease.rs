//! Caller-owned captures only send IDs for regular, finalized windows.
//! Never acquire a device or accept arbitrary audio paths on this connection.
use super::BacklogJobKind;
use super::DaemonResponse;
use super::InferencePriority;
use super::LiveWordLease;
use super::PriorityInferenceScheduler;
use super::SharedModelHost;
use crate::cli::recording::transcribe::RecordingTranscribeReport;
use crate::domain::RecordingId;
use crate::media::AudioProfile;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::PhoneModelDir;
use crate::paths::PhoneModelDirSelection;
use crate::speech::Profile;
use crate::speech::SpeechEngine;
use crate::storage::RecordingStore;
use crate::workflow::TranscriptionOptions;
use crate::workflow::audio_path_for_profile;
use eyre::Result;
use eyre::ensure;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use teamy_cancellation::CancellationToken;

/// Scoped to the IPC connection so EOF during capture releases the pin.
pub(super) struct WindowLease {
    words: Option<LiveWordLease>,
    phones: Option<PhoneModelDir>,
    active: Arc<AtomicUsize>,
}

impl Drop for WindowLease {
    fn drop(&mut self) {
        drop(self.words.take());
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

impl WindowLease {
    #[expect(
        clippy::too_many_arguments,
        reason = "explicit caller packages, host roots, cancellation and ownership counter"
    )]
    pub(super) async fn open(
        home: &AppHome,
        cache: &CacheHome,
        engine: Option<SpeechEngine>,
        model_dir: Option<&str>,
        phone_model_dir: Option<&str>,
        cuda: Option<super::WindowCuda>,
        scheduler: Arc<PriorityInferenceScheduler<SharedModelHost>>,
        token: CancellationToken,
        active: Arc<AtomicUsize>,
    ) -> Result<Self> {
        ensure!(
            engine.is_some() || phone_model_dir.is_some(),
            "choose words or phonemes"
        );
        ensure!(
            engine.is_some() == model_dir.is_some(),
            "an explicit word package is required"
        );
        ensure!(
            cuda.is_some() == (engine == Some(SpeechEngine::Whisper)),
            "only Whisper window streams require CUDA options"
        );
        let cuda = cuda
            .map(CudaWhisperOptions::try_from)
            .transpose()?
            .unwrap_or_default();
        let phones = phone_model_dir
            .map(|dir| PhoneModelDir::resolve(home, Some(dir)))
            .transpose()?;
        let words = if let Some(engine) = engine {
            let profile = Profile::resolve(home, cache, Some(engine), model_dir)?;
            Some(
                tokio::task::spawn_blocking(move || {
                    profile.validate()?;
                    let selected = TranscriptionOptions {
                        engine,
                        cuda,
                        model_dir: profile.dir,
                        max_decode_tokens: 448,
                        chunk_duration_us: None,
                        profile: AudioProfile::Original,
                    };
                    LiveWordLease::acquire(&scheduler, selected, token)
                })
                .await??,
            )
        } else {
            None
        };
        active.fetch_add(1, Ordering::AcqRel);
        Ok(Self {
            words,
            phones,
            active,
        })
    }

    pub(super) async fn recognize_pcm(
        &self,
        scheduler: &PriorityInferenceScheduler<SharedModelHost>,
        token: CancellationToken,
        id: RecordingId,
        phonemes: bool,
        audio: super::PcmFrame,
    ) -> Result<DaemonResponse> {
        let options = self.words.as_ref().map(|lease| Arc::clone(&lease.options));
        let phones = self.phones.clone();
        ensure!(
            if phonemes {
                phones.is_some()
            } else {
                options.is_some()
            },
            "unreserved recognition stream"
        );
        let (_, rx) = scheduler.submit(
            InferencePriority::Live,
            BacklogJobKind::LiveUtterance,
            "Local PCM window",
            token,
            move |host, scope| {
                scope.bail_if_cancelled()?;
                let pcm = audio.decode()?;
                if phonemes {
                    let dir = phones.ok_or_else(|| eyre::eyre!("phonemes not requested"))?;
                    let chunks = host.window_phones(&dir, pcm, scope)?;
                    Ok(DaemonResponse::WindowPhonemes {
                        recording_id: id,
                        chunks,
                    })
                } else {
                    let opt = options.ok_or_else(|| eyre::eyre!("words not requested"))?;
                    let result = host.window_words(&opt, &pcm, scope)?;
                    Ok(DaemonResponse::DecodedWords {
                        recording_id: id,
                        result,
                    })
                }
            },
        )?;
        tokio::task::spawn_blocking(move || rx.recv()).await??
    }

    pub(super) async fn recognize(
        &self,
        home: &AppHome,
        scheduler: &PriorityInferenceScheduler<SharedModelHost>,
        token: CancellationToken,
        id: RecordingId,
        phonemes: bool,
    ) -> Result<DaemonResponse> {
        let store = RecordingStore::new(home.as_ref());
        let options = self.words.as_ref().map(|lease| Arc::clone(&lease.options));
        let phones = self.phones.clone();
        let (_, rx) = scheduler.submit(
            InferencePriority::Live,
            BacklogJobKind::LiveUtterance,
            "Local capture window",
            token,
            move |host, scope| {
                scope.bail_if_cancelled()?;
                let dir = store.recording_dir(id);
                ensure!(
                    dir.join(".capture-pending").is_file(),
                    "not a pending capture window"
                );
                let path = audio_path_for_profile(&store, id, AudioProfile::Original);
                let expected = store
                    .root()
                    .canonicalize()?
                    .join("recordings")
                    .join(id.to_string())
                    .join("audio")
                    .join("normalized-16khz-mono.wav");
                ensure!(
                    path.canonicalize()? == expected,
                    "unexpected capture location"
                );
                if phonemes {
                    let dir = phones
                        .as_ref()
                        .ok_or_else(|| eyre::eyre!("phonemes not requested"))?;
                    let chunks = host.recognize_phones(dir, &path, scope)?;
                    Ok(DaemonResponse::WindowPhonemes {
                        recording_id: id,
                        chunks,
                    })
                } else {
                    let opt = options.ok_or_else(|| eyre::eyre!("words not requested"))?;
                    let report = host.transcribe_words(&store, id, (*opt).clone(), false, scope)?;
                    Ok(DaemonResponse::RecordingResult {
                        report: Box::new(RecordingTranscribeReport::from_report(id, report)),
                    })
                }
            },
        )?;
        tokio::task::spawn_blocking(move || rx.recv()).await??
    }
}
