use super::batch;
use super::recognized_audio::RecognizedAudio;
use super::transcribe_file_output::TranscribeFileOutput;
use super::transcribe_output::TranscribeOutput;
use super::transcribe_segment::TranscribeSegment;
use super::transcribe_subspace::TranscribeSubspace;
use crate::cli::cuda_whisper_options::resolve_cuda_whisper_options;
use crate::cli::decode_token_limit::DecodeTokenLimit;
use crate::cli::output::CliOutput;
use crate::cli::output::CliOutputValue;
use crate::cli::output::OutputFormat;
use crate::cli::output::write_facet;
use crate::cli::recording::create::RecordingKind;
use crate::daemon::DaemonClient;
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
use crate::phone_runtime::PhoneChunk;
use crate::storage::RecordingStore;
use crate::workflow::TranscriptionOptions;
use crate::workflow::TranscriptionSession;
use crate::workflow::asset_kind_for_path;
use crate::workflow::audio_path_for_profile;
use crate::workflow::prepare_recording;
use arbitrary::Arbitrary;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use figue as args;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use teamy_cancellation::CancellationScope;
use teamy_cancellation::CancellationToken;
use teamy_whisper_native::CudaDeviceIndex;
use tokio::task::spawn_blocking;

/// Import, prepare and transcribe media; remove intermediate work after successful output.
#[derive(Clone, Facet, Arbitrary, Debug, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "CLI arguments map directly to independent user-facing flags"
)]
pub struct TranscribeArgs {
    /// Audio/video files. With multiple inputs, write one sidecar per file. Omit with --resume.
    #[facet(args::positional, default)]
    pub sources: Vec<String>,
    /// Resume a retained recording UUID instead of creating another recording.
    #[facet(args::named)]
    pub resume: Option<RecordingId>,
    /// Override the source kind inferred from its extension.
    #[facet(args::named)]
    pub kind: Option<RecordingKind>,
    /// Override the selected Whisper model; text mode only.
    #[facet(args::named)]
    pub model_dir: Option<String>,
    /// Emit `PhoneticXeus` IPA phones instead of Whisper text.
    #[facet(args::named, args::alias = "phones", default)]
    #[arbitrary(default)]
    pub phonemes: bool,
    /// Phone model folder; only applies with --phonemes.
    #[facet(args::named)]
    pub phone_model_dir: Option<String>,
    /// Output path for one input or --resume. Batch outputs are named automatically.
    #[facet(args::named)]
    pub output: Option<String>,
    /// Keep the recording and intermediate audio after success.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub keep_recording: bool,
    /// Transcribe every 30-second window, bypassing speech detection (useful for singing/music).
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub no_vad: bool,
    /// Maximum generated tokens per clip (default 448).
    #[facet(args::named)]
    pub max_decode_tokens: Option<DecodeTokenLimit>,
    /// Bypass the resident shared-model daemon and run inference directly in this process.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub no_daemon: bool,
}

cloud_terrastodon_registry::register_thing!(TranscribeArgs);
cloud_terrastodon_registry::register_operation!(TranscribeArgs, provider);

impl ProviderOperation for TranscribeArgs {
    type Service = (AppHome, CacheHome);
    type Output = TranscribeOutput;
    type Error = eyre::Report;
    type Subspace = TranscribeSubspace;

    fn subspace(&self) -> Self::Subspace {
        if self.output.is_some() || self.keep_recording {
            TranscribeSubspace::WriteOutput
        } else {
            TranscribeSubspace::ReadOnly
        }
    }

    fn subspace_spec(subspace: Self::Subspace) -> ActionSubspaceSpec {
        match subspace {
            TranscribeSubspace::ReadOnly => ActionSubspaceSpec::leaf(&[Effect::Read]),
            TranscribeSubspace::WriteOutput => {
                ActionSubspaceSpec::leaf(&[Effect::Read, Effect::Write])
            }
        }
    }

    fn invoke<'a>(
        self,
        service: &'a Self::Service,
        scope: &'a CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            let app_home = service.0.clone();
            let cache_home = service.1.clone();
            if let Some(output) = self
                .try_via_daemon_async(&app_home, &cache_home, false, scope)
                .await?
            {
                return Ok(output);
            }
            let scope = scope.clone();
            spawn_blocking(move || {
                scope.with_scope(|blocking_scope| {
                    self.transcribe_for_ctmp(&app_home, &cache_home, &blocking_scope)
                })
            })
            .await
            .map_err(|error| eyre::eyre!("transcription task panicked: {error}"))?
        })
    }
}

