use crate::cli::output::CliOutput;
use crate::daemon::DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES;
use crate::daemon::DaemonHost;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;
use teamy_cancellation::CancellationToken;

/// Start the resident shared-model daemon until stopped, cancelled, or idle timeout elapses.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct DaemonStartArgs {
    /// Minutes with zero open Studio windows and zero active sessions before auto-exiting (`0` disables auto-exit; default 15).
    #[facet(args::named)]
    pub idle_timeout_minutes: Option<u32>,
}

impl DaemonStartArgs {
    /// # Errors
    ///
    /// Returns an error if another daemon already owns `app_home` or IPC startup fails.
    pub async fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        let idle_timeout_minutes = self
            .idle_timeout_minutes
            .unwrap_or(DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES);
        let host_token = CancellationToken::new();
        let host = DaemonHost::start(
            app_home.clone(),
            cache_home.clone(),
            idle_timeout_minutes,
            host_token.clone(),
        )
        .await?;
        tracing::info!(
            pid = std::process::id(),
            endpoint = %host.endpoint().address,
            idle_timeout_minutes,
            "Resident teamy-transcriber daemon listening"
        );
        tokio::select! {
            () = cancellation.cancelled() => {
                host_token.request_cancel("daemon interrupted by cancellation signal");
                host.wait_for_shutdown().await;
            }
            () = host.wait_for_shutdown() => {}
        }
        Ok(CliOutput::none(None))
    }
}
