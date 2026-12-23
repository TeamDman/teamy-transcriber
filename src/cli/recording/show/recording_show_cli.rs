use crate::cli::output::CliOutput;
use crate::domain::ClipStatus;
use crate::domain::RecordingId;
use crate::domain::RecordingStatus;
use crate::paths::AppHome;
use crate::recording_control;
use crate::storage::RecordingStore;
use arbitrary::Arbitrary;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use cloud_terrastodon_registry::SingleActionSubspace;
use eyre::Context;
use eyre::Result;
use facet::Facet;
use figue as args;
use std::time::Duration;
use teamy_cancellation::CancellationScope;

#[derive(Facet, Debug)]
pub struct RecordingShowReport {
    pub recording_id: Option<String>,
    pub source_path: Option<String>,
    pub status: Option<RecordingStatus>,
    pub failure: Option<String>,
    pub clip_count: usize,
    pub transcript_count: usize,
    pub clips: Vec<RecordingClipReport>,
    pub desired_state: String,
    pub studio_running: bool,
    pub saved_recording_count: usize,
}

#[derive(Facet, Debug)]
pub struct RecordingClipReport {
    pub clip_id: String,
    pub start_us: u64,
    pub end_us: u64,
    pub status: ClipStatus,
    pub failure: Option<String>,
}

/// Show one persisted recording manifest, or inspect current live recording state when omitted.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct RecordingShowArgs {
    /// Optional recording UUID returned by `recording create`.
    #[facet(args::positional, default)]
    pub recording_id: Option<RecordingId>,
}

cloud_terrastodon_registry::register_thing!(RecordingShowArgs);
cloud_terrastodon_registry::register_operation!(RecordingShowArgs, provider);

impl ProviderOperation for RecordingShowArgs {
    type Service = AppHome;
    type Output = RecordingShowReport;
    type Error = eyre::Report;
    type Subspace = SingleActionSubspace;

    fn subspace(&self) -> Self::Subspace {
        Self::Subspace::Default
    }

    fn subspace_spec(_: Self::Subspace) -> ActionSubspaceSpec {
        ActionSubspaceSpec::leaf(&[Effect::Read])
    }

    fn invoke<'a>(
        self,
        service: &'a Self::Service,
        scope: &'a CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            self.report(service)
        })
    }
}

impl RecordingShowArgs {
    /// # Errors
    ///
    /// Returns an error when the recording ID is invalid or its manifest cannot be loaded.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self, app_home: &AppHome) -> Result<CliOutput> {
        Ok(CliOutput::facet(
            self.report(app_home)?,
            Some(Duration::from_secs(1)),
        ))
    }

    fn report(self, app_home: &AppHome) -> Result<RecordingShowReport> {
        let control = recording_control::inspect(app_home)?;
        let store = RecordingStore::new(app_home.as_ref());
        let saved_recording_count = store
            .list_recordings()
            .map_or(0, |recordings| recordings.len());
        let Some(recording_id) = self.recording_id else {
            return Ok(RecordingShowReport {
                recording_id: None,
                source_path: None,
                status: None,
                failure: None,
                clip_count: 0,
                transcript_count: 0,
                clips: Vec::new(),
                desired_state: control.desired_state,
                studio_running: control.studio_running,
                saved_recording_count,
            });
        };
        let recording = store
            .load_recording(recording_id)
            .wrap_err("failed to load recording manifest")?;

        Ok(RecordingShowReport {
            recording_id: Some(recording.id.to_string()),
            source_path: Some(recording.source.path),
            status: Some(recording.status),
            failure: recording.failure,
            clip_count: recording.clips.len(),
            transcript_count: recording.transcripts.len(),
            clips: recording
                .clips
                .into_iter()
                .map(|clip| RecordingClipReport {
                    clip_id: clip.id.to_string(),
                    start_us: clip.source_range.start_us,
                    end_us: clip.source_range.end_us,
                    status: clip.status,
                    failure: clip.failure,
                })
                .collect(),
            desired_state: control.desired_state,
            studio_running: control.studio_running,
            saved_recording_count,
        })
    }
}
