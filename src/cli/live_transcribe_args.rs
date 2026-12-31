use crate::capture::LiveAudioSource;
use crate::cli::live_transcribe_mode::LiveTranscribeMode;
use crate::cli::output::CliOutput;
use crate::cli::positive_milliseconds::PositiveMilliseconds;
use crate::daemon::DaemonClient;
use crate::daemon::DaemonRequest;
use crate::daemon::MicSessionKind;
use crate::daemon::SessionEvent;
use crate::live_microphone::CaptureInput;
use crate::live_microphone::LiveTranscriptionOptions;
use crate::live_microphone::Recognition;
use crate::live_microphone::transcribe;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::PhoneModelDir;
use crate::paths::PhoneModelDirSelection;
use crate::paths::WhisperModelDir;
use crate::speech::Profile;
use crate::speech::SpeechEngine;
use crate::storage::RecordingStore;
use crate::ui_egui::studio_settings::StudioSettings;
use crate::ui_egui::transcript_directory::TranscriptDirectory;
use arbitrary::Arbitrary;
use eyre::Result;
use eyre::bail;
use facet::Facet;
use figue as args;
use std::path::PathBuf;
use std::time::Duration;
use teamy_cancellation::CancellationScope;

#[derive(Facet, Arbitrary, Debug, Default, PartialEq)]
pub(crate) struct LiveTranscribeArgs {
    /// Stop capture after this many milliseconds; omitted records until Ctrl+C.
    #[facet(args::named)]
    duration_ms: Option<PositiveMilliseconds>,
    /// Maximum audio window in milliseconds; VAD submits pauses sooner (500..30000; default 5000).
    #[facet(args::named)]
    chunk_duration_ms: Option<MicrophoneChunkMilliseconds>,
    /// Override the saved word engine (whisper or tinyasr) for this session.
    #[facet(args::named)]
    engine: Option<SpeechEngine>,
    /// Word model folder. Without --engine this retains the original Whisper override.
    #[facet(args::named)]
    model_dir: Option<String>,
    /// Output mode: words (default), phonemes, or words-and-phonemes.
    #[facet(args::positional, default)]
    #[arbitrary(default)]
    mode: LiveTranscribeMode,
    /// Phone model folder for phonemes or words-and-phonemes.
    #[facet(args::named)]
    phone_model_dir: Option<String>,
    /// Milliseconds of output inactivity before printing ... (default 10000 with words-and-phonemes).
    #[facet(args::named)]
    inactivity_ms: Option<PositiveMilliseconds>,
    /// Keep each recording and intermediate result after successful output.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    keep_recording: bool,
    /// Also write timestamped transcript entries to a new JSON Lines file.
    #[facet(args::named)]
    transcript_file: Option<String>,
    /// Save paired plain/detailed transcripts into the Studio transcript directory (ignored when `--transcript-file` is set).
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub save: bool,
    /// Bypass the resident shared-model daemon and capture directly in this process.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub no_daemon: bool,
}

impl LiveTranscribeArgs {
    fn resolve_models(
        &self,
        home: &AppHome,
        cache: &CacheHome,
        recognition: &Recognition,
    ) -> Result<(SpeechEngine, WhisperModelDir, CudaWhisperOptions)> {
        if recognition.includes_words() {
            Profile::live_words(home, cache, self.engine, self.model_dir.as_deref())
        } else {
            let dir = Profile::optional_vad(home, cache, self.model_dir.as_deref())?;
            Ok((SpeechEngine::Whisper, dir, CudaWhisperOptions::default()))
        }
    }

    pub(crate) fn invoke<const N: usize>(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
        devices: [(LiveAudioSource, Option<String>); N],
    ) -> Result<CliOutput> {
        self.invoke_to(
            app_home,
            cache_home,
            cancellation,
            devices,
            &mut std::io::stdout(),
        )
    }

