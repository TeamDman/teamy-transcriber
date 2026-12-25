use super::daemon_endpoint::DaemonEndpoint;
use crate::paths::AppHome;
use eyre::Context;
use eyre::Result;
use std::fs;
use std::fs::File;

/// Exclusive process lock file guaranteeing at most one resident daemon per [`AppHome`].
#[derive(Debug)]
pub struct DaemonLockGuard {
    app_home: AppHome,
    endpoint_address: Option<String>,
    _lock_file: File,
}

impl DaemonLockGuard {
    /// Acquire the exclusive daemon lock for `app_home`.
    ///
    /// # Errors
    ///
    /// Returns an error if another resident daemon already holds the lock for `app_home`.
    pub fn acquire(app_home: &AppHome) -> Result<Self> {
        app_home.ensure_dir()?;
        let path = app_home.file_path("daemon.lock");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .wrap_err_with(|| format!("opening daemon lock {}", path.display()))?;
        file.try_lock()
            .wrap_err("another teamy-transcriber daemon is already running for this app home")?;
        Ok(Self {
            app_home: app_home.clone(),
            endpoint_address: None,
            _lock_file: file,
        })
    }

    /// Record the published endpoint address so dropping this guard removes only our endpoint file.
    pub fn set_endpoint_address(&mut self, address: String) {
        self.endpoint_address = Some(address);
    }
}

impl Drop for DaemonLockGuard {
    fn drop(&mut self) {
        if let Some(address) = &self.endpoint_address {
            let _ = DaemonEndpoint::remove_if_matching(&self.app_home, address);
        }
    }
}
