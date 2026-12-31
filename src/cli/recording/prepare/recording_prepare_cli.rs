use crate::cli::output::CliOutput;
use crate::domain::AssetKind;
use crate::domain::RecordingId;
use crate::media::FfmpegMediaAdapter;
use crate::media::MediaAdapter;
use crate::media::WavMediaAdapter;
use crate::paths::AppHome;
use crate::storage::RecordingStore;
use arbitrary::Arbitrary;
use eyre::Context;
use eyre::Result;
use facet::Facet;
use figue as args;
use std::path::Path;

/// Metadata for normalized 16 kHz mono recording audio.
#[derive(Facet, Debug)]
pub struct RecordingPrepareReport {
    pub recording_id: String,
    pub normalized_path: String,
    pub duration_us: u64,
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub frame_count: u64,
}

/// Normalize a persisted WAV source into mono 16 kHz audio.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct RecordingPrepareArgs {
    /// Recording UUID returned by recording create.
    #[facet(args::positional)]
    pub recording_id: RecordingId,
}

impl RecordingPrepareArgs {
    /// # Errors
    ///
    /// Returns an error when the recording cannot be loaded or the WAV source
    /// cannot be normalized.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self, app_home: &AppHome) -> Result<CliOutput> {
        let store = RecordingStore::new(app_home.as_ref());
        let _pin = store.pin(self.recording_id)?;
        let recording = store
            .load_recording(self.recording_id)
            .wrap_err("failed to load recording manifest")?;
        let source = Path::new(&recording.source.path);
        let output_dir = store.recording_dir(self.recording_id).join("audio");
        let prepared = match recording.source.kind {
            AssetKind::AudioFile
            | AssetKind::MicrophoneRecording
            | AssetKind::PlaybackRecording
                if source.extension().is_some_and(|extension| {
                    extension.to_string_lossy().eq_ignore_ascii_case("wav")
                }) =>
            {
                WavMediaAdapter
                    .prepare_audio(source, &output_dir)
                    .wrap_err("failed to normalize WAV source")?
            }
            AssetKind::AudioFile
            | AssetKind::VideoFile
            | AssetKind::MicrophoneRecording
            | AssetKind::PlaybackRecording => FfmpegMediaAdapter::from_environment()
                .prepare_audio(source, &output_dir)
                .wrap_err("failed to normalize source through ffmpeg")?,
        };

        Ok(CliOutput::facet(
            RecordingPrepareReport {
                recording_id: self.recording_id.to_string(),
                normalized_path: prepared.path.display().to_string(),
                duration_us: prepared.metadata.duration_us,
                sample_rate_hz: prepared.metadata.sample_rate_hz,
                channels: prepared.metadata.channels,
                frame_count: prepared.metadata.frame_count,
            },
            None, /* Media duration and normalization work are unbounded. */
        ))
    }
}
