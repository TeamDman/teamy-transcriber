use crate::cli::output::CliOutput;
use crate::daemon::DaemonClient;
use crate::daemon::StudioWindowCommand;
use crate::daemon::StudioWindowReply;
use crate::domain::RecordingId;
use crate::live_microphone::recovery::RecoveryAction;
use crate::live_microphone::recovery::RecoveryJob;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use facet::Facet;
use figue as args;
use std::sync::Arc;
use teamy_cancellation::CancellationScope;

/// Inspect pending audio, retry missing inference, or flush files in the owning process.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct RecordingRecoveryArgs {
    /// Save pending files without running recognition again. Defaults to a read-only status.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub flush: bool,
    /// Flush one recording and the journal rows needed to reach it. Requires --flush.
    #[facet(args::named)]
    pub id: Option<RecordingId>,
    /// Retry only failed streams on this in-memory window, never a saved source.
    #[facet(args::named)]
    pub retry: Option<RecordingId>,
    /// Target only the Studio private library.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub private: bool,
    /// Target the regular daemon listener directly, even with a Studio window.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub daemon: bool,
    /// Target a particular Studio window.
    #[facet(args::named)]
    pub hwnd: Option<isize>,
}

impl RecordingRecoveryArgs {
    pub(crate) async fn run(
        self,
        home: &AppHome,
        cache: &CacheHome,
        cancel: &CancellationScope,
    ) -> Result<CliOutput> {
        ensure!(self.flush || self.id.is_none(), "--id requires --flush");
        ensure!(
            !self.flush || self.retry.is_none(),
            "choose --flush or --retry"
        );
        let action = if self.flush {
            RecoveryAction::Flush {
                recording_id: self.id,
            }
        } else if let Some(recording_id) = self.retry {
            RecoveryAction::RetryMissing { recording_id }
        } else {
            RecoveryAction::Status
        };
        execute(
            home,
            cache,
            cancel,
            action,
            self.private,
            self.daemon,
            self.hwnd,
        )
        .await
    }
}

pub(crate) async fn execute(
    home: &AppHome,
    cache: &CacheHome,
    cancel: &CancellationScope,
    action: RecoveryAction,
    private: bool,
    daemon: bool,
    hwnd: Option<isize>,
) -> Result<CliOutput> {
    cancel.bail_if_cancelled()?;
    ensure!(
        !daemon || (!private && hwnd.is_none()),
        "the daemon holds only regular recordings. Choose either --daemon or a Studio owner"
    );
    let report = if let Some(mut owner) = DaemonClient::connect_if_running(home).await? {
        owner.require_recovery()?;
        if !daemon && (hwnd.is_some() || private || owner.status().await?.studio_windows > 0) {
            let command = StudioWindowCommand::Recovery { action, private };
            match owner.transcript_control(hwnd, command, cancel).await? {
                StudioWindowReply::Recovery { report } => report,
                StudioWindowReply::Error { message } => return Err(eyre!("{message}")),
                _ => {
                    return Err(eyre!(
                        "unexpected Studio response. Check recovery status before retrying"
                    ));
                }
            }
        } else {
            owner.recover(action).await?
        }
    } else {
        ensure!(
            matches!(action, RecoveryAction::RetryRecording { .. }) && hwnd.is_none() && !daemon,
            "no connected owner. In-memory recovery is only available in the original process. Use recording retry for a saved source"
        );
        let worker = RecoveryJob {
            home: home.clone(),
            cache: cache.clone(),
            queue: Arc::default(),
            private,
            local_cache: None,
            scheduler: None,
        };
        let mut report = tokio::task::spawn_blocking(move || worker.run(action))
            .await??
            .report;
        if report.unsaved() {
            let message = "This one-shot command cannot retain unsaved memory after exit. The original recording is unchanged. Check model availability and storage, then use recording retry for failed streams.";
            report.pcm_bytes = 0;
            for item in report.pending.iter_mut().chain(&mut report.attempt) {
                item.can_retry = false;
                item.can_flush = false;
                item.issue = Some(message.into());
            }
            report.issue = Some(message.into());
        }
        report
    };
    Ok(CliOutput::facet(report, None))
}
