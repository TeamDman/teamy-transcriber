use std::fmt;
use std::io;
use std::io::Write;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::sync::PoisonError;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::writer::BoxMakeWriter;

const MAX_CONSOLE_LOG_BUFFER_BYTES: usize = 256 * 1024;

/// Global bounded in-memory log buffer replayed when the user clicks "Show logs" in the tray.
pub static CONSOLE_LOG_BUFFER: LazyLock<ConsoleLogBuffer> =
    LazyLock::new(ConsoleLogBuffer::default);

/// Thread-safe bounded byte buffer capturing formatted diagnostic logs for on-demand replay.
#[derive(Debug, Clone)]
pub struct ConsoleLogBuffer {
    inner: Arc<Mutex<Vec<u8>>>,
    max_bytes: usize,
}

impl Default for ConsoleLogBuffer {
    fn default() -> Self {
        Self::with_capacity_limit(MAX_CONSOLE_LOG_BUFFER_BYTES)
    }
}

impl ConsoleLogBuffer {
    /// Construct a bounded log buffer keeping at most `max_bytes` (minimum 64 bytes).
    #[must_use]
    pub fn with_capacity_limit(max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Vec::new())),
            max_bytes: max_bytes.max(64),
        }
    }

    /// Return a lossy UTF-8 snapshot of the buffered console logs without clearing them.
    #[must_use]
    pub fn snapshot_lossy(&self) -> String {
        let snapshot = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        String::from_utf8_lossy(&snapshot).into_owned()
    }

    /// Write the buffered log lines into `writer`, framed with replay markers.
    ///
    /// # Errors
    /// Returns any I/O error emitted by `writer`.
    pub fn replay(&self, writer: &mut impl Write) -> io::Result<()> {
        let snapshot = self.inner.lock().map_or_else(
            |poisoned| poisoned.into_inner().clone(),
            |guard| guard.clone(),
        );
        writeln!(writer, "=== Previous Logs ===")?;
        writer.write_all(&snapshot)?;
        if !snapshot.is_empty() && !snapshot.ends_with(b"\n") {
            writeln!(writer)?;
        }
        writeln!(writer, "=== End of Previous Logs ===")?;
        writer.flush()
    }

    fn append(&self, bytes: &[u8]) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if bytes.len() >= self.max_bytes {
            let start = bytes.len() - self.max_bytes;
            let trimmed = advance_past_partial_line(&bytes[start..]);
            guard.clear();
            guard.extend_from_slice(trimmed);
            return;
        }
        guard.extend_from_slice(bytes);
        if guard.len() > self.max_bytes {
            let excess = guard.len() - self.max_bytes;
            let mut drop_len = excess;
            if let Some(newline_offset) = guard[excess..].iter().position(|byte| *byte == b'\n') {
                drop_len = excess + newline_offset + 1;
            }
            let limit = drop_len.min(guard.len());
            guard.drain(..limit);
        }
    }
}

fn advance_past_partial_line(slice: &[u8]) -> &[u8] {
    slice
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(slice, |index| &slice[index + 1..])
}

impl Write for ConsoleLogBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.append(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for ConsoleLogBuffer {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Tees formatted log records into [`ConsoleLogBuffer`] first, then best-effort to a secondary writer.
///
/// Detached or invalid stderr handles must never abort multi-chunk tracing writes into the buffer.
pub struct BufferedTeeMakeWriter {
    buffer: ConsoleLogBuffer,
    secondary: BoxMakeWriter,
}

impl fmt::Debug for BufferedTeeMakeWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BufferedTeeMakeWriter")
            .field("buffer", &self.buffer)
            .finish_non_exhaustive()
    }
}

impl BufferedTeeMakeWriter {
    /// Create a tee writer capturing into `buffer` and forwarding best-effort to `secondary`.
    #[must_use]
    pub fn new(buffer: ConsoleLogBuffer, secondary: BoxMakeWriter) -> Self {
        Self { buffer, secondary }
    }
}

/// Active writer produced by [`BufferedTeeMakeWriter`].
pub struct BufferedTeeWriter<'a> {
    buffer: ConsoleLogBuffer,
    secondary: Box<dyn Write + 'a>,
}

impl fmt::Debug for BufferedTeeWriter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BufferedTeeWriter")
            .field("buffer", &self.buffer)
            .finish_non_exhaustive()
    }
}

impl Write for BufferedTeeWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buffer.append(buf);
        let _ = self.secondary.write_all(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = self.secondary.flush();
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for BufferedTeeMakeWriter {
    type Writer = BufferedTeeWriter<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        BufferedTeeWriter {
            buffer: self.buffer.clone(),
            secondary: Box::new(self.secondary.make_writer()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "detached stderr"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "detached stderr"))
        }
    }

    #[test]
    fn replay_frames_buffered_logs_and_bounds_memory_on_line_boundaries() {
        let mut buffer = ConsoleLogBuffer::with_capacity_limit(80);
        for index in 0..10 {
            writeln!(buffer, "event-{index:02}: transcriber ready").unwrap();
        }
        let mut out = Vec::new();
        buffer.replay(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("=== Previous Logs ===\n"));
        assert!(text.ends_with("=== End of Previous Logs ===\n"));
        assert!(text.contains("event-09: transcriber ready"));
        assert!(!text.contains("event-00: transcriber ready"));
        let inner_len = buffer.inner.lock().unwrap().len();
        assert!(inner_len <= 80);
    }

    #[test]
    fn buffered_tee_captures_complete_records_when_secondary_stderr_fails() {
        let buffer = ConsoleLogBuffer::with_capacity_limit(512);
        let tee = BufferedTeeMakeWriter::new(buffer.clone(), BoxMakeWriter::new(|| FailingWriter));
        let mut writer = tee.make_writer();
        writeln!(writer, "INFO starting studio").unwrap();
        writeln!(writer, "WARN teamy broker unavailable").unwrap();
        writer.flush().unwrap();

        let mut out = Vec::new();
        buffer.replay(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("INFO starting studio"));
        assert!(text.contains("WARN teamy broker unavailable"));
        assert!(buffer.snapshot_lossy().contains("INFO starting studio"));
    }
}
