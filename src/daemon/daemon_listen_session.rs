use super::LiveWordLease;
use super::backlog_job_kind::BacklogJobKind;
use super::daemon_response::DaemonResponse;
use super::daemon_transport::write_json_line;
use super::inference_priority::InferencePriority;
use super::live_window_buffer::LiveWindowBuffer;
use super::mic_session_lease::MicSessionLease;
use super::priority_inference_scheduler::PriorityInferenceScheduler;
use super::session_event::SessionEvent;
use super::shared_model_host::SharedModelHost;
use crate::cli::live_transcribe_args::resolve_save_transcript_dir;
use crate::cli::live_transcribe_mode::LiveTranscribeMode;
use crate::domain::AppState;
use crate::domain::AssetKind;
use crate::domain::Command;
use crate::domain::RecordingId;
use crate::domain::SourceAsset;
use crate::live_microphone::StudioTranscriptFile;
use crate::live_microphone::TranscriptFile;
use crate::live_microphone::TranscriptStream;
use crate::media::AudioProfile;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::PhoneModelDir;
use crate::paths::PhoneModelDirSelection;
use crate::speech::Profile;
use crate::speech::SpeechEngine;
use crate::storage::RecordingStore;
use crate::workflow::TranscriptionOptions;
use crate::workflow::prepare_recording;
use chrono::DateTime;
use chrono::SecondsFormat;
use chrono::Utc;
use eyre::Result;
use eyre::bail;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationScope;
use teamy_cancellation::CancellationToken;
use tokio::io::AsyncWrite;
use tokio::sync::broadcast::error::RecvError;

/// Options and runtime state for one multiplexed live microphone session hosted by the daemon.
#[derive(Debug)]
pub(crate) struct DaemonListenSession {
    pub(crate) mode: LiveTranscribeMode,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) chunk_duration_ms: u64,
    pub(crate) engine: Option<SpeechEngine>,
    pub(crate) model_dir: Option<String>,
    pub(crate) phone_model_dir: Option<String>,
    pub(crate) keep_recording: bool,
    pub(crate) transcript_file: Option<String>,
    pub(crate) save: bool,
    pub(crate) label: String,
}

impl DaemonListenSession {
    /// Validate options and resolve models before acquiring a microphone lease.
    ///
    /// # Errors
    ///
    /// Returns an error if options conflict or required models are missing.
    pub(crate) fn validate(
        &self,
        app_home: &AppHome,
        cache_home: &CacheHome,
    ) -> Result<(Option<TranscriptionOptions>, Option<PhoneModelDir>)> {
        let includes_words = matches!(
            self.mode,
            LiveTranscribeMode::Words | LiveTranscribeMode::WordsAndPhonemes
        );
        let includes_phonemes = matches!(
            self.mode,
            LiveTranscribeMode::Phonemes | LiveTranscribeMode::WordsAndPhonemes
        );
        if self.phone_model_dir.is_some() && !includes_phonemes {
            bail!("--phone-model-dir requires phonemes or words-and-phonemes");
        }
        let words = if includes_words {
            let profile =
                Profile::resolve(app_home, cache_home, self.engine, self.model_dir.as_deref())?;
            profile.validate()?;
            Some(TranscriptionOptions {
                engine: profile.engine,
                cuda: profile.cuda()?,
                model_dir: profile.dir,
                max_decode_tokens: 448,
                chunk_duration_us: None,
                profile: AudioProfile::Original,
            })
        } else {
            if self.engine.is_some() {
                bail!("--engine requires words or words-and-phonemes");
            }
            None
        };
        let phone_dir = if includes_phonemes {
            Some(PhoneModelDir::resolve(
                app_home,
                self.phone_model_dir.as_deref(),
            )?)
        } else {
            None
        };
        Ok((words, phone_dir))
    }