#[derive(Debug, Facet)]
struct TranscribeReport {
    recording_id: String,
    text: String,
    no_speech: bool,
    chunk_count: usize,
    cleanup_requested: bool,
    output_path: Option<String>,
}

#[derive(Facet)]
struct SavedPhoneResults {
    recording_id: String,
    chunks: Vec<PhoneChunk>,
}

#[derive(Debug)]
struct Recovery {
    store: RecordingStore,
    id: RecordingId,
    phonemes: bool,
}

impl Recovery {
    fn error(&self, stage: &str, error: eyre::Report) -> eyre::Report {
        error.wrap_err(format!(
            "{stage} failed. Recording {} was NOT cleaned up; any saved audio and completed results remain at {}. Fix the cause, then retry: teamy-transcriber transcribe --resume {}{} (repeat any model/output options you need)",
            self.id,
            self.store.recording_dir(self.id).display(),
            self.id,
            if self.phonemes { " --phonemes" } else { "" }
        ))
    }

    fn checked_directory(&self) -> Result<PathBuf> {
        let root = self.store.root().canonicalize()?;
        let expected = root.join("recordings").join(self.id.to_string());
        let actual = self.store.recording_dir(self.id).canonicalize()?;
        ensure!(
            actual == expected,
            "refusing cleanup of a redirected recording directory"
        );
        let recording = self.store.load_recording(self.id)?;
        if let Ok(source) = Path::new(&recording.source.path).canonicalize() {
            ensure!(
                !source.starts_with(&actual),
                "refusing cleanup: original source is inside the recording directory"
            );
        }
        Ok(actual)
    }
}

impl TranscribeArgs {
    fn validate_options(&self) -> Result<()> {
        ensure!(
            self.sources.is_empty() == self.resume.is_some(),
            "supply one or more media files OR --resume <recording-id>"
        );
        ensure!(
            self.resume.is_none() || self.kind.is_none(),
            "--kind applies only to a new media file"
        );
        ensure!(
            self.phonemes || self.phone_model_dir.is_none(),
            "--phone-model-dir requires --phonemes"
        );
        ensure!(
            !self.phonemes || self.model_dir.is_none(),
            "--model-dir selects a Whisper model; use --phone-model-dir with --phonemes"
        );
        ensure!(
            !self.phonemes || (!self.no_vad && self.max_decode_tokens.is_none()),
            "--no-vad and --max-decode-tokens only apply to Whisper text mode"
        );
        Ok(())
    }

    fn validate_models_ready(&self, app_home: &AppHome, cache_home: &CacheHome) -> Result<()> {
        if self.phonemes {
            let _ = PhoneModelDir::resolve(app_home, self.phone_model_dir.as_deref())?;
            return Ok(());
        }
        let model_dir = self.model_dir.as_ref().map_or_else(
            || WhisperModelDir::resolve(app_home, cache_home).map(PathBuf::from),
            |path| Ok(PathBuf::from(path)),
        )?;
        inspect_model_dir(&model_dir).wrap_err(
            "model validation: run teamy-transcriber model prepare or supply --model-dir",
        )?;
        Ok(())
    }

    async fn try_via_daemon_async(
        &self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        allow_batch_sidecars: bool,
        cancellation: &CancellationScope,
    ) -> Result<Option<TranscribeOutput>> {
        if self.no_daemon || DaemonClient::is_daemon_disabled() {
            return Ok(None);
        }
        self.validate_options()?;
        if self.sources.len() > 1 {
            ensure!(
                self.output.is_none(),
                "--output only accepts one input or --resume; batch outputs are named automatically"
            );
        }
        let client = if let Some(running) = DaemonClient::connect_if_running(app_home).await? {
            Some(running)
        } else if DaemonClient::should_autostart(app_home) {
            // Confirm local model paths exist before auto-starting a background daemon.
            if self.validate_models_ready(app_home, cache_home).is_err() {
                return Ok(None);
            }
            DaemonClient::connect_for_workload(app_home, cache_home).await?
        } else {
            None
        };
        let Some(mut client) = client else {
            return Ok(None);
        };
        let token = CancellationToken::new();
        let watcher_token = token.clone();
        let scope_cancel = cancellation.clone();
        let watcher = tokio::spawn(async move {
            scope_cancel.cancelled().await;
            watcher_token.request_cancel("transcribe caller cancelled");
        });
        let outcome = client
            .transcribe_files(self.clone(), allow_batch_sidecars, &token)
            .await;
        watcher.abort();
        outcome.map(Some)
    }

