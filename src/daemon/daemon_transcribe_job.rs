use super::backlog_job_kind::BacklogJobKind;
use super::inference_priority::InferencePriority;
use super::priority_inference_scheduler::PriorityInferenceScheduler;
use super::shared_model_host::SharedModelHost;
use crate::cli::cuda_whisper_options::resolve_cuda_whisper_options;
use crate::cli::decode_token_limit::DecodeTokenLimit;
use crate::cli::recording::create::RecordingKind;
use crate::cli::transcribe::TranscribeArgs;
use crate::cli::transcribe::TranscribeFileOutput;
use crate::cli::transcribe::TranscribeOutput;
use crate::cli::transcribe::TranscribeSegment;
use crate::cli::transcribe::batch;
use crate::domain::AppState;
use crate::domain::Command;
use crate::domain::RecordingId;
use crate::domain::SourceAsset;
use crate::media::AudioProfile;
use crate::media::MediaAdapter;
use crate::media::WavMediaAdapter;
use crate::native_whisper::model::inspect_model_dir;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::PhoneModelDir;
use crate::paths::PhoneModelDirSelection;
use crate::paths::WhisperModelDir;
use crate::storage::RecordingStore;
use crate::workflow::TranscriptionOptions;
use crate::workflow::asset_kind_for_path;
use crate::workflow::audio_path_for_profile;
use crate::workflow::prepare_recording;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use teamy_cancellation::CancellationScope;
use teamy_cancellation::CancellationToken;

/// Batch-priority file transcription job executed through the daemon's [`SharedModelHost`].
#[derive(Debug)]
pub(crate) struct DaemonTranscribeJob {
    pub(crate) args: TranscribeArgs,
    pub(crate) allow_batch_sidecars: bool,
}

impl DaemonTranscribeJob {
    /// Validate arguments and schedule each input through `scheduler` at [`InferencePriority::Batch`].
    ///
    /// # Errors
    ///
    /// Returns an error on invalid arguments, model validation failure, cancellation, or inference failure.
    pub(crate) async fn run(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        scheduler: &Arc<PriorityInferenceScheduler<SharedModelHost>>,
        cancellation: &CancellationToken,
    ) -> Result<TranscribeOutput> {
        validate_transcribe_args(&self.args)?;
        let jobs = plan_inputs(&self.args, self.allow_batch_sidecars)?;
        let mut completed = Vec::with_capacity(jobs.len());
        for (source, output_path) in jobs {
            if cancellation.is_cancelled() {
                eyre::bail!("transcription cancelled");
            }
            let source_label = source.as_ref().map_or_else(
                || {
                    self.args
                        .resume
                        .map_or_else(|| "resume".to_owned(), |id| format!("resume:{id}"))
                },
                |path| {
                    path.file_name().map_or_else(
                        || path.display().to_string(),
                        |name| name.to_string_lossy().into_owned(),
                    )
                },
            );
            let file_output = run_one_scheduled(
                &self.args,
                app_home,
                cache_home,
                source,
                output_path,
                source_label,
                scheduler,
                cancellation.clone(),
            )
            .await?;
            completed.push(file_output);
        }
        Ok(TranscribeOutput::from_files(completed, self.args.phonemes))
    }
}

fn validate_transcribe_args(args: &TranscribeArgs) -> Result<()> {
    ensure!(
        args.sources.is_empty() == args.resume.is_some(),
        "supply one or more media files OR --resume <recording-id>"
    );
    ensure!(
        args.resume.is_none() || args.kind.is_none(),
        "--kind applies only to a new media file"
    );
    ensure!(
        args.phonemes || args.phone_model_dir.is_none(),
        "--phone-model-dir requires --phonemes"
    );
    ensure!(
        !args.phonemes || args.model_dir.is_none(),
        "--model-dir selects a Whisper model; use --phone-model-dir with --phonemes"
    );
    ensure!(
        !args.phonemes || (!args.no_vad && args.max_decode_tokens.is_none()),
        "--no-vad and --max-decode-tokens only apply to Whisper text mode"
    );
    if args.sources.len() > 1 {
        ensure!(
            args.output.is_none(),
            "--output only accepts one input or --resume; batch outputs are named automatically"
        );
    }
    Ok(())
}