    pub(crate) fn invoke_to<const N: usize>(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
        devices: [(LiveAudioSource, Option<String>); N],
        output: &mut (dyn std::io::Write + Send),
    ) -> Result<CliOutput> {
        self.invoke_to_with_session(
            app_home,
            cache_home,
            cancellation,
            devices,
            output,
            MicSessionKind::CliListen,
            "CLI listen",
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "live transcription invocation passes homes, cancellation, devices, sink, and session identity explicitly"
    )]
    pub(crate) fn invoke_to_with_session<const N: usize>(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
        devices: [(LiveAudioSource, Option<String>); N],
        output: &mut (dyn std::io::Write + Send),
        session_kind: MicSessionKind,
        session_label: &str,
    ) -> Result<CliOutput> {
        // Keep routing, recording storage and the transcript target on the
        // same privacy snapshot even if settings change during warm-up.
        let settings = StudioSettings::load(app_home)?;
        let private = settings.private;
        let recognition = self.resolve_recognition(app_home)?;
        if self.engine.is_some() && !recognition.includes_words() {
            bail!("--engine requires words or words-and-phonemes");
        }
        let inactivity = self
            .inactivity_ms
            .map(PositiveMilliseconds::duration)
            .or_else(|| {
                (self.mode == LiveTranscribeMode::WordsAndPhonemes)
                    .then_some(Duration::from_secs(10))
            });
        let duration = self.duration_ms.map(PositiveMilliseconds::duration);
        // Fixed captures include a minute for startup/draining; open captures are user-interactive.
        let elapsed_duration_warn_threshold =
            duration.map(|duration| duration.saturating_add(Duration::from_mins(1)));
        let chunk_ms = self.chunk_duration_ms.unwrap_or_default();
        if !self.no_daemon
            && !private
            && devices.len() == 1
            && devices[0].0 == LiveAudioSource::Microphone
            && self.try_via_daemon(
                app_home,
                cache_home,
                cancellation,
                devices[0].1.clone(),
                chunk_ms.get(),
                inactivity,
                output,
                session_kind,
                session_label,
            )?
        {
            tracing::info!("Daemon microphone session stopped cleanly.");
            return Ok(CliOutput::none(elapsed_duration_warn_threshold));
        }
        let (engine, model, cuda) = self.resolve_models(app_home, cache_home, &recognition)?;
        let store = RecordingStore::new(if private {
            app_home.join("private")
        } else {
            app_home.as_ref().to_path_buf()
        });
        self.report_capture_mode(&devices, chunk_ms.get());
        let studio_transcript_dir = resolve_save_transcript_dir(
            self.save,
            self.transcript_file.as_deref(),
            app_home,
            &settings,
        )?;
        let captures = devices
            .into_iter()
            .map(|(source, id)| CaptureInput::device(source, id, duration))
            .collect();
        let remote = if self.no_daemon || private {
            None
        } else {
            crate::daemon::WindowClient::connect(
                app_home,
                Some(cache_home),
                engine,
                &model,
                &recognition,
                cuda,
                cancellation,
            )?
        };
        transcribe(
            &store,
            &model,
            &recognition,
            &LiveTranscriptionOptions {
                engine,
                cuda,
                chunk_ms,
                keep_recording: self.keep_recording,
                inactivity,
                transcript_file: self.transcript_file.map(PathBuf::from),
                studio_transcript_dir,
                telemetry: None,
                flush_signal: None,
                rotate_signal: None,
                recovery: None,
                utterance_sequence: None,
            },
            cancellation,
            captures,
            output,
            remote,
        )?;
        tracing::info!("Capture stopped; all queued transcription drained.");
        Ok(CliOutput::none(elapsed_duration_warn_threshold))
    }

    fn report_capture_mode(&self, devices: &[(LiveAudioSource, Option<String>)], ms: u64) {
        let source_names = match devices {
            [(source, _)] => source.name(),
            _ => "microphone and playback",
        };
        tracing::info!(
            "Transcribing at speech pauses (320 ms quiet), with a {} ms maximum window.",
            ms
        );
        if self.keep_recording {
            tracing::info!(
                "Keeping completed {} recordings; use recording list to find them.",
                source_names
            );
        } else {
            tracing::info!(
                "Completed {} recordings are removed after output; failed or unfinished recordings are retained for recovery.",
                source_names
            );
        }
    }

