use crate::paths::AppHome;
use chrono::SecondsFormat;
use chrono::Utc;
use eyre::Context;
use eyre::Result;
use facet::Facet;
use std::fs;
use std::fs::File;
use std::io::ErrorKind;
use std::io::Write;
use std::path::PathBuf;
use uuid::Uuid;

/// Local daemon IPC wire protocol version.
pub const DAEMON_PROTOCOL_VERSION: u32 = 1;
const ENDPOINT_FILE_NAME: &str = "daemon-endpoint.json";

/// Discovery metadata written atomically inside `AppHome` by the active resident daemon.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct DaemonEndpoint {
    pub protocol: u32,
    /// Older hosts must never silently discard a word-engine selection.
    #[facet(default)]
    pub speech_selection: bool,
    #[facet(default)]
    pub window_pcm: bool,
    #[facet(default)]
    pub tinyasr_cpu: bool,
    pub pid: u32,
    pub address: String,
    pub started_at: String,
    pub idle_timeout_minutes: u32,
    pub app_home: String,
}

impl DaemonEndpoint {
    /// Construct a fresh endpoint record with a unique local transport address.
    #[must_use]
    pub fn new(app_home: &AppHome, idle_timeout_minutes: u32, address: String) -> Self {
        Self {
            protocol: DAEMON_PROTOCOL_VERSION,
            speech_selection: true,
            window_pcm: true,
            tinyasr_cpu: cfg!(feature = "tinyasr-cpu"),
            pid: std::process::id(),
            address,
            started_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            idle_timeout_minutes,
            app_home: app_home.display().to_string(),
        }
    }

    /// Generate a fresh Windows named-pipe path for one daemon instance.
    #[cfg(windows)]
    #[must_use]
    pub fn generate_pipe_address() -> String {
        format!(r"\\.\pipe\teamy-transcriber-daemon-{}", Uuid::new_v4())
    }

    /// Path of the endpoint discovery file under `app_home`.
    #[must_use]
    pub fn file_path(app_home: &AppHome) -> PathBuf {
        app_home.file_path(ENDPOINT_FILE_NAME)
    }

    /// Atomically persist this endpoint descriptor into `app_home`.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory or temporary file cannot be written or renamed.
    pub fn publish(&self, app_home: &AppHome) -> Result<()> {
        app_home.ensure_dir()?;
        let path = Self::file_path(app_home);
        let temp = app_home.file_path(&format!(".daemon-endpoint-{}.tmp", Uuid::new_v4()));
        let encoded = facet_json::to_string_pretty(self)?;
        let write_result = (|| -> Result<()> {
            let mut file = File::create_new(&temp)?;
            file.write_all(encoded.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, &path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        write_result.wrap_err_with(|| format!("publishing daemon endpoint {}", path.display()))
    }

    /// Load the endpoint descriptor from `app_home`, returning `Ok(None)` when absent.
    ///
    /// # Errors
    ///
    /// Returns an error if the file exists but cannot be read or parsed.
    pub fn load(app_home: &AppHome) -> Result<Option<Self>> {
        let path = Self::file_path(app_home);
        match fs::read(&path) {
            Ok(bytes) => {
                let endpoint: Self = facet_json::from_slice(&bytes)
                    .wrap_err_with(|| format!("invalid daemon endpoint file {}", path.display()))?;
                if endpoint.protocol != DAEMON_PROTOCOL_VERSION || endpoint.address.is_empty() {
                    return Ok(None);
                }
                Ok(Some(endpoint))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(error).wrap_err_with(|| format!("reading daemon endpoint {}", path.display()))
            }
        }
    }

    /// Remove `daemon-endpoint.json` only if it still points to `expected_address`.
    ///
    /// # Errors
    ///
    /// Returns an error if removing an existing matching file fails.
    pub fn remove_if_matching(app_home: &AppHome, expected_address: &str) -> Result<()> {
        if let Ok(Some(current)) = Self::load(app_home)
            && current.address != expected_address
        {
            return Ok(());
        }
        let path = Self::file_path(app_home);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).wrap_err_with(|| format!("removing daemon endpoint {}", path.display()))
            }
        }
    }

    /// Remove a stale endpoint descriptor when the daemon lock is not held.
    pub fn remove_if_stale(app_home: &AppHome) {
        let lock_path = app_home.file_path("daemon.lock");
        let is_locked = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .is_ok_and(|file| match file.try_lock() {
                Ok(()) => {
                    let _ = file.unlock();
                    false
                }
                Err(_) => true,
            });
        if !is_locked {
            let _ = fs::remove_file(Self::file_path(app_home));
        }
    }
}