    /// Drive a leased live session until duration elapses, cancellation fires, or IPC closes.
    ///
    /// # Errors
    ///
    /// Returns an error on fatal I/O, transcript persistence, or inference failures.
    #[expect(
        clippy::too_many_arguments,
        reason = "live session coordinates lease, writer, homes, models, scheduler, and cancellation explicitly"
    )]
    pub(crate) async fn run<W>(
        self,
        mut lease: MicSessionLease,
        writer: &mut W,
        app_home: &AppHome,
        word_lease: Option<LiveWordLease>,
        phone_dir: Option<PhoneModelDir>,
        scheduler: &Arc<PriorityInferenceScheduler<SharedModelHost>>,
        daemon_cancel: &CancellationToken,
    ) -> Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let (mut transcript_file, mut studio_transcript_file) =
            self.open_transcript_files(app_home)?;
        publish_opened_transcript_paths(
            &lease,
            transcript_file.as_ref(),
            studio_transcript_file.as_ref(),
        );
        let deadline = self
            .duration_ms
            .map(|ms| Instant::now() + Duration::from_millis(ms));
        let store = RecordingStore::new(app_home.as_ref());
        let session_id = lease.session_id().to_string();
        let source_label = format!("{} ({})", self.label, lease.device_key());
        let session_token = lease.cancellation_token().clone();
        let mut window_buffer = LiveWindowBuffer::new(self.chunk_duration_ms);
        #[cfg(feature = "tinyasr-cpu")]
        window_buffer.configure_detector(word_lease.as_ref());
        let words = word_lease.as_ref().map(|guard| &guard.options);
        let mut level_state = (0.0_f32, 0.0_f64, 0_usize, Instant::now());

        loop {
            if session_token.is_cancelled() || daemon_cancel.is_cancelled() {
                break;
            }
            let wait_limit = deadline.map_or(Duration::from_millis(50), |limit| {
                limit
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50))
            });
            if deadline.is_some_and(|limit| Instant::now() >= limit) {
                break;
            }
            match tokio::time::timeout(wait_limit, lease.audio_receiver_mut().recv()).await {
                Ok(Ok(chunk)) => {
                    maybe_emit_audio_level(&lease, &session_id, &chunk.samples, &mut level_state);
                    window_buffer.push(&chunk)?;
                }
                Ok(Err(RecvError::Lagged(skipped))) => {
                    tracing::warn!(session_id = %session_id, skipped, "Live session lagged behind mic broadcast");
                }
                Ok(Err(RecvError::Closed)) => break,
                Err(_timeout) => {}
            }
            if let Some((started_at, sample_rate, captured)) =
                window_buffer.take_ready(self.keep_recording)
                && !self
                    .emit_captured_window(
                        &store,
                        words,
                        phone_dir.as_ref(),
                        &session_id,
                        &source_label,
                        started_at,
                        sample_rate,
                        captured,
                        scheduler,
                        &session_token,
                        &lease,
                        writer,
                        transcript_file.as_mut(),
                        studio_transcript_file.as_mut(),
                    )
                    .await?
            {
                break;
            }
        }

        // Drain any remaining buffered speech when ending naturally (for example duration elapsed),
        // skipping drain on explicit stop/shutdown so the lease releases immediately.
        if !session_token.is_cancelled()
            && !daemon_cancel.is_cancelled()
            && let Some((started_at, sample_rate, remaining)) =
                window_buffer.take_all(self.keep_recording)
        {
            let drain_token = CancellationToken::new();
            let _ = self
                .emit_captured_window(
                    &store,
                    words,
                    phone_dir.as_ref(),
                    &session_id,
                    &source_label,
                    started_at,
                    sample_rate,
                    remaining,
                    scheduler,
                    &drain_token,
                    &lease,
                    writer,
                    transcript_file.as_mut(),
                    studio_transcript_file.as_mut(),
                )
                .await?;
        }

        if let Some(journal) = studio_transcript_file {
            journal.finish_or_warn();
        }
        let _ = write_json_line(writer, &DaemonResponse::StreamCompleted).await;
        lease.release("session completed");
        Ok(())
    }

    fn open_transcript_files(
        &self,
        app_home: &AppHome,
    ) -> Result<(Option<TranscriptFile>, Option<StudioTranscriptFile>)> {
        let transcript_file = self
            .transcript_file
            .as_deref()
            .map(|path| TranscriptFile::create(std::path::Path::new(path)))
            .transpose()?;
        let studio_transcript_file =
            resolve_save_transcript_dir(self.save, self.transcript_file.as_deref(), app_home)?
                .map(|(dir, labels)| StudioTranscriptFile::create_in_dir(&dir, Utc::now(), labels))
                .transpose()?;
        Ok((transcript_file, studio_transcript_file))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "window emission coordinates recording store, models, scheduler, lease, IPC writer, and transcript files explicitly"
    )]
    async fn emit_captured_window<W>(
        &self,
        store: &RecordingStore,
        words: Option<&Arc<TranscriptionOptions>>,
        phone_dir: Option<&PhoneModelDir>,
        session_id: &str,
        source_label: &str,
        started_at: DateTime<Utc>,
        sample_rate: u32,
        samples: Vec<f32>,
        scheduler: &Arc<PriorityInferenceScheduler<SharedModelHost>>,
        token: &CancellationToken,
        lease: &MicSessionLease,
        writer: &mut W,
        transcript_file: Option<&mut TranscriptFile>,
        studio_transcript_file: Option<&mut StudioTranscriptFile>,
    ) -> Result<bool>
    where
        W: AsyncWrite + Unpin,
    {
        let Some(event) = transcribe_live_window(
            store,
            words,
            phone_dir,
            self.mode,
            self.keep_recording,
            session_id,
            source_label,
            started_at,
            sample_rate,
            samples,
            scheduler,
            token,
        )
        .await?
        else {
            return Ok(true);
        };
        record_persisted_utterance(
            &event,
            started_at,
            self.mode,
            transcript_file,
            studio_transcript_file,
        )?;
        lease.emit_event(event.clone());
        Ok(
            write_json_line(writer, &DaemonResponse::SessionEvent { event })
                .await
                .is_ok(),
        )
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "live utterance scheduling passes recording store, model paths, window PCM, and scheduler explicitly"
)]
async fn transcribe_live_window(
    store: &RecordingStore,
    words: Option<&Arc<TranscriptionOptions>>,
    phone_dir: Option<&PhoneModelDir>,
    mode: LiveTranscribeMode,
    keep_recording: bool,
    session_id: &str,
    source_label: &str,
    started_at: DateTime<Utc>,
    sample_rate: u32,
    samples: Vec<f32>,
    scheduler: &Arc<PriorityInferenceScheduler<SharedModelHost>>,
    cancel_token: &CancellationToken,
) -> Result<Option<SessionEvent>> {
    let store_owned = RecordingStore::new(store.root());
    let words_owned = words.map(Arc::clone);
    let phone_dir_owned = phone_dir.cloned();
    let session_id_owned = session_id.to_owned();
    let (_job_id, result_rx) = scheduler.submit(
        InferencePriority::Live,
        BacklogJobKind::LiveUtterance,
        source_label.to_owned(),
        cancel_token.clone(),
        move |model_host, scope| {
            run_live_window_inference(
                model_host,
                &store_owned,
                words_owned.as_ref(),
                phone_dir_owned.as_ref(),
                mode,
                keep_recording,
                &session_id_owned,
                started_at,
                sample_rate,
                &samples,
                scope,
            )
        },
    )?;

    tokio::task::spawn_blocking(move || {
        result_rx
            .recv()
            .map_err(|_error| eyre::eyre!("daemon inference worker stopped"))?
    })
    .await
    .map_err(|error| eyre::eyre!("daemon live inference task failed: {error}"))?
}