    fn try_via_daemon_blocking(
        &self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        allow_batch_sidecars: bool,
        cancellation: &CancellationScope,
    ) -> Result<Option<TranscribeOutput>> {
        if self.no_daemon || DaemonClient::is_daemon_disabled() {
            return Ok(None);
        }
        let args = self.clone();
        let app_home = app_home.clone();
        let cache_home = cache_home.clone();
        let cancellation = cancellation.clone();
        DaemonClient::block_on(async move {
            args.try_via_daemon_async(&app_home, &cache_home, allow_batch_sidecars, &cancellation)
                .await
        })
    }

    /// Execute transcription for CTMP, returning structured results without writing
    /// implicit sidecar files when `--output` is omitted.
    ///
    /// # Errors
    /// Returns a stage-specific error, retaining created recordings for `--resume`.
    pub(crate) fn transcribe_for_ctmp(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<TranscribeOutput> {
        self.validate_options()?;
        if self.sources.len() > 1 {
            ensure!(
                self.output.is_none(),
                "--output only accepts one input or --resume; batch outputs are named automatically"
            );
            // CTMP never writes implicit sidecars beside inputs: return every
            // transcript directly so the host shell owns all file writes.
            let sources = self
                .sources
                .iter()
                .map(|source| batch::canonical_source(source))
                .collect::<Result<Vec<_>>>()?;
            let mut model = None;
            let mut completed = Vec::with_capacity(sources.len());
            for source in sources {
                cancellation.bail_if_cancelled().wrap_err_with(|| {
                    format!("batch stopped after {} completed file(s)", completed.len())
                })?;
                let output = self
                    .run_one(
                        app_home,
                        cache_home,
                        Some(source.clone()),
                        None,
                        cancellation,
                        &mut model,
                    )
                    .wrap_err_with(|| {
                        format!(
                            "batch stopped on {}; {} earlier file(s) completed; later inputs were not processed",
                            source.display(),
                            completed.len(),
                        )
                    })?;
                let file_output = output.file_output.clone();
                output.after_emit().wrap_err_with(|| {
                    format!(
                        "batch stopped during cleanup after transcribing {} ({} file(s) completed; later inputs were not processed)",
                        source.display(),
                        completed.len(),
                    )
                })?;
                completed.push(file_output);
            }
            return Ok(TranscribeOutput::from_files(completed, self.phonemes));
        }
        let source = self
            .sources
            .first()
            .map(|source| batch::canonical_source(source))
            .transpose()?;
        let output = self.run_one(
            app_home,
            cache_home,
            source,
            self.output.as_deref().map(Path::new),
            cancellation,
            &mut None,
        )?;
        let file_output = output.file_output.clone();
        output.after_emit()?;
        Ok(TranscribeOutput::from_files(
            vec![file_output],
            self.phonemes,
        ))
    }

    /// # Errors
    /// Returns a stage-specific error, retaining created recordings for --resume.
    pub fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        self.validate_options()?;
        if let Some(daemon_output) =
            self.try_via_daemon_blocking(app_home, cache_home, true, cancellation)?
        {
            return self.format_daemon_cli_output(app_home, daemon_output, cancellation);
        }
        if self.sources.len() > 1 {
            ensure!(
                self.output.is_none(),
                "--output only accepts one input or --resume; batch outputs are named automatically"
            );
            let files = batch::plan(&self.sources)?;
            let mut model = None;
            let mut completed = Vec::with_capacity(files.len());
            for file in &files {
                cancellation.bail_if_cancelled().wrap_err_with(|| {
                    format!("batch stopped after {} completed file(s)", completed.len())
                })?;
                let output = self
                    .run_one(
                        app_home,
                        cache_home,
                        Some(file.source.clone()),
                        Some(&file.output),
                        cancellation,
                        &mut model,
                    )
                    .wrap_err_with(|| {
                        format!(
                            "batch stopped on {} (target: {}); {} earlier file(s) completed and their transcripts were kept; later inputs were not processed",
                            file.source.display(),
                            file.output.display(),
                            completed.len(),
                        )
                    })?;
                // In a batch, the sidecar (already published) is the primary
                // output. Record completion before cleanup so a cleanup error
                // accurately reflects that this sidecar is already on disk.
                let row = BatchReport {
                    source_path: file.source.display().to_string(),
                    output_path: file.output.display().to_string(),
                    recording_id: output.report.recording_id.clone(),
                    no_speech: output.report.no_speech,
                    chunk_count: output.report.chunk_count,
                    recording_retained: self.keep_recording,
                };
                completed.push(row);
                output.after_emit().wrap_err_with(|| {
                    format!(
                        "batch stopped during cleanup after publishing {} ({} file(s) completed and kept; later inputs were not processed)",
                        file.output.display(),
                        completed.len(),
                    )
                })?;
            }
            return Ok(CliOutput::custom(BatchOutput(completed), None));
        }
        let source = self
            .sources
            .first()
            .map(|source| batch::canonical_source(source))
            .transpose()?;
        let output = self.run_one(
            app_home,
            cache_home,
            source,
            self.output.as_deref().map(Path::new),
            cancellation,
            &mut None,
        )?;
        Ok(CliOutput::custom(output, None))
    }