fn plan_inputs(
    args: &TranscribeArgs,
    allow_batch_sidecars: bool,
) -> Result<Vec<(Option<PathBuf>, Option<PathBuf>)>> {
    if args.sources.len() > 1 {
        if allow_batch_sidecars {
            let planned = batch::plan(&args.sources)?;
            return Ok(planned
                .into_iter()
                .map(|file| (Some(file.source), Some(file.output)))
                .collect());
        }
        let sources = args
            .sources
            .iter()
            .map(|source| batch::canonical_source(source))
            .collect::<Result<Vec<_>>>()?;
        return Ok(sources
            .into_iter()
            .map(|source| (Some(source), None))
            .collect());
    }
    let source = args
        .sources
        .first()
        .map(|source| batch::canonical_source(source))
        .transpose()?;
    let output = args.output.as_deref().map(PathBuf::from);
    Ok(vec![(source, output)])
}

#[expect(
    clippy::too_many_arguments,
    reason = "scheduled file job passes homes, source/output paths, scheduler, and cancellation explicitly"
)]
async fn run_one_scheduled(
    args: &TranscribeArgs,
    app_home: &AppHome,
    cache_home: &CacheHome,
    source: Option<PathBuf>,
    output_path: Option<PathBuf>,
    source_label: String,
    scheduler: &Arc<PriorityInferenceScheduler<SharedModelHost>>,
    cancellation: CancellationToken,
) -> Result<TranscribeFileOutput> {
    let store = RecordingStore::new(app_home.as_ref());
    let id = args.resume.unwrap_or_default();
    let resolved_source = if let Some(path) = source {
        let source_text = path.display().to_string();
        let kind = args
            .kind
            .map_or_else(|| asset_kind_for_path(&path), RecordingKind::asset_kind);
        let asset = SourceAsset::new(kind, path)?;
        store.apply_command(
            &mut AppState::new(),
            Command::CreateRecording {
                recording_id: id,
                source: asset,
            },
        )?;
        Some(source_text)
    } else {
        let recording = store.load_recording(id)?;
        Some(recording.source.path)
    };

    let phonemes = args.phonemes;
    let resume = args.resume.is_some();
    let keep_recording = args.keep_recording;
    let no_vad = args.no_vad;
    let max_decode_tokens = args.max_decode_tokens.map_or(448, DecodeTokenLimit::get);
    let model_dir_override = args.model_dir.clone();
    let phone_model_dir_override = args.phone_model_dir.clone();
    let app_home_owned = app_home.clone();
    let cache_home_owned = cache_home.clone();

    let (_job_id, result_rx) = scheduler.submit(
        InferencePriority::Batch,
        BacklogJobKind::FileTranscription,
        source_label,
        cancellation,
        move |model_host, scope| {
            execute_file_inference(
                model_host,
                &app_home_owned,
                &cache_home_owned,
                &store,
                id,
                resolved_source,
                output_path.as_deref(),
                phonemes,
                resume,
                keep_recording,
                no_vad,
                max_decode_tokens,
                model_dir_override.as_deref(),
                phone_model_dir_override.as_deref(),
                scope,
            )
        },
    )?;

    tokio::task::spawn_blocking(move || {
        result_rx.recv().map_err(|_error| {
            eyre::eyre!("daemon inference worker stopped before completing job")
        })?
    })
    .await
    .map_err(|error| eyre::eyre!("daemon transcribe wait failed: {error}"))?
}