#[expect(
    clippy::too_many_arguments,
    reason = "window inference writes PCM, runs Whisper/PhoneticXeus on SharedModelHost, and cleans up explicitly"
)]
fn run_live_window_inference(
    model_host: &mut SharedModelHost,
    store: &RecordingStore,
    words: Option<&Arc<TranscriptionOptions>>,
    phone_dir: Option<&PhoneModelDir>,
    mode: LiveTranscribeMode,
    keep_recording: bool,
    session_id: &str,
    started_at: DateTime<Utc>,
    sample_rate: u32,
    samples: &[f32],
    cancellation: &CancellationScope,
) -> Result<Option<SessionEvent>> {
    cancellation.bail_if_cancelled()?;
    let id = RecordingId::new();
    let wav_path = store.recording_dir(id).join("source/microphone.wav");
    if let Some(parent) = wav_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_mono_wav(&wav_path, sample_rate, samples)?;
    let source = SourceAsset::new(AssetKind::MicrophoneRecording, &wav_path)?;
    let mut state = AppState::new();
    store.apply_command(
        &mut state,
        Command::CreateRecording {
            recording_id: id,
            source,
        },
    )?;
    store.apply_command(&mut state, Command::StartRecording { recording_id: id })?;
    crate::recording_cleanup::mark_pending(store, id)?;
    store.apply_command(&mut state, Command::CompleteRecording { recording_id: id })?;
    let prepared = prepare_recording(store, id)?;

    let phonemes = if let Some(phone_dir) = phone_dir {
        let chunks =
            model_host.recognize_phones(phone_dir, &prepared.normalized_path, cancellation)?;
        let ipa = chunks
            .into_iter()
            .map(|chunk| chunk.ipa)
            .filter(|ipa| !ipa.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        (!ipa.is_empty()).then_some(ipa)
    } else {
        None
    };

    let words = if matches!(
        mode,
        LiveTranscribeMode::Words | LiveTranscribeMode::WordsAndPhonemes
    ) {
        let options = words.ok_or_else(|| eyre::eyre!("live word engine was not reserved"))?;
        let report =
            model_host.transcribe_words(store, id, (**options).clone(), false, cancellation)?;
        report
            .chunks
            .into_iter()
            .map(|chunk| chunk.text.trim().to_owned())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        String::new()
    };

    if keep_recording {
        crate::recording_cleanup::acknowledge(store, id)?;
    } else {
        let _ = crate::recording_cleanup::remove_completed_capture(store, id);
    }

    if words.is_empty() && phonemes.is_none() {
        return Ok(None);
    }
    Ok(Some(SessionEvent::Utterance {
        session_id: session_id.to_owned(),
        timestamp: started_at.to_rfc3339_opts(SecondsFormat::Millis, true),
        text: words,
        phonemes,
        is_playback: false,
    }))
}

fn publish_opened_transcript_paths(
    lease: &MicSessionLease,
    transcript_file: Option<&TranscriptFile>,
    studio_transcript_file: Option<&StudioTranscriptFile>,
) {
    let (plain_path, detailed_path) = if let Some(studio_file) = studio_transcript_file {
        (
            Some(studio_file.paths().plain.display().to_string()),
            Some(studio_file.paths().detailed.display().to_string()),
        )
    } else if let Some(explicit) = transcript_file {
        (None, Some(explicit.path().display().to_string()))
    } else {
        (None, None)
    };
    lease.set_transcript_paths(plain_path, detailed_path);
}

fn maybe_emit_audio_level(
    lease: &MicSessionLease,
    session_id: &str,
    samples: &[f32],
    state: &mut (f32, f64, usize, Instant),
) {
    let (level_peak, level_sq_sum, level_samples, last_level_emit) = state;
    if !lease.has_attuned_subscribers() {
        *level_peak = 0.0;
        *level_sq_sum = 0.0;
        *level_samples = 0;
        return;
    }
    for &sample in samples {
        if sample.is_finite() {
            let abs = sample.abs();
            if abs > *level_peak {
                *level_peak = abs;
            }
            let value = f64::from(sample);
            *level_sq_sum += value * value;
            *level_samples += 1;
        }
    }
    if last_level_emit.elapsed() >= Duration::from_millis(33) && *level_samples > 0 {
        #[expect(
            clippy::cast_precision_loss,
            reason = "small per-33ms sample count fits accurately in f64"
        )]
        let rms = (*level_sq_sum / *level_samples as f64).sqrt();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "clamped RMS in [0.0, 1.0] fits in f32"
        )]
        let rms_f32 = rms.clamp(0.0, 1.0) as f32;
        lease.emit_event(SessionEvent::AudioLevel {
            session_id: session_id.to_owned(),
            peak_permille: amplitude_to_permille(*level_peak),
            rms_permille: amplitude_to_permille(rms_f32),
        });
        *level_peak = 0.0;
        *level_sq_sum = 0.0;
        *level_samples = 0;
        *last_level_emit = Instant::now();
    }
}

