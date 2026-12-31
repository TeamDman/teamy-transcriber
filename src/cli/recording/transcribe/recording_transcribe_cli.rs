use crate::cli::decode_token_limit::DecodeTokenLimit;
use crate::cli::output::CliOutput;
use crate::cli::recording_chunk_milliseconds::RecordingChunkMilliseconds;
use crate::domain::RecordingId;
use crate::media::AudioProfile;
use crate::native_whisper::whisper::DEFAULT_MAX_DECODE_TOKENS;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::speech::Profile;
use crate::speech::SpeechEngine;
use crate::speech::TimedWord;
use crate::storage::RecordingStore;
use crate::workflow::TranscriptionOptions;
use crate::workflow::TranscriptionSession;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;

/// Summary of a recording transcription run and its transcribed clips.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct RecordingTranscribeReport {
    pub recording_id: String,
    pub backend_id: String,
    pub chunk_count: usize,
    pub cancelled: bool,
    pub no_speech: bool,
    pub chunks: Vec<TranscribedChunkReport>,
}

/// Transcription result for one clip within a recording.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct TranscribedChunkReport {
    /// Word times in milliseconds relative to this clip.
    pub words: Vec<TimedWord>,
    pub clip_id: String,
    pub transcript_id: String,
    pub start_us: u64,
    pub end_us: u64,
    pub audio_path: String,
    pub text: String,
}

/// Run the selected word engine against a prepared recording.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct RecordingTranscribeArgs {
    /// Recording UUID returned by recording create.
    #[facet(args::positional)]
    pub recording_id: RecordingId,
    /// Override the word engine for this job only.
    #[facet(args::named)]
    pub engine: Option<SpeechEngine>,
    /// Model package. Without --engine this is a Whisper override.
    #[facet(args::named)]
    pub model_dir: Option<String>,
    /// Maximum number of decoder tokens generated for each clip.
    #[facet(args::named)]
    pub max_decode_tokens: Option<DecodeTokenLimit>,
    /// Fixed chunk duration in milliseconds (at most 30000); omitted preserves
    /// existing clips or uses prepared speech detection, then 30-second chunks.
    #[facet(args::named)]
    pub chunk_duration_ms: Option<RecordingChunkMilliseconds>,
    /// Bypass the resident model owner for explicit isolated operation.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub no_daemon: bool,
}

impl RecordingTranscribeArgs {
    /// # Errors
    ///
    /// Fails for unprepared recordings, invalid models or when the recording
    /// cannot be committed to the event store.
    pub async fn invoke(
        mut self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancel: &teamy_cancellation::CancellationScope,
    ) -> Result<CliOutput> {
        cancel.bail_if_cancelled()?;
        let options = self.transcription_options(app_home, cache_home)?;
        let id = self.recording_id;
        let report = if !self.no_daemon
            && let Some(mut client) =
                crate::daemon::DaemonClient::connect_for_workload(app_home, cache_home).await?
        {
            self.engine = Some(options.engine);
            self.model_dir = Some(crate::daemon::DaemonClient::caller_path(
                &options.model_dir,
            )?);
            client.transcribe_recording(self, cancel).await?
        } else {
            let store = RecordingStore::new(app_home.as_ref());
            let report = TranscriptionSession::for_home(app_home).transcribe(
                &store,
                id,
                options,
                Some(cancel),
                None,
            )?;
            RecordingTranscribeReport::from_report(id, report)
        };
        Ok(CliOutput::facet(report, None))
    }

    pub(crate) fn transcription_options(
        &self,
        app_home: &AppHome,
        cache_home: &CacheHome,
    ) -> Result<TranscriptionOptions> {
        let model = Profile::resolve(app_home, cache_home, self.engine, self.model_dir.as_deref())?;
        eyre::ensure!(
            model.engine != SpeechEngine::Tinyasr || self.max_decode_tokens.is_none(),
            "--max-decode-tokens applies only to Whisper"
        );
        model.validate()?;
        Ok(TranscriptionOptions {
            chunk_duration_us: self
                .chunk_duration_ms
                .map(RecordingChunkMilliseconds::microseconds),
            profile: AudioProfile::Original,
            engine: model.engine,
            cuda: model.cuda()?,
            model_dir: model.dir,
            max_decode_tokens: self
                .max_decode_tokens
                .map_or(DEFAULT_MAX_DECODE_TOKENS, DecodeTokenLimit::get),
        })
    }
}

impl RecordingTranscribeReport {
    pub(crate) fn from_report(
        id: RecordingId,
        report: crate::workflow::TranscriptionReport,
    ) -> Self {
        let chunks = report
            .chunks
            .into_iter()
            .map(|chunk| TranscribedChunkReport {
                clip_id: chunk.clip_id.to_string(),
                transcript_id: chunk.transcript_id.to_string(),
                start_us: chunk.source_range.start_us,
                end_us: chunk.source_range.end_us,
                audio_path: chunk.audio_path.display().to_string(),
                text: chunk.text,
                words: chunk.words,
            })
            .collect::<Vec<_>>();

        Self {
            recording_id: id.to_string(),
            backend_id: report.backend_id,
            chunk_count: chunks.len(),
            cancelled: report.cancelled,
            no_speech: report.no_speech,
            chunks,
        }
    }
}