    fn resolve_recognition(&self, app_home: &AppHome) -> Result<Recognition> {
        let phone_model_dir = self.phone_model_dir.as_deref();
        let recognition = match self.mode {
            LiveTranscribeMode::Words => Recognition::Words,
            LiveTranscribeMode::Phonemes => {
                Recognition::Phonemes(PhoneModelDir::resolve(app_home, phone_model_dir)?)
            }
            LiveTranscribeMode::WordsAndPhonemes => {
                Recognition::WordsAndPhonemes(PhoneModelDir::resolve(app_home, phone_model_dir)?)
            }
        };
        if phone_model_dir.is_some() && !recognition.includes_phonemes() {
            bail!("--phone-model-dir requires phonemes or words-and-phonemes");
        }
        Ok(recognition)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "daemon live listen routing keeps homes, cancellation, endpoint ID, chunk/inactivity settings, session identity, and output writer explicit"
    )]
    fn try_via_daemon(
        &self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
        device_id: Option<String>,
        chunk_duration_ms: u64,
        inactivity: Option<Duration>,
        output: &mut (dyn std::io::Write + Send),
        session_kind: MicSessionKind,
        session_label: &str,
    ) -> Result<bool> {
        if DaemonClient::is_daemon_disabled() {
            return Ok(false);
        }
        let request = DaemonRequest::StartListen {
            device_id,
            mode: self.mode,
            duration_ms: self.duration_ms.map(PositiveMilliseconds::get),
            chunk_duration_ms,
            engine: self.engine,
            model_dir: self
                .model_dir
                .as_deref()
                .map(DaemonClient::caller_path)
                .transpose()?,
            phone_model_dir: self
                .phone_model_dir
                .as_deref()
                .map(DaemonClient::caller_path)
                .transpose()?,
            inactivity_ms: inactivity
                .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
            keep_recording: self.keep_recording,
            transcript_file: self
                .transcript_file
                .as_deref()
                .map(DaemonClient::caller_path)
                .transpose()?,
            save: self.save,
            label: session_label.to_owned(),
            kind: session_kind,
        };
        let mode = self.mode;
        let routed = DaemonClient::stream_listen_blocking(
            app_home,
            cache_home,
            request,
            cancellation,
            |event| write_daemon_session_event(mode, event, output),
        )?;
        if routed && cancellation.is_cancelled() {
            cancellation.bail_if_cancelled()?;
        }
        Ok(routed)
    }
}

fn write_daemon_session_event(
    mode: LiveTranscribeMode,
    event: SessionEvent,
    output: &mut dyn std::io::Write,
) -> Result<()> {
    match event {
        SessionEvent::Utterance { text, phonemes, .. } => {
            match mode {
                LiveTranscribeMode::Words => {
                    if !text.is_empty() {
                        writeln!(output, "{text}")?;
                    }
                }
                LiveTranscribeMode::Phonemes => {
                    if let Some(ipa) = phonemes {
                        writeln!(output, "{ipa}")?;
                    } else if !text.is_empty() {
                        writeln!(output, "{text}")?;
                    }
                }
                LiveTranscribeMode::WordsAndPhonemes => {
                    if let Some(ipa) = phonemes {
                        writeln!(output, "[IPA] {ipa}")?;
                    }
                    if !text.is_empty() {
                        writeln!(output, "{text}")?;
                    }
                }
            }
            output.flush()?;
        }
        SessionEvent::Status { message, .. } if message == "..." => {
            writeln!(output, "...")?;
            output.flush()?;
        }
        SessionEvent::Status { message, .. } if message.starts_with("Pending capture ") => {
            tracing::warn!("Pending live audio or text. Check recording recovery before exiting.");
        }
        SessionEvent::AudioLevel { .. }
        | SessionEvent::Status { .. }
        | SessionEvent::Ended { .. } => {}
    }
    Ok(())
}