#[expect(
    clippy::too_many_arguments,
    clippy::fn_params_excessive_bools,
    reason = "single-file daemon inference receives explicit job parameters without a parameter bag"
)]
fn execute_file_inference(
    model_host: &mut SharedModelHost,
    app_home: &AppHome,
    cache_home: &CacheHome,
    store: &RecordingStore,
    id: RecordingId,
    source: Option<String>,
    output_path: Option<&Path>,
    phonemes: bool,
    resume: bool,
    keep_recording: bool,
    no_vad: bool,
    max_decode_tokens: usize,
    model_dir_override: Option<&str>,
    phone_model_dir_override: Option<&str>,
    cancellation: &CancellationScope,
) -> Result<TranscribeFileOutput> {
    cancellation.bail_if_cancelled()?;
    let audio = prepare_audio_for_job(store, id)?;
    cancellation.bail_if_cancelled()?;

    let (text, phoneme_output, segments, no_speech) = if phonemes {
        let phone_dir = PhoneModelDir::resolve(app_home, phone_model_dir_override)?;
        let chunks = model_host
            .recognize_phones(&phone_dir, &audio, cancellation)
            .wrap_err("phone recognition")?;
        cancellation.bail_if_cancelled()?;
        let segments = chunks
            .iter()
            .map(|chunk| TranscribeSegment {
                start_ms: chunk.start_ms,
                end_ms: chunk.start_ms.saturating_add(chunk.duration_ms),
                text: chunk.ipa.clone(),
            })
            .collect::<Vec<_>>();
        let text = chunks
            .iter()
            .map(|chunk| chunk.ipa.as_str())
            .filter(|ipa| !ipa.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let no_speech = text.is_empty();
        (text.clone(), Some(text), segments, no_speech)
    } else {
        let model_dir = model_dir_override.map_or_else(
            || WhisperModelDir::resolve(app_home, cache_home).map(PathBuf::from),
            |path| Ok(PathBuf::from(path)),
        )?;
        inspect_model_dir(&model_dir).wrap_err(
            "model validation: run teamy-transcriber model prepare or supply --model-dir",
        )?;
        let options = TranscriptionOptions {
            cuda: resolve_cuda_whisper_options()?,
            model_dir,
            max_decode_tokens,
            chunk_duration_us: no_vad.then_some(30_000_000),
            profile: AudioProfile::Original,
        };
        let report = model_host
            .transcribe_whisper(store, id, options, resume, cancellation)
            .wrap_err("model inference")?;
        ensure!(
            !report.cancelled && !cancellation.is_cancelled(),
            "transcription cancelled"
        );
        let segments = report
            .chunks
            .iter()
            .map(|chunk| TranscribeSegment {
                start_ms: chunk.source_range.start_us / 1_000,
                end_ms: chunk.source_range.end_us / 1_000,
                text: chunk.text.trim().to_owned(),
            })
            .collect::<Vec<_>>();
        let text = report
            .chunks
            .iter()
            .map(|chunk| chunk.text.trim())
            .collect::<Vec<_>>()
            .join("\n");
        (text, None, segments, report.no_speech)
    };

    let written_output_path = if let Some(path) = output_path {
        let parent = batch::canonical_parent(path)?;
        ensure!(
            !parent.starts_with(store.recording_dir(id).canonicalize()?),
            "output must be outside the recording directory"
        );
        let filename = path
            .file_name()
            .ok_or_else(|| eyre::eyre!("missing output filename"))?;
        let destination = parent.join(filename);
        batch::publish_new(&destination, &text, cancellation)?;
        Some(destination)
    } else {
        None
    };

    if !keep_recording {
        cleanup_recording_dir(store, id)?;
    }

    Ok(TranscribeFileOutput {
        source,
        recording_id: id.to_string(),
        text,
        phonemes: phoneme_output,
        no_speech,
        segments,
        output_path: written_output_path,
    })
}

fn prepare_audio_for_job(store: &RecordingStore, id: RecordingId) -> Result<PathBuf> {
    let audio = audio_path_for_profile(store, id, AudioProfile::Original);
    let incomplete = store.recording_dir(id).join("preparation-incomplete");
    if audio.exists() && !incomplete.exists() {
        WavMediaAdapter
            .inspect(&audio)
            .wrap_err("saved prepared audio is invalid")?;
    } else {
        std::fs::write(&incomplete, b"audio preparation has not completed")?;
        prepare_recording(store, id).wrap_err("audio preparation")?;
        std::fs::remove_file(&incomplete)?;
    }
    Ok(audio)
}

fn cleanup_recording_dir(store: &RecordingStore, id: RecordingId) -> Result<()> {
    let root = store.root().canonicalize()?;
    let expected = root.join("recordings").join(id.to_string());
    let actual = store.recording_dir(id).canonicalize()?;
    ensure!(
        actual == expected,
        "refusing cleanup of a redirected recording directory"
    );
    let recording = store.load_recording(id)?;
    if let Ok(source) = Path::new(&recording.source.path).canonicalize() {
        ensure!(
            !source.starts_with(&actual),
            "refusing cleanup: original source is inside the recording directory"
        );
    }
    std::fs::remove_dir_all(&actual)?;
    Ok(())
}