    fn format_daemon_cli_output(
        &self,
        app_home: &AppHome,
        output: TranscribeOutput,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        if self.sources.len() > 1 {
            let rows = output
                .files
                .into_iter()
                .map(|file| BatchReport {
                    source_path: file.source.unwrap_or_default(),
                    output_path: file
                        .output_path
                        .map_or_default(|path| path.display().to_string()),
                    recording_id: file.recording_id,
                    no_speech: file.no_speech,
                    chunk_count: file.segments.len(),
                    recording_retained: self.keep_recording,
                })
                .collect();
            return Ok(CliOutput::custom(BatchOutput(rows), None));
        }
        let file_output = output
            .files
            .into_iter()
            .next()
            .ok_or_else(|| eyre::eyre!("daemon returned no transcription file results"))?;
        let recording_id = RecordingId::parse(&file_output.recording_id).unwrap_or_default();
        let report = TranscribeReport {
            recording_id: file_output.recording_id.clone(),
            text: file_output.text.clone(),
            no_speech: file_output.no_speech,
            chunk_count: file_output.segments.len(),
            cleanup_requested: !self.keep_recording,
            output_path: file_output
                .output_path
                .as_ref()
                .map(|path| path.display().to_string()),
        };
        let cli_output = TranscribeCliOutput {
            report,
            file_output,
            recovery: Recovery {
                store: RecordingStore::new(app_home.as_ref()),
                id: recording_id,
                phonemes: self.phonemes,
            },
            cancellation: cancellation.clone(),
            skip_local_cleanup: true,
        };
        Ok(CliOutput::custom(cli_output, None))
    }

    fn run_one(
        &self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        source: Option<PathBuf>,
        output_path: Option<&Path>,
        cancellation: &CancellationScope,
        model: &mut Option<ResidentModel>,
    ) -> Result<TranscribeCliOutput> {
        cancellation.bail_if_cancelled()?;
        let recovery = Recovery {
            store: RecordingStore::new(app_home.as_ref()),
            id: self.resume.unwrap_or_default(),
            phonemes: self.phonemes,
        };
        let id = recovery.id;
        let resolved_source = if let Some(path) = source {
            let source_text = path.display().to_string();
            let kind = self
                .kind
                .map_or_else(|| asset_kind_for_path(&path), RecordingKind::asset_kind);
            let operation = (|| {
                let source = SourceAsset::new(kind, path)?;
                recovery.store.apply_command(
                    &mut AppState::new(),
                    Command::CreateRecording {
                        recording_id: id,
                        source,
                    },
                )?;
                Ok(())
            })();
            operation.map_err(|error| {
                recovery.error("recording creation (state may be partial)", error)
            })?;
            Some(source_text)
        } else {
            let recording = recovery
                .store
                .load_recording(id)
                .map_err(|error| recovery.error("resume", error.into()))?;
            Some(recording.source.path)
        };
        let (report, file_output) = self
            .run(
                app_home,
                cache_home,
                &recovery,
                resolved_source,
                output_path,
                cancellation,
                model,
            )
            .map_err(|error| recovery.error("transcription workflow", error))?;
        Ok(TranscribeCliOutput {
            report,
            file_output,
            recovery,
            cancellation: cancellation.clone(),
            skip_local_cleanup: false,
        })
    }

