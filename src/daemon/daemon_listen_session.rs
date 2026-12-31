use super::LiveWordLease;
use super::daemon_response::DaemonResponse;
use super::daemon_transport::write_json_line;
use super::live_window_buffer::LiveWindowBuffer;
use super::mic_session_lease::MicSessionLease;
use super::priority_inference_scheduler::PriorityInferenceScheduler;
use super::session_event::SessionEvent;
use super::shared_model_host::SharedModelHost;
use crate::capture::LiveAudioSource;
use crate::cli::live_transcribe_args::resolve_save_transcript_dir;
use crate::cli::live_transcribe_mode::LiveTranscribeMode;
use crate::live_microphone::recovery::CapturePlan;
use crate::live_microphone::recovery::Journal;
use crate::live_microphone::recovery::RecoveryQueue;
use crate::media::AudioProfile;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::PhoneModelDir;
use crate::paths::PhoneModelDirSelection;
use crate::speech::Profile;
use crate::speech::SpeechEngine;
use crate::storage::RecordingStore;
use crate::ui_egui::studio_settings::StudioSettings;
use crate::workflow::TranscriptionOptions;
use chrono::DateTime;
use chrono::SecondsFormat;
use chrono::Utc;
use eyre::Result;
use eyre::bail;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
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

    pub(super) fn capture_plan(
        &self,
        app_home: &AppHome,
        settings: &StudioSettings,
        recovery: &Arc<RecoveryQueue>,
        words: bool,
        phones: bool,
    ) -> Result<CapturePlan> {
        eyre::ensure!(
            !recovery.high(),
            "recovery memory high. Flush before starting another session"
        );
        Ok(CapturePlan {
            queue: Arc::clone(recovery),
            store: RecordingStore::new(app_home.as_ref()),
            keep: self.keep_recording,
            words,
            phones,
            session: uuid::Uuid::new_v4(),
            target: resolve_save_transcript_dir(
                self.save,
                self.transcript_file.as_deref(),
                app_home,
                settings,
            )?,
            sequence: Arc::new(AtomicU64::new(1)),
        })
    }

    /// Drive a leased live session until duration elapses, cancellation fires, or IPC closes.
    ///
    /// # Errors
    ///
    /// Returns an error on admission failure, broadcast overrun, or an
    /// incomplete save. Accepted windows remain with the daemon.
    #[expect(
        clippy::too_many_arguments,
        reason = "live session coordinates lease, writer, capture plan, models, scheduler and cancellation"
    )]
    pub(crate) async fn run<W>(
        self,
        mut lease: MicSessionLease,
        writer: &mut W,
        plan: CapturePlan,
        word_lease: Option<LiveWordLease>,
        phone_dir: Option<PhoneModelDir>,
        scheduler: &Arc<PriorityInferenceScheduler<SharedModelHost>>,
        daemon_cancel: &CancellationToken,
    ) -> Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let plan = Arc::new(plan);
        let recovery = &plan.queue;
        let journal = plan.open(
            Utc::now(),
            self.transcript_file.as_deref().map(std::path::Path::new),
        )?;
        publish_opened_transcript_paths(&lease, journal.as_ref());
        let deadline = self
            .duration_ms
            .map(|ms| Instant::now() + Duration::from_millis(ms));
        let session_id = lease.session_id().to_string();
        let mut window_buffer = LiveWindowBuffer::new(self.chunk_duration_ms);
        #[cfg(feature = "tinyasr-cpu")]
        window_buffer.configure_detector(word_lease.as_ref());
        let words = word_lease.as_ref().map(|guard| &guard.options);
        let mut level_state = (0.0_f32, 0.0_f64, 0_usize, Instant::now());

        let mut failure = None;
        let mut draining = false;
        loop {
            if !draining {
                match receive_packet(
                    &mut lease,
                    &session_id,
                    &mut window_buffer,
                    &mut level_state,
                    deadline,
                    daemon_cancel,
                )
                .await
                {
                    Ok(more) => draining = !more,
                    Err(error) => {
                        failure = Some(error);
                        draining = true;
                    }
                }
            }
            // Cancellation stops new input. Never drop the already accepted
            // tail, even when the original IPC reader has gone away.
            let window = if draining {
                window_buffer.take_all(self.keep_recording)
            } else {
                window_buffer.take_ready(self.keep_recording)
            };
            if let Some(window) = window {
                match emit_window(
                    &plan,
                    words,
                    phone_dir.as_ref(),
                    &session_id,
                    window,
                    scheduler,
                    &lease,
                    writer,
                    journal.as_ref(),
                )
                .await
                {
                    Ok(connected) => {
                        draining |= !connected || recovery.high();
                    }
                    Err(error) => {
                        failure = Some(error);
                        draining = true;
                    }
                }
            } else if draining {
                break;
            }
        }
        plan.close(journal.as_ref());
        lease.release("session completed");
        if let Some(error) = failure {
            return Err(error);
        }
        eyre::ensure!(
            !recovery.high(),
            "Capture stopped at the recovery high-water mark. Run recording recovery before starting again."
        );
        eyre::ensure!(
            !recovery.pending_session(plan.session)
                && journal
                    .as_ref()
                    .is_none_or(|j| j.lock().is_ok_and(|j| !j.pending())),
            "Session has pending recognition or files in daemon memory. Run recording recovery before exiting."
        );
        let _ = write_json_line(writer, &DaemonResponse::StreamCompleted).await;
        Ok(())
    }
}

