//! Thread-safe shared file writer for tracing log files.
//!
//! Avoids duplicating OS file handles per tracing event and recovers from
//! poisoned locks instead of panicking inside logging subscribers.

use std::fs::File;
use std::io;
use std::io::Write;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

/// Shared lock-protected log file handle that can be cloned cheaply per tracing event.
#[derive(Clone, Debug)]
pub(crate) struct SharedLogFile {
    file: Arc<Mutex<File>>,
}

impl SharedLogFile {
    /// Wrap an open file for shared serialized writes.
    #[must_use]
    pub(crate) fn new(file: File) -> Self {
        Self {
            file: Arc::new(Mutex::new(file)),
        }
    }
}

impl Write for SharedLogFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        guard.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut guard = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        guard.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_log_file_writes_and_recovers_from_poisoned_mutex() -> io::Result<()> {
        let path =
            std::env::temp_dir().join(format!("shared-log-file-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path)?;
        let shared = SharedLogFile::new(file);

        let poisoned = shared.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.file.lock().expect("lock should succeed");
            panic!("intentional poison");
        })
        .join();

        let mut writer = shared;
        writeln!(writer, "recovered line")?;
        writer.flush()?;

        let contents = std::fs::read_to_string(&path)?;
        let _ = std::fs::remove_file(&path);
        assert_eq!(contents, "recovered line\n");
        Ok(())
    }
}