    fn load_model(&self, app_home: &AppHome, cache_home: &CacheHome) -> Result<ResidentModel> {
        if self.phonemes {
            let model_dir = PhoneModelDir::resolve(app_home, self.phone_model_dir.as_deref())?;
            let model = model_dir
                .load(CudaDeviceIndex::FIRST)
                .map_err(|error| eyre::eyre!("{error:#}"))
                .wrap_err("phone model validation")?;
            return Ok(ResidentModel::Phones(Box::new(model)));
        }
        let model_dir = self.model_dir.as_ref().map_or_else(
            || WhisperModelDir::resolve(app_home, cache_home).map(PathBuf::from),
            |path| Ok(PathBuf::from(path)),
        )?;
        inspect_model_dir(&model_dir).wrap_err(
            "model validation: run teamy-transcriber model prepare or supply --model-dir",
        )?;
        Ok(ResidentModel::Whisper {
            session: TranscriptionSession::default(),
            options: TranscriptionOptions {
                cuda: resolve_cuda_whisper_options()?,
                model_dir,
                max_decode_tokens: self.max_decode_tokens.map_or(448, DecodeTokenLimit::get),
                chunk_duration_us: self.no_vad.then_some(30_000_000),
                profile: AudioProfile::Original,
            },
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "single-file transcription keeps homes, recovery, source label, output path, cancellation, and resident model explicit"
    )]
    fn run(
        &self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        recovery: &Recovery,
        source: Option<String>,
        output_path: Option<&Path>,
        cancellation: &CancellationScope,
        model: &mut Option<ResidentModel>,
    ) -> Result<(TranscribeReport, TranscribeFileOutput)> {
        cancellation.bail_if_cancelled()?;
        let model = match model {
            Some(existing) => existing,
            None => model.insert(self.load_model(app_home, cache_home)?),
        };
        let audio = Self::prepare_audio(recovery)?;
        cancellation.bail_if_cancelled()?;
        let recognized = self.recognize_audio(model, recovery, &audio, cancellation)?;
        if !self.keep_recording {
            recovery.checked_directory()?;
        }
        let written_output_path = if let Some(path) = output_path {
            let parent = batch::canonical_parent(path)?;
            ensure!(
                !parent.starts_with(recovery.store.recording_dir(recovery.id).canonicalize()?),
                "output must be outside the recording directory"
            );
            let filename = path
                .file_name()
                .ok_or_else(|| eyre::eyre!("missing output filename"))?;
            let destination = parent.join(filename);
            batch::publish_new(&destination, &recognized.text, cancellation)?;
            Some(destination)
        } else {
            None
        };
        let recording_id = recovery.id.to_string();
        let file_output = TranscribeFileOutput {
            source,
            recording_id: recording_id.clone(),
            text: recognized.text.clone(),
            phonemes: recognized.phonemes,
            no_speech: recognized.no_speech,
            segments: recognized.segments,
            output_path: written_output_path,
        };
        let report = TranscribeReport {
            recording_id,
            text: recognized.text,
            no_speech: recognized.no_speech,
            chunk_count: recognized.chunk_count,
            cleanup_requested: !self.keep_recording,
            output_path: output_path.map(|path| path.display().to_string()),
        };
        Ok((report, file_output))
    }

    fn recognize_audio(
        &self,
        model: &mut ResidentModel,
        recovery: &Recovery,
        audio: &Path,
        cancellation: &CancellationScope,
    ) -> Result<RecognizedAudio> {
        match model {
            ResidentModel::Phones(model) => {
                let chunks = crate::phone_runtime::recognize_wav(model, audio, Some(cancellation))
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
                let chunk_count = chunks.len();
                std::fs::write(
                    recovery
                        .store
                        .recording_dir(recovery.id)
                        .join("phones.json"),
                    facet_json::to_string_pretty(&SavedPhoneResults {
                        recording_id: recovery.id.to_string(),
                        chunks,
                    })?,
                )
                .wrap_err("saving phone results")?;
                let phonemes = Some(text.clone());
                Ok(RecognizedAudio {
                    text,
                    phonemes,
                    segments,
                    no_speech,
                    chunk_count,
                })
            }
            ResidentModel::Whisper { session, options } => {
                let report = if self.resume.is_some() {
                    crate::workflow::resume_recording(
                        &recovery.store,
                        recovery.id,
                        options.clone(),
                        Some(cancellation),
                    )
                } else {
                    session.transcribe(
                        &recovery.store,
                        recovery.id,
                        options.clone(),
                        Some(cancellation),
                        None,
                    )
                }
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
                Ok(RecognizedAudio {
                    text,
                    phonemes: None,
                    segments,
                    no_speech: report.no_speech,
                    chunk_count: report.chunks.len(),
                })
            }
        }
    }

    fn prepare_audio(recovery: &Recovery) -> Result<PathBuf> {
        let audio = audio_path_for_profile(&recovery.store, recovery.id, AudioProfile::Original);
        let incomplete = recovery
            .store
            .recording_dir(recovery.id)
            .join("preparation-incomplete");
        if audio.exists() && !incomplete.exists() {
            WavMediaAdapter
                .inspect(&audio)
                .wrap_err("saved prepared audio is invalid")?;
        } else {
            // A failed decoder may leave a valid but truncated WAV. Persist the
            // incomplete stage so retries replace it instead of accepting it.
            std::fs::write(&incomplete, b"audio preparation has not completed")?;
            prepare_recording(&recovery.store, recovery.id).wrap_err("audio preparation")?;
            std::fs::remove_file(&incomplete)?;
        }
        Ok(audio)
    }
}

enum ResidentModel {
    Phones(Box<teamy_whisper_native::phones::PhoneModel>),
    Whisper {
        session: TranscriptionSession,
        options: TranscriptionOptions,
    },
}

#[derive(Facet)]
struct BatchReport {
    source_path: String,
    output_path: String,
    recording_id: String,
    no_speech: bool,
    chunk_count: usize,
    recording_retained: bool,
}

struct BatchOutput(Vec<BatchReport>);

impl CliOutputValue for BatchOutput {
    fn default_format(&self) -> Option<OutputFormat> {
        Some(OutputFormat::Text)
    }

