use cloud_terrastodon_ctmp::CtmpStreamEvent;
use std::io::Write;
use std::io::{self};
use std::mem;
use tokio::sync::mpsc::Sender;

/// Bounded receiver backpressure is applied on the capture worker, never the Vox runtime.
pub(crate) struct TranscriptSink {
    events: Sender<CtmpStreamEvent>,
    pending: Vec<u8>,
    items: u64,
    bytes: u64,
}
impl TranscriptSink {
    pub(crate) fn new(events: Sender<CtmpStreamEvent>) -> Self {
        Self {
            events,
            pending: Vec::new(),
            items: 0,
            bytes: 0,
        }
    }
}
impl Write for TranscriptSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        let text = String::from_utf8(mem::take(&mut self.pending)).map_err(io::Error::other)?;
        let line = text.trim_end();
        if line.is_empty() || line == "..." {
            return Ok(());
        }
        self.items += 1;
        self.bytes += u64::try_from(line.len()).unwrap_or(u64::MAX);
        let item: Result<String, String> = Ok(line.to_owned());
        let json = facet_json::to_string(&item).map_err(io::Error::other)?;
        self.events
            .blocking_send(CtmpStreamEvent::Item(Ok(json)))
            .map_err(io::Error::other)?;
        self.events
            .blocking_send(CtmpStreamEvent::Progress {
                items: self.items,
                bytes: self.bytes,
            })
            .map_err(io::Error::other)
    }
}
