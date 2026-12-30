use crate::cli::output::CliOutput;
use crate::cli::output::CliOutputValue;
use crate::cli::output::OutputFormat;
use crate::cli::output::write_facet;
use crate::domain::AppState;
use crate::domain::Command;
use crate::domain::RecordingId;
use crate::domain::SourceAsset;
use crate::paths::AppHome;
use crate::paths::PhoneModelDir;
use crate::paths::PhoneModelDirSelection;
use crate::phone_runtime::PhoneChunk;
use crate::storage::RecordingStore;
use arbitrary::Arbitrary;
use eyre::Context;
use eyre::Result;
use facet::Facet;
use figue as args;
use std::io::Write;
use std::path::Path;
use teamy_cancellation::CancellationScope;
use teamy_whisper_native::CudaDeviceIndex;

/// Recognize IPA phones directly from audio/video using native CUDA `PhoneticXeus`.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct PhonesArgs {
    /// Audio or video file to recognize.
    #[facet(args::positional)]
    pub source: String,
    /// Canonical `PhoneticXeus` folder; defaults to selection, environment, or hf cache.
    #[facet(args::named)]
    pub model_dir: Option<String>,
}
/// IPA phone recognition report for a media file.
#[derive(Facet, Debug)]
pub struct PhonesReport {
    recording_id: String,
    chunks: Vec<PhoneChunk>,
}
impl PhonesArgs {
    /// # Errors
    /// Returns source/model/audio/output errors, retaining created recordings.
    pub fn invoke(self, app_home: &AppHome, cancellation: &CancellationScope) -> Result<CliOutput> {
        let source = Path::new(&self.source)
            .canonicalize()
            .wrap_err("phone source is unavailable")?;
        let model_dir = PhoneModelDir::resolve(app_home, self.model_dir.as_deref())?;
        let model = model_dir
            .load(CudaDeviceIndex::FIRST)
            .map_err(|error| eyre::eyre!("{error:#}"))?;
        cancellation.bail_if_cancelled()?;
        let store = RecordingStore::new(app_home.as_ref());
        let id = RecordingId::new();
        let run = (|| -> Result<CliOutput> {
            store.apply_command(
                &mut AppState::new(),
                Command::CreateRecording {
                    recording_id: id,
                    source: SourceAsset::new(
                        crate::workflow::asset_kind_for_path(&source),
                        &source,
                    )?,
                },
            )?;
            let audio = crate::workflow::prepare_recording(&store, id)?;
            let chunks = crate::phone_runtime::recognize_wav(
                &model,
                &audio.normalized_path,
                Some(cancellation),
            )?;
            let report = PhonesReport {
                recording_id: id.to_string(),
                chunks,
            };
            std::fs::write(
                store.recording_dir(id).join("phones.json"),
                facet_json::to_string_pretty(&report)?,
            )?;
            tracing::info!("Phone results and prepared audio retained in recording {id}.");
            Ok(CliOutput::custom(
                report, None, /* Media duration and phone inference work are unbounded. */
            ))
        })();
        run.wrap_err_with(||format!("Phone recognition failed; recording {id} was retained if created. Retry the source file; find saved audio with recording list."))
    }
}
impl CliOutputValue for PhonesReport {
    fn default_format(&self) -> Option<OutputFormat> {
        Some(OutputFormat::Text)
    }
    fn write_to(
        &self,
        format: OutputFormat,
        stdout_is_terminal: bool,
        writer: &mut dyn Write,
    ) -> Result<()> {
        match format {
            OutputFormat::Text => {
                for (index, chunk) in self.chunks.iter().enumerate() {
                    if index != 0 {
                        writer.write_all(b"\n")?;
                    }
                    writer.write_all(chunk.ipa.as_bytes())?;
                }
                Ok(())
            }
            OutputFormat::Json => write_facet(self, format, stdout_is_terminal, writer),
            OutputFormat::Csv => {
                eyre::bail!("phone output supports text or JSON");
            }
        }
    }
}
