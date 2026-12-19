use super::batch;
use crate::cli::cuda_whisper_options::resolve_cuda_whisper_options;
use crate::cli::decode_token_limit::DecodeTokenLimit;
use crate::cli::output::CliOutput;
use crate::cli::output::CliOutputValue;
use crate::cli::output::OutputFormat;
use crate::cli::output::write_facet;
use crate::cli::recording::create::RecordingKind;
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
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use figue as args;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use teamy_cancellation::CancellationScope;
use teamy_whisper_native::CudaDeviceIndex;

/// Import, prepare and transcribe media; remove intermediate work after successful output.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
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
    /// # Errors
    /// Returns a stage-specific error, retaining created recordings for --resume.
    pub fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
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

    fn run_one(
        &self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        source: Option<PathBuf>,
        output_path: Option<&Path>,
        cancellation: &CancellationScope,
        model: &mut Option<ResidentModel>,
    ) -> Result<TranscribeOutput> {
        cancellation.bail_if_cancelled()?;
        let recovery = Recovery {
            store: RecordingStore::new(app_home.as_ref()),
            id: self.resume.unwrap_or_default(),
            phonemes: self.phonemes,
        };
        let id = recovery.id;
        if let Some(path) = source {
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
        } else {
            recovery
                .store
                .load_recording(id)
                .map_err(|error| recovery.error("resume", error.into()))?;
        }
        let report = self
            .run(
                app_home,
                cache_home,
                &recovery,
                output_path,
                cancellation,
                model,
            )
            .map_err(|error| recovery.error("transcription workflow", error))?;
        Ok(TranscribeOutput {
            report,
            recovery,
            cancellation: cancellation.clone(),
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

    fn run(
        &self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        recovery: &Recovery,
        output_path: Option<&Path>,
        cancellation: &CancellationScope,
        model: &mut Option<ResidentModel>,
    ) -> Result<TranscribeReport> {
        cancellation.bail_if_cancelled()?;
        let model = match model {
            Some(existing) => existing,
            None => model.insert(self.load_model(app_home, cache_home)?),
        };
        let audio = Self::prepare_audio(recovery)?;
        cancellation.bail_if_cancelled()?;
        let (text, no_speech, chunk_count) = match model {
            ResidentModel::Phones(model) => {
                let chunks = crate::phone_runtime::recognize_wav(model, &audio, Some(cancellation))
                    .wrap_err("phone recognition")?;
                cancellation.bail_if_cancelled()?;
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
                (text, no_speech, chunk_count)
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
                let text = report
                    .chunks
                    .iter()
                    .map(|chunk| chunk.text.trim())
                    .collect::<Vec<_>>()
                    .join("\n");
                (text, report.no_speech, report.chunks.len())
            }
        };
        if !self.keep_recording {
            recovery.checked_directory()?;
        }
        if let Some(path) = output_path {
            let parent = batch::canonical_parent(path)?;
            ensure!(
                !parent.starts_with(recovery.store.recording_dir(recovery.id).canonicalize()?),
                "output must be outside the recording directory"
            );
            let filename = path
                .file_name()
                .ok_or_else(|| eyre::eyre!("missing output filename"))?;
            batch::publish_new(&parent.join(filename), &text, cancellation)?;
        }
        Ok(TranscribeReport {
            recording_id: recovery.id.to_string(),
            text,
            no_speech,
            chunk_count,
            cleanup_requested: !self.keep_recording,
            output_path: output_path.map(|path| path.display().to_string()),
        })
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
struct TranscribeOutput {
    report: TranscribeReport,
    recovery: Recovery,
    cancellation: CancellationScope,
}

impl CliOutputValue for TranscribeOutput {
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
        if self.report.cleanup_requested {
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
    use teamy_cancellation::CancellationToken;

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
        let output = CliOutput::custom(
            TranscribeOutput {
                report,
                recovery: Recovery {
                    store,
                    id,
                    phonemes: false,
                },
                cancellation,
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
}