fn clean_speaker_label(raw: &str, default: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_control) {
        default.to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn resolve_save_transcript_dir(
    save: bool,
    transcript_file: Option<&str>,
    app_home: &AppHome,
    settings: &StudioSettings,
) -> Result<Option<(PathBuf, [String; 2])>> {
    if !save || transcript_file.is_some() {
        return Ok(None);
    }
    let (home, directory) = if settings.private {
        (
            AppHome(app_home.join("private")),
            TranscriptDirectory::Default,
        )
    } else {
        (app_home.clone(), settings.transcript_directory.clone())
    };
    // Resolve the user's destination now, even if its disk cannot yet
    // create a file. Do not redirect an unavailable custom or private path.
    let dir = match directory.ensure_available(&home) {
        Ok(dir) => dir,
        Err(_) if matches!(directory, TranscriptDirectory::Default) => {
            home.file_path("transcripts")
        }
        Err(error) => match directory {
            TranscriptDirectory::Custom(path) if path.is_absolute() => path,
            _ => return Err(error),
        },
    };
    let labels = [
        clean_speaker_label(&settings.mic_label, "Mic"),
        clean_speaker_label(&settings.system_label, "System"),
    ];
    Ok(Some((dir, labels)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_opt_in_only_resolves_studio_transcript_dir_when_requested_without_transcript_file()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let app_home = AppHome(root.path().to_path_buf());

        let settings = StudioSettings::default();
        // Default (`save = false`) must never resolve or create a transcript directory.
        assert_eq!(
            resolve_save_transcript_dir(false, None, &app_home, &settings)?,
            None
        );
        assert!(!root.path().join("transcripts").exists());

        // Explicit `--transcript-file` suppresses Studio transcript auto-saving even if `--save` is set.
        assert_eq!(
            resolve_save_transcript_dir(true, Some("explicit.jsonl"), &app_home, &settings)?,
            None
        );
        assert!(!root.path().join("transcripts").exists());

        // `--save` without `--transcript-file` resolves and creates the Studio transcript directory.
        let resolved = resolve_save_transcript_dir(true, None, &app_home, &settings)?
            .expect("expected resolved Studio transcript directory");
        assert_eq!(resolved.0, root.path().join("transcripts"));
        assert!(resolved.0.is_dir());
        assert_eq!(resolved.1, ["Mic".to_owned(), "System".to_owned()]);
        Ok(())
    }

    #[test]
    fn private_capture_keeps_its_destination_when_preferences_change() -> Result<()> {
        let root = tempfile::tempdir()?;
        let app_home = AppHome(root.path().join("app"));
        let original = StudioSettings {
            private: true,
            transcript_directory: TranscriptDirectory::Custom(root.path().join("regular")),
            ..StudioSettings::default()
        };
        StudioSettings::default().save(&app_home)?;
        let (dir, _) = resolve_save_transcript_dir(true, None, &app_home, &original)?.unwrap();
        assert_eq!(dir, app_home.join("private").join("transcripts"));
        assert!(!app_home.join("transcripts").exists());
        Ok(())
    }

    #[test]
    fn save_opt_in_honors_custom_studio_directory_and_speaker_labels() -> Result<()> {
        let root = tempfile::tempdir()?;
        let custom_dir = root.path().join("custom-transcripts");
        std::fs::create_dir_all(&custom_dir)?;
        let app_home = AppHome(root.path().join("app"));
        let settings = StudioSettings {
            mic_label: "Host".into(),
            system_label: "Guest".into(),
            transcript_directory: TranscriptDirectory::Custom(custom_dir.clone()),
            ..StudioSettings::default()
        };
        settings.save(&app_home)?;
        let settings = StudioSettings::load(&app_home)?;

        let resolved = resolve_save_transcript_dir(true, None, &app_home, &settings)?
            .expect("expected custom Studio transcript directory");
        assert_eq!(resolved.0, custom_dir);
        assert_eq!(resolved.1, ["Host".to_owned(), "Guest".to_owned()]);
        Ok(())
    }
}
