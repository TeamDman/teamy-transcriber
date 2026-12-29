use crate::live_microphone::StudioTranscriptEvent;
use chrono::DateTime;
use chrono::Utc;
use eyre::Result;
use facet::Facet;
use std::fs;
use std::fs::File;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::path::Path;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, Eq, Facet, PartialEq)]
pub(crate) struct Entry {
    pub id: String,
    pub state: String,
    pub modified: String,
    pub bytes: u64,
    pub plain: Option<PathBuf>,
    pub detailed: Option<PathBuf>,
    pub message: Option<PathBuf>,
}

impl Entry {
    pub fn primary(&self) -> Option<&Path> {
        self.plain
            .as_deref()
            .or(self.detailed.as_deref())
            .or(self.message.as_deref())
    }

    pub fn record(&mut self, path: &Path) -> Result<()> {
        let meta = fs::symlink_metadata(path)?;
        self.bytes = self.bytes.saturating_add(meta.len());
        let stamp = DateTime::<Utc>::from(meta.modified()?)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        if stamp > self.modified {
            self.modified = stamp;
        }
        Ok(())
    }

    /// Only look at the bounded tail of modern journals. Receipts may come after
    /// the close event. No end event is inconclusive for older Studio versions.
    pub fn classify(&self, root: &Path) -> Result<&'static str> {
        if self.message.is_some() {
            return Ok("Appendix");
        }
        if self.id.starts_with("file:") {
            return Ok("Legacy");
        }
        let (Some(_), Some(path)) = (&self.plain, &self.detailed) else {
            return Ok("Incomplete");
        };
        super::checked(root, path)?;
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        if len == 0 {
            return Ok("Incomplete");
        }
        let mut limit = 8192_u64;
        let mut tail = Vec::new();
        let first = loop {
            // Include one preceding byte so an aligned first line is never lost.
            let start = len.saturating_sub(limit + 1);
            file.seek(SeekFrom::Start(start))?;
            tail.clear();
            (&mut file).take(limit + 1).read_to_end(&mut tail)?;
            if tail.last() != Some(&b'\n') {
                return Ok("Incomplete");
            }
            if start == 0 {
                break 0;
            }
            if let Some(end) = tail.iter().position(|b| *b == b'\n')
                && end + 1 < tail.len()
            {
                break end + 1;
            }
            // Rare very long final record. Remain bounded even for damaged files.
            if limit >= 256 * 1024 {
                return Ok("Unconfirmed");
            }
            limit *= 4;
        };
        let mut closed = false;
        for line in String::from_utf8_lossy(&tail[first..]).lines() {
            if line.trim().is_empty() {
                continue;
            }
            match facet_json::from_str::<StudioTranscriptEvent>(line) {
                Ok(StudioTranscriptEvent::SessionEnd { .. }) => closed = true,
                Err(_) => return Ok("Incomplete"),
                _ => {}
            }
        }
        Ok(if closed { "Closed" } else { "Unconfirmed" })
    }
}
