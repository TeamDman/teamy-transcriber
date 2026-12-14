use cloud_terrastodon_ctmp_vox::AudioEvent;
use tokio::sync::mpsc::UnboundedSender;
use std::io::{self,Write};

/// TranscriptOutput flushes each finalized line, including phoneme lines.
pub(super) struct TranscriptSink{
    events:UnboundedSender<AudioEvent>,
    pending:Vec<u8>,
    items:u64,
    bytes:u64,
}
impl TranscriptSink{
    pub fn new(events:UnboundedSender<AudioEvent>)->Self{Self{events,pending:Vec::new(),items:0,bytes:0}}
}
impl Write for TranscriptSink{
    fn write(&mut self,buf:&[u8])->io::Result<usize>{
        self.pending.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self)->io::Result<()>{
        let text=String::from_utf8(std::mem::take(&mut self.pending)).map_err(io::Error::other)?;
        let line=text.trim_end();
        if line.is_empty() || line=="..."{return Ok(());}
        self.items+=1;
        self.bytes+=line.len() as u64;
        self.events.send(AudioEvent::Batch(vec![Ok(line.to_owned())])).map_err(io::Error::other)?;
        self.events.send(AudioEvent::Progress{items:self.items,bytes:self.bytes}).map_err(io::Error::other)
    }
}
