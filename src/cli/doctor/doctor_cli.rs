use crate::cli::output::CliOutput;
use crate::media::FfmpegMediaAdapter;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::native_whisper::whisper::DEFAULT_MAX_DECODE_TOKENS;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::WhisperModelDir;
use crate::transcription::LocalModelInventory;
use crate::transcription::NativeWhisperBackend;
use crate::transcription::NativeWhisperConfig;
use crate::transcription::RuntimeAssetStatus;
use crate::transcription::TranscriptionBackend;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use std::time::Duration;

/// Local paths and transcription-runtime readiness summary.
#[derive(Facet, Debug)]
pub struct DoctorReport {
    pub app_home: String,
    pub app_home_exists: bool,
    pub cache_home: String,
    pub cache_home_exists: bool,
    pub model_home: String,
    pub model_home_exists: bool,
    pub model_file_count: usize,
    pub native_backend: String,
    pub model_status: RuntimeAssetStatus,
    pub weights_status: RuntimeAssetStatus,
    pub dims_status: RuntimeAssetStatus,
    pub tokenizer_status: RuntimeAssetStatus,
    pub ffmpeg_executable: String,
    pub ffprobe_executable: String,
}

/// Report local application paths and native Rust Whisper readiness.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct DoctorArgs;

impl DoctorArgs {
    /// # Errors
    ///
    /// This function returns an error if the platform application paths cannot be resolved.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self, app_home: &AppHome, cache_home: &CacheHome) -> Result<CliOutput> {
        let model_home = WhisperModelDir::resolve(app_home, cache_home)?;
        let model_inventory = LocalModelInventory::inspect(model_home.as_ref())?;
        let backend = NativeWhisperBackend::new(NativeWhisperConfig {
            cuda: CudaWhisperOptions::default(),
            model_dir: model_home.to_path_buf(),
            max_decode_tokens: DEFAULT_MAX_DECODE_TOKENS,
        });
        let readiness = backend.readiness();
        let media_adapter = FfmpegMediaAdapter::from_environment();

        Ok(CliOutput::facet(
            DoctorReport {
                app_home: app_home.display().to_string(),
                app_home_exists: app_home.exists(),
                cache_home: cache_home.display().to_string(),
                cache_home_exists: cache_home.exists(),
                model_home: model_home.display().to_string(),
                model_home_exists: model_inventory.exists,
                model_file_count: model_inventory.file_count,
                native_backend: backend.capabilities().backend_id,
                model_status: readiness.model_dir,
                weights_status: readiness.weights,
                dims_status: readiness.dims,
                tokenizer_status: readiness.tokenizer,
                ffmpeg_executable: media_adapter.ffmpeg_executable.display().to_string(),
                ffprobe_executable: media_adapter.ffprobe_executable.display().to_string(),
            },
            Some(Duration::from_secs(5)),
        ))
    }
}
