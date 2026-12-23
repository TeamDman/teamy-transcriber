use crate::capture::LiveAudioSource;
use crate::cli::cuda_whisper_options::resolve_cuda_whisper_options;
use crate::cli::live_transcribe_mode::LiveTranscribeMode;
use crate::cli::output::CliOutput;
use crate::cli::positive_milliseconds::PositiveMilliseconds;
use crate::live_microphone::CaptureInput;
use crate::live_microphone::LiveTranscriptionOptions;
use crate::live_microphone::Recognition;
use crate::live_microphone::transcribe;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::native_whisper::selection::validate_prepared;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::PhoneModelDir;
use crate::paths::PhoneModelDirSelection;
use crate::paths::WhisperModelDir;
use crate::storage::RecordingStore;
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
    /// Whisper package; in phone mode this supplies only the VAD weights.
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
}

impl LiveTranscribeArgs {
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
        let model = self.model_dir.map_or_else(
            || WhisperModelDir::resolve(app_home, cache_home),
            |path| Ok(WhisperModelDir::from(PathBuf::from(path))),
        )?;
        if recognition.includes_words() {
            validate_prepared(&model)?;
        }
        let store = RecordingStore::new(app_home.as_ref());
        let source_names = match devices.as_slice() {
            [(source, _)] => source.name(),
            _ => "microphone and playback",
        };
        tracing::info!(
            "Transcribing at speech pauses (320 ms quiet), with a {} ms maximum window.",
            chunk_ms.get()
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
        let captures = devices
            .into_iter()
            .map(|(source, id)| CaptureInput::device(source, id, duration))
            .collect();
        transcribe(
            &store,
            &model,
            &recognition,
            &LiveTranscriptionOptions {
                cuda: if recognition.includes_words() {
                    resolve_cuda_whisper_options()?
                } else {
                    CudaWhisperOptions::default()
                },
                chunk_ms,
                keep_recording: self.keep_recording,
                inactivity,
                transcript_file: self.transcript_file.map(PathBuf::from),
                studio_transcript_dir: None,
                telemetry: None,
                flush_signal: None,
                rotate_signal: None,
                utterance_sequence: None,
            },
            cancellation,
            captures,
            output,
        )?;
        tracing::info!("Capture stopped; all queued transcription drained.");
        Ok(CliOutput::none(elapsed_duration_warn_threshold))
    }
}