async fn receive_packet(
    lease: &mut MicSessionLease,
    session_id: &str,
    window_buffer: &mut LiveWindowBuffer,
    level_state: &mut (f32, f64, usize, Instant),
    deadline: Option<Instant>,
    daemon_cancel: &CancellationToken,
) -> Result<bool> {
    if lease.cancellation_token().is_cancelled() || daemon_cancel.is_cancelled() {
        return Ok(false);
    }
    let wait_limit = deadline.map_or(Duration::from_millis(50), |limit| {
        limit
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(50))
    });
    if wait_limit.is_zero() {
        return Ok(false);
    }
    match tokio::time::timeout(wait_limit, lease.audio_receiver_mut().recv()).await {
        Ok(Ok(chunk)) => {
            maybe_emit_audio_level(lease, session_id, &chunk.samples, level_state);
            window_buffer.push(&chunk)?;
        }
        Ok(Err(RecvError::Lagged(skipped))) => {
            bail!(
                "Microphone broadcast overrun ({skipped} packets). Capture stopped. Earlier accepted audio was drained."
            );
        }
        Ok(Err(RecvError::Closed)) => return Ok(false),
        Err(_timeout) => return Ok(!lease.device_stopped()?),
    }
    Ok(true)
}

#[expect(
    clippy::too_many_arguments,
    reason = "one lease, PCM window, model owner, IPC writer and journal"
)]
async fn emit_window<W: AsyncWrite + Unpin>(
    plan: &Arc<CapturePlan>,
    words: Option<&Arc<TranscriptionOptions>>,
    phone_dir: Option<&PhoneModelDir>,
    session_id: &str,
    (at, rate, samples): (DateTime<Utc>, u32, Vec<f32>),
    scheduler: &Arc<PriorityInferenceScheduler<SharedModelHost>>,
    lease: &MicSessionLease,
    writer: &mut W,
    journal: Option<&Arc<Mutex<Journal>>>,
) -> Result<bool> {
    let mut connected = true;
    // A callback can straddle the 30-second decode limit. Keep every sample.
    for (index, part) in samples.chunks(usize::try_from(rate)? * 30).enumerate() {
        let started = at + chrono::TimeDelta::seconds(i64::try_from(index)? * 30);
        let row = plan.admit(LiveAudioSource::Microphone, started, rate, part.to_vec())?;
        row.bind(journal, None)?;
        let scheduler = Arc::clone(scheduler);
        let work = Arc::clone(&row);
        let options = words.map(|options| (**options).clone());
        let phones = phone_dir.cloned();
        // Dropping an async task does not stop a running blocking closure.
        // Keep the interruption guard alive until both streams have published.
        let session_guard = Arc::clone(plan);
        let result = tokio::task::spawn_blocking(move || {
            let _session = session_guard;
            crate::live_microphone::recognize_shared(scheduler, &work, options, phones.as_ref())
        })
        .await?;
        let (text, ipa) = result.text();
        // Subscriber display and stdout never wait on the filesystem.
        if !text.is_empty() || !ipa.is_empty() {
            let event = SessionEvent::Utterance {
                session_id: session_id.to_owned(),
                timestamp: started.to_rfc3339_opts(SecondsFormat::Millis, true),
                text,
                phonemes: (!ipa.is_empty()).then_some(ipa),
                is_playback: false,
            };
            lease.emit_event(event.clone());
            connected &= write_json_line(writer, &DaemonResponse::SessionEvent { event })
                .await
                .is_ok();
        }
        if !connected {
            row.preserve.store(true, Ordering::Release);
        }
        let work = Arc::clone(&row);
        let session_guard = Arc::clone(plan);
        tokio::task::spawn_blocking(move || {
            let _session = session_guard;
            work.complete(result);
        })
        .await?;
        if !row.saved() {
            let event = SessionEvent::Status {
                session_id: session_id.to_owned(),
                message: format!(
                    "Pending capture {}. Use recording recovery for recognition and save status.",
                    row.id
                ),
            };
            lease.emit_event(event.clone());
            connected &= write_json_line(writer, &DaemonResponse::SessionEvent { event })
                .await
                .is_ok();
        }
        plan.queue.sweep();
        publish_opened_transcript_paths(lease, journal);
    }
    Ok(connected)
}

fn publish_opened_transcript_paths(lease: &MicSessionLease, journal: Option<&Arc<Mutex<Journal>>>) {
    let Some(file) = journal else { return };
    let j = file
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(paths) = j.paths() {
        lease.set_transcript_paths(
            Some(paths.plain.display().to_string()),
            Some(paths.detailed.display().to_string()),
        );
    } else if let Some(path) = j.explicit_path() {
        lease.set_transcript_paths(None, Some(path.display().to_string()));
    }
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

#[cfg(test)]
mod failure_tests {
    use super::*;

    #[tokio::test]
    async fn daemon_listen_drains_before_reporting_a_failed_master() -> Result<()> {
        let mut lease = crate::daemon::failing_lease()?;
        let mut window = LiveWindowBuffer::new(5000);
        let mut level = (0.0, 0.0, 0, Instant::now());
        let deadline = Instant::now() + Duration::from_secs(3);
        let cancellation = CancellationToken::new();
        let error = loop {
            match receive_packet(
                &mut lease,
                "fixture",
                &mut window,
                &mut level,
                Some(deadline),
                &cancellation,
            )
            .await
            {
                Ok(true) => {}
                Ok(false) => return Err(eyre::eyre!("failed master ended without its cause")),
                Err(reason) => break reason,
            }
        };
        assert!(error.to_string().contains("synthetic device disconnected"));
        assert_eq!(window.take_all(true).unwrap().2, vec![0.25; 160]);
        Ok(())
    }
}
