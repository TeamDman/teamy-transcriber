use super::daemon_host::DaemonHost;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use eyre::Result;
use std::sync::Arc;
use std::sync::mpsc::sync_channel;
use std::thread::JoinHandle;
use teamy_cancellation::CancellationToken;

/// Owns a background Tokio runtime hosting an in-process [`DaemonHost`] for Studio GUI.
pub struct DaemonRuntimeHandle {
    host: Arc<DaemonHost>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for DaemonRuntimeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonRuntimeHandle")
            .field("endpoint", self.host.endpoint())
            .finish_non_exhaustive()
    }
}

impl DaemonRuntimeHandle {
    /// Start an in-process resident [`DaemonHost`] on a dedicated background Tokio runtime thread.
    ///
    /// # Errors
    ///
    /// Returns an error if another daemon already holds `app_home` or runtime startup fails.
    pub fn start(
        app_home: AppHome,
        cache_home: CacheHome,
        idle_timeout_minutes: u32,
        cancellation: CancellationToken,
    ) -> Result<Self> {
        let (ready_tx, ready_rx) = sync_channel::<Result<Arc<DaemonHost>, String>>(1);
        let thread = std::thread::Builder::new()
            .name("studio-daemon-runtime".to_owned())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(error) => {
                        let _ = ready_tx.send(Err(format!("daemon runtime build failed: {error}")));
                        return;
                    }
                };
                runtime.block_on(async move {
                    match DaemonHost::start(
                        app_home,
                        cache_home,
                        idle_timeout_minutes,
                        cancellation,
                    )
                    .await
                    {
                        Ok(host) => {
                            let host_for_wait = Arc::clone(&host);
                            if ready_tx.send(Ok(host)).is_ok() {
                                host_for_wait.wait_for_shutdown().await;
                            }
                        }
                        Err(error) => {
                            let _ = ready_tx.send(Err(format!("{error:#}")));
                        }
                    }
                });
            })
            .map_err(|error| eyre::eyre!("could not start studio daemon thread: {error}"))?;

        match ready_rx.recv() {
            Ok(Ok(host)) => Ok(Self {
                host,
                thread: Some(thread),
            }),
            Ok(Err(message)) => {
                let _ = thread.join();
                Err(eyre::eyre!("{message}"))
            }
            Err(_) => {
                let _ = thread.join();
                Err(eyre::eyre!("studio daemon thread exited before startup"))
            }
        }
    }

    /// Borrow the hosted [`DaemonHost`].
    #[must_use]
    pub const fn host(&self) -> &Arc<DaemonHost> {
        &self.host
    }

    /// Shut down the hosted daemon cleanly and join its runtime thread.
    pub fn shutdown(&mut self, reason: &str) {
        self.host.request_shutdown(reason);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for DaemonRuntimeHandle {
    fn drop(&mut self) {
        self.shutdown("studio daemon handle dropped");
    }
}
