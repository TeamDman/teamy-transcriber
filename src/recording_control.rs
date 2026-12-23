//! Expiring recording-control rendezvous signal between CLI/CTMP and Studio.

use crate::paths::AppHome;
use eyre::Context;
use eyre::Result;
use facet::Facet;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

const CONTROL_FILE: &str = "recording-control.json";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Facet)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum RecordingControlAction {
    Start,
    Stop,
    Toggle,
}

#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct RecordingControlStatus {
    pub desired_state: String,
    pub last_action: Option<RecordingControlAction>,
    pub updated_at: Option<String>,
    pub studio_running: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Facet)]
struct StoredControl {
    desired_recording: bool,
    last_action: RecordingControlAction,
    updated_at: String,
}

fn control_path(home: &AppHome) -> PathBuf {
    home.file_path(CONTROL_FILE)
}

fn studio_lock_active(home: &AppHome) -> bool {
    let path = home.file_path("studio-settings.lock");
    let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(_) => true,
    }
}

fn read_stored(home: &AppHome) -> Result<Option<StoredControl>> {
    let path = control_path(home);
    match fs::read(&path) {
        Ok(bytes) => Ok(Some(facet_json::from_slice(&bytes).wrap_err_with(
            || format!("invalid recording control file {}", path.display()),
        )?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).wrap_err_with(|| format!("reading {}", path.display())),
    }
}

/// Inspect the current persisted recording control state.
///
/// # Errors
///
/// Returns an error if the control file exists and cannot be read or decoded.
pub fn inspect(home: &AppHome) -> Result<RecordingControlStatus> {
    let stored = read_stored(home)?;
    let studio_running = studio_lock_active(home);
    Ok(match stored {
        Some(stored) => RecordingControlStatus {
            desired_state: if stored.desired_recording {
                "recording".to_owned()
            } else {
                "stopped".to_owned()
            },
            last_action: Some(stored.last_action),
            updated_at: Some(stored.updated_at),
            studio_running,
        },
        None => RecordingControlStatus {
            desired_state: if studio_running {
                "studio-managed".to_owned()
            } else {
                "stopped".to_owned()
            },
            last_action: None,
            updated_at: None,
            studio_running,
        },
    })
}

/// Persist a recording state transition (`start`, `stop`, or `toggle`).
///
/// # Errors
///
/// Returns an error if the application home directory or control file cannot be updated.
pub fn apply(home: &AppHome, action: RecordingControlAction) -> Result<RecordingControlStatus> {
    home.ensure_dir()?;
    let previous = read_stored(home)?;
    let desired_recording = match action {
        RecordingControlAction::Start => true,
        RecordingControlAction::Stop => false,
        RecordingControlAction::Toggle => !previous.is_some_and(|state| state.desired_recording),
    };
    let updated_at = chrono::Utc::now().to_rfc3339();
    let stored = StoredControl {
        desired_recording,
        last_action: action,
        updated_at: updated_at.clone(),
    };
    let encoded = facet_json::to_string_pretty(&stored)?;
    let path = control_path(home);
    let temp = home.file_path(&format!(".recording-control-{}.tmp", uuid::Uuid::new_v4()));
    let write_result: Result<()> = (|| {
        fs::write(&temp, encoded)?;
        fs::rename(&temp, &path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _cleanup = fs::remove_file(&temp);
    }
    write_result.wrap_err("saving recording control state")?;
    Ok(RecordingControlStatus {
        desired_state: if desired_recording {
            "recording".to_owned()
        } else {
            "stopped".to_owned()
        },
        last_action: Some(action),
        updated_at: Some(updated_at),
        studio_running: studio_lock_active(home),
    })
}