fn amplitude_to_permille(value: f32) -> u16 {
    let clamped = if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped [0.0, 1.0] * 1000 fits in 0..=1000 u16"
    )]
    let permille = (clamped * 1000.0).round() as u16;
    permille.min(1000)
}

fn write_mono_wav(path: &std::path::Path, sample_rate: u32, samples: &[f32]) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: sample_rate.max(8_000),
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for &sample in samples {
        writer.write_sample(sample)?;
    }
    writer.finalize()?;
    Ok(())
}

fn record_persisted_utterance(
    event: &SessionEvent,
    started_at: DateTime<Utc>,
    mode: LiveTranscribeMode,
    transcript_file: Option<&mut TranscriptFile>,
    studio_transcript_file: Option<&mut StudioTranscriptFile>,
) -> Result<()> {
    let SessionEvent::Utterance { text, phonemes, .. } = event else {
        return Ok(());
    };
    if let Some(file) = transcript_file {
        let (phoneme_stream, word_stream) = if mode == LiveTranscribeMode::WordsAndPhonemes {
            (TranscriptStream::Phonemes, TranscriptStream::Words)
        } else {
            (TranscriptStream::Unnumbered, TranscriptStream::Unnumbered)
        };
        if let Some(ipa) = phonemes {
            file.write_entry(started_at, None, phoneme_stream, ipa)?;
        }
        if !text.is_empty() {
            file.write_entry(started_at, None, word_stream, text)?;
        }
    }
    if let Some(file) = studio_transcript_file {
        let word_slice: &[&str] = if text.is_empty() {
            &[]
        } else {
            &[text.as_str()]
        };
        let phoneme_arr;
        let phoneme_slice: &[&str] = match phonemes.as_deref() {
            Some(ipa) => {
                phoneme_arr = [ipa];
                &phoneme_arr
            }
            None => &[],
        };
        file.write_chunk(started_at, 0, None, phoneme_slice, word_slice, None)?;
    }
    Ok(())
}