    fn write_to(
        &self,
        format: OutputFormat,
        stdout_is_terminal: bool,
        writer: &mut dyn Write,
    ) -> Result<()> {
        if format == OutputFormat::Text {
            for row in &self.0 {
                writeln!(
                    writer,
                    "{}{}",
                    row.output_path,
                    if row.no_speech {
                        " (no speech recognized)"
                    } else {
                        ""
                    }
                )?;
            }
            Ok(())
        } else {
            write_facet(&self.0, format, stdout_is_terminal, writer)
        }
    }
}

#[derive(Debug)]
struct TranscribeCliOutput {
    report: TranscribeReport,
    file_output: TranscribeFileOutput,
    recovery: Recovery,
    cancellation: CancellationScope,
    skip_local_cleanup: bool,
}

impl CliOutputValue for TranscribeCliOutput {
    fn write_to(
        &self,
        format: OutputFormat,
        stdout_is_terminal: bool,
        writer: &mut dyn Write,
    ) -> Result<()> {
        if format == OutputFormat::Text {
            writer.write_all(self.report.text.as_bytes())?;
            Ok(())
        } else {
            write_facet(&self.report, format, stdout_is_terminal, writer)
        }
    }
    fn default_format(&self) -> Option<OutputFormat> {
        Some(OutputFormat::Text)
    }
    fn before_emit(&self) -> Result<()> {
        self.cancellation.bail_if_cancelled()?;
        if self.report.no_speech {
            if self.recovery.phonemes {
                writeln!(std::io::stderr(), "No phones were recognized in the file.")?;
            } else {
                writeln!(
                    std::io::stderr(),
                    "No speech was detected. For singing or music, retry the file with --no-vad to transcribe every window."
                )?;
            }
        }
        Ok(())
    }
    fn output_error(&self, error: eyre::Report) -> eyre::Report {
        self.recovery.error("output", error)
    }
    fn after_emit(&self) -> Result<()> {
        self.cancellation
            .bail_if_cancelled()
            .map_err(|error| self.recovery.error("cleanup cancelled", error.into()))?;
        if self.report.cleanup_requested && !self.skip_local_cleanup {
            let directory = self
                .recovery
                .checked_directory()
                .map_err(|error| self.recovery.error("cleanup validation", error))?;
            std::fs::remove_dir_all(&directory).wrap_err_with(|| format!("Transcript was emitted, but cleanup of recording {} at {} failed; some intermediate files may remain", self.recovery.id, directory.display()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::AssetKind;
    use std::io::ErrorKind;

    struct BrokenPipe;
    impl Write for BrokenPipe {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn prepared_output(
        cancellation: CancellationScope,
    ) -> (PathBuf, PathBuf, RecordingId, CliOutput) {
        let root = std::env::temp_dir().join(format!("transcribe-output-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("source.wav");
        std::fs::write(&source, b"original").unwrap();
        let store = RecordingStore::new(root.join("app"));
        let id = crate::workflow::create_recording(&store, AssetKind::AudioFile, &source).unwrap();
        let report = TranscribeReport {
            recording_id: id.to_string(),
            text: "transcribed text".into(),
            no_speech: false,
            chunk_count: 1,
            cleanup_requested: true,
            output_path: None,
        };
        let file_output = TranscribeFileOutput {
            source: Some(source.display().to_string()),
            recording_id: id.to_string(),
            text: "transcribed text".into(),
            phonemes: None,
            no_speech: false,
            segments: Vec::new(),
            output_path: None,
        };
        let output = CliOutput::custom(
            TranscribeCliOutput {
                report,
                file_output,
                recovery: Recovery {
                    store,
                    id,
                    phonemes: false,
                },
                cancellation,
                skip_local_cleanup: false,
            },
            None, /* Media duration and inference work are unbounded. */
        );
        (root, source, id, output)
    }

    #[test]
    fn failed_output_retains_recording_and_reports_resume() {
        CancellationToken::new()
            .with_scope(|cancellation| -> Result<()> {
                let (root, source, id, output) = prepared_output(cancellation.clone());
                let error = output
                    .emit_to(None, false, &mut BrokenPipe, &cancellation)
                    .unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains(&format!("transcribe --resume {id}"))
                );
                assert!(root.join("app/recordings").join(id.to_string()).exists());
                assert_eq!(std::fs::read(source).unwrap(), b"original");
                std::fs::remove_dir_all(root).unwrap();
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn cancelled_json_output_retains_recording_and_reports_resume() -> Result<()> {
        struct CancelOnWrite<'a> {
            cancellation: &'a CancellationScope,
            bytes: Vec<u8>,
        }

        impl Write for CancelOnWrite<'_> {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.bytes.extend_from_slice(buf);
                self.cancellation
                    .request_cancel("cancel during JSON output");
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                panic!("cancelled output must not flush");
            }
        }

        CancellationToken::new().with_scope(|cancellation| {
            let (root, source, id, output) = prepared_output(cancellation.clone());
            let mut writer = CancelOnWrite {
                cancellation: &cancellation,
                bytes: Vec::new(),
            };
            let error = output
                .emit_to(Some(OutputFormat::Json), false, &mut writer, &cancellation)
                .unwrap_err();
            assert!(writer.bytes.starts_with(b"{"));
            assert!(
                error
                    .to_string()
                    .contains(&format!("transcribe --resume {id}"))
            );
            let io_error = error.downcast_ref::<std::io::Error>().unwrap();
            assert!(
                io_error
                    .get_ref()
                    .unwrap()
                    .is::<teamy_cancellation::CancellationError>()
            );
            assert!(root.join("app/recordings").join(id.to_string()).exists());
            assert_eq!(std::fs::read(source)?, b"original");
            std::fs::remove_dir_all(root)?;
            Ok(())
        })
    }

    #[test]
    fn successful_plain_output_cleans_only_recording() {
        CancellationToken::new()
            .with_scope(|cancellation| -> Result<()> {
                let (root, source, id, output) = prepared_output(cancellation.clone());
                let mut text = Vec::new();
                output
                    .emit_to(None, false, &mut text, &cancellation)
                    .unwrap();
                assert_eq!(text, b"transcribed text\n");
                assert!(!root.join("app/recordings").join(id.to_string()).exists());
                assert_eq!(std::fs::read(source).unwrap(), b"original");
                std::fs::remove_dir_all(root).unwrap();
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn cleanup_refuses_to_remove_an_original_source_inside_the_recording() {
        let root = std::env::temp_dir().join(format!("transcribe-guard-{}", uuid::Uuid::new_v4()));
        let store = RecordingStore::new(&root);
        let id = RecordingId::new();
        let directory = store.recording_dir(id);
        std::fs::create_dir_all(&directory).unwrap();
        let source = directory.join("source.wav");
        std::fs::write(&source, b"original").unwrap();
        store
            .apply_command(
                &mut AppState::new(),
                Command::CreateRecording {
                    recording_id: id,
                    source: SourceAsset::new(AssetKind::AudioFile, &source).unwrap(),
                },
            )
            .unwrap();
        let error = Recovery {
            store,
            id,
            phonemes: false,
        }
        .checked_directory()
        .unwrap_err();
        assert!(error.to_string().contains("original source is inside"));
        assert_eq!(std::fs::read(source).unwrap(), b"original");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ctmp_multi_source_does_not_plan_or_touch_sidecar_files() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let a = root.join("clip_a.wav");
        let b = root.join("clip_b.wav");
        std::fs::write(&a, b"a")?;
        std::fs::write(&b, b"b")?;
        // Pre-creating a sibling sidecar causes standalone CLI batch preflight to
        // fail with "transcript already exists", whereas CTMP must never inspect or
        // write implicit sidecar files when `--output` is omitted.
        let sidecar = root.join("clip_b.wav.transcript.txt");
        std::fs::write(&sidecar, b"existing-user-file")?;

        let app_home = AppHome(root.join("app"));
        let cache_home = CacheHome(root.join("cache"));
        let args = TranscribeArgs {
            sources: vec![a.display().to_string(), b.display().to_string()],
            resume: None,
            kind: None,
            model_dir: Some(root.join("missing-model").display().to_string()),
            phonemes: false,
            phone_model_dir: None,
            output: None,
            keep_recording: false,
            no_vad: false,
            max_decode_tokens: None,
            no_daemon: false,
        };
        assert_eq!(args.subspace(), TranscribeSubspace::ReadOnly);

        let error = CancellationToken::new()
            .with_scope(|scope| args.transcribe_for_ctmp(&app_home, &cache_home, &scope))
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            !message.contains("transcript already exists"),
            "CTMP must not preflight or write sidecars: {message}"
        );
        assert!(
            message.contains("model validation"),
            "expected model validation failure after skipping sidecar planning: {message}"
        );
        assert_eq!(std::fs::read(&sidecar)?, b"existing-user-file");
        assert!(!root.join("clip_a.wav.transcript.txt").exists());
        Ok(())
    }

    #[test]
    fn transcribe_output_aggregates_single_and_multi_file_results() {
        let single = TranscribeFileOutput {
            source: Some("clip.wav".into()),
            recording_id: "rec-1".into(),
            text: "hello world".into(),
            phonemes: None,
            no_speech: false,
            segments: vec![TranscribeSegment {
                start_ms: 0,
                end_ms: 1_200,
                text: "hello world".into(),
            }],
            output_path: None,
        };
        let aggregate_single = TranscribeOutput::from_files(vec![single.clone()], false);
        assert_eq!(aggregate_single.source.as_deref(), Some("clip.wav"));
        assert_eq!(aggregate_single.recording_id.as_deref(), Some("rec-1"));
        assert_eq!(aggregate_single.text, "hello world");
        assert_eq!(aggregate_single.phonemes, None);
        assert_eq!(aggregate_single.segments.len(), 1);
        assert_eq!(aggregate_single.files.len(), 1);

        let second = TranscribeFileOutput {
            source: Some("clip2.wav".into()),
            recording_id: "rec-2".into(),
            text: "second clip".into(),
            phonemes: None,
            no_speech: false,
            segments: vec![TranscribeSegment {
                start_ms: 100,
                end_ms: 900,
                text: "second clip".into(),
            }],
            output_path: None,
        };
        let aggregate_multi = TranscribeOutput::from_files(vec![single, second], false);
        assert_eq!(aggregate_multi.source, None);
        assert_eq!(aggregate_multi.recording_id, None);
        assert_eq!(aggregate_multi.text, "hello world\n\nsecond clip");
        assert_eq!(aggregate_multi.segments.len(), 2);
        assert_eq!(aggregate_multi.files.len(), 2);
        assert_eq!(aggregate_multi.output_path, None);
    }
}
