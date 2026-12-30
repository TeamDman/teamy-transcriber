use crate::cli::output::CliOutput;
use crate::daemon::DaemonClient;
use crate::daemon::SessionEvent;
use crate::paths::AppHome;
use arbitrary::Arbitrary;
use eyre::Result;
use eyre::bail;
use eyre::eyre;
use facet::Facet;
use figue as args;
use std::io::Write;
use teamy_cancellation::CancellationScope;
use teamy_cancellation::CancellationToken;

/// Attach a read-only live view to an active daemon microphone session's event stream.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct DaemonAttuneArgs {
    /// Active session UUID from `daemon status`; omitted auto-selects when exactly one session is active.
    #[facet(args::positional)]
    pub session_id: Option<String>,
}

impl DaemonAttuneArgs {
    /// # Errors
    ///
    /// Returns an error if no daemon is running, no unambiguous active session exists, or IPC fails.
    pub async fn invoke(
        self,
        app_home: &AppHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        let target_id = if let Some(id) = self.session_id {
            id
        } else {
            let Some(mut status_client) = DaemonClient::connect_if_running(app_home).await? else {
                bail!("no resident teamy-transcriber daemon is running");
            };
            let status = status_client.status().await?;
            match status.active_sessions.as_slice() {
                [] => return Err(eyre!("no active daemon microphone sessions to attune to")),
                [only] => only.session_id.clone(),
                many => {
                    let listing = many
                        .iter()
                        .map(|session| format!("{} ({})", session.session_id, session.label))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(eyre!(
                        "multiple active daemon sessions exist; pass a session ID: {listing}"
                    ));
                }
            }
        };

        let Some(mut client) = DaemonClient::connect_if_running(app_home).await? else {
            bail!("no resident teamy-transcriber daemon is running");
        };
        let cancel_token = CancellationToken::new();
        let watcher_token = cancel_token.clone();
        let scope_cancel = cancellation.clone();
        let watcher = tokio::spawn(async move {
            scope_cancel.cancelled().await;
            watcher_token.request_cancel("daemon attune cancelled");
        });
        let outcome = client
            .attune_session(&target_id, &cancel_token, |event| {
                let mut stdout = std::io::stdout().lock();
                match event {
                    SessionEvent::Utterance {
                        timestamp,
                        text,
                        phonemes,
                        ..
                    } => {
                        if let Some(ipa) = phonemes {
                            writeln!(stdout, "[{timestamp}] [IPA] {ipa}")?;
                        }
                        if !text.is_empty() {
                            writeln!(stdout, "[{timestamp}] {text}")?;
                        }
                        stdout.flush()?;
                    }
                    SessionEvent::AudioLevel { .. } => {}
                    SessionEvent::Status { message, .. } => {
                        writeln!(stdout, "[status] {message}")?;
                        stdout.flush()?;
                    }
                    SessionEvent::Ended { reason, .. } => {
                        writeln!(stdout, "[ended] Session ended: {reason}")?;
                        stdout.flush()?;
                    }
                }
                Ok(())
            })
            .await;
        watcher.abort();
        outcome?;
        Ok(CliOutput::none(None))
    }
}
