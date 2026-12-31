//! The app-home model lock spans the detached host and direct capture paths.
//! Keep the file in place. The kernel releases the lock even after a crash.
use crate::daemon::DaemonEndpoint;
use crate::paths::AppHome;
use eyre::Result;
use eyre::ensure;
use std::fs::File;
use std::sync::Arc;
use std::sync::Weak;

/// In-process library sessions without an app home are caller-managed.
/// Production entry points always supply the regular (also for Private) home.
#[derive(Debug, Default)]
pub(crate) struct WordSlot {
    home: Option<AppHome>,
    pending: Weak<File>,
    resident: Option<Arc<File>>,
}

impl WordSlot {
    pub(crate) fn for_home(home: &AppHome) -> Self {
        Self {
            home: Some(home.clone()),
            ..Self::default()
        }
    }

    /// Reserve before acquiring a capture device. An abandoned warmup
    /// releases immediately unless an earlier model still owns this slot.
    pub(crate) fn reserve(&mut self) -> Result<Option<Arc<File>>> {
        let Some(home) = &self.home else {
            return Ok(None);
        };
        if let Some(held) = self.pending.upgrade() {
            return Ok(Some(held));
        }
        home.ensure_dir()?;
        // A pre-picker host cannot participate in this lock. Refuse a
        // silent fallback to an additional loader in the same app home.
        ensure!(
            DaemonEndpoint::load(home)?.is_none_or(|host| host.speech_selection),
            "An older Transcriber daemon is registered. Check daemon status and finish that session before loading a word model."
        );
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(home.join("word-model.lock"))?;
        file.try_lock().map_err(|error| eyre::eyre!(
            "Another worker owns the word model. Use the daemon, finish direct sessions or unload idle models before retrying ({error})."
        ))?;
        let held = Arc::new(file);
        self.pending = Arc::downgrade(&held);
        Ok(Some(held))
    }

    pub(crate) fn retain(&mut self) -> Result<()> {
        self.resident = self.reserve()?;
        Ok(())
    }

    pub(crate) fn release(&mut self) {
        self.resident = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_resident_and_direct_loaders_respect_one_slot_per_home() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = AppHome(dir.path().join("app"));
        let mut host = WordSlot::for_home(&home);
        let mut local = WordSlot::for_home(&home);
        let mut other = WordSlot::for_home(&AppHome(dir.path().join("other")));
        let pending = host.reserve()?;
        let _rejection = local.reserve().unwrap_err();
        other.retain()?;
        drop(pending);
        local.retain()?;
        assert!(host.retain().is_err());
        local.release();
        let live = host.reserve()?;
        host.retain()?;
        drop(live);
        let _rejection = local.reserve().unwrap_err();
        let draining = host.reserve()?;
        host.release();
        assert!(local.retain().is_err());
        drop(draining);
        local.retain()?;
        drop(local);
        host.retain()?;
        Ok(())
    }
}
