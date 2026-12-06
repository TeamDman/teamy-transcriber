use super::MergedTranscriptEntry;
use super::TranscriptEntry;
use super::transcript_speaker::TranscriptSpeaker;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use facet_json::RawJson;
use std::fs::File;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Take;
use std::path::Path;
use std::path::PathBuf;
use teamy_cancellation::CancellationScope;

#[derive(Debug)]
pub(crate) struct TranscriptMergeRequest {
    pub(crate) mic: PathBuf,
    pub(crate) playback: PathBuf,
}

impl TranscriptMergeRequest {
    pub(crate) fn merge(
        &self,
        cancellation: &CancellationScope,
    ) -> Result<Vec<MergedTranscriptEntry>> {
        // Establish both read boundaries before processing either input. A recorder
        // can continue appending while the merger reads the committed lines.
        let mic = open_snapshot(&self.mic)?;
        let playback = open_snapshot(&self.playback)?;
        let mut entries = Vec::new();
        read_snapshot(mic, &self.mic, cancellation, |entry| {
            entries.push(MergedTranscriptEntry {
                started_at: entry.started_at,
                speaker: TranscriptSpeaker::Mic,
                text: entry.text,
            });
        })?;
        read_snapshot(playback, &self.playback, cancellation, |entry| {
            entries.push(MergedTranscriptEntry {
                started_at: entry.started_at,
                speaker: TranscriptSpeaker::Playback,
                text: entry.text,
            });
        })?;
        // Stable sorting preserves line order for ties within each input and
        // puts microphone entries before playback entries at the same time.
        entries.sort_by_key(|entry| entry.started_at);
        Ok(entries)
    }
}

fn open_snapshot(path: &Path) -> Result<Take<File>> {
    let file = File::open(path)
        .wrap_err_with(|| format!("could not open transcript {}", path.display()))?;
    let length = file
        .metadata()
        .wrap_err_with(|| format!("could not get transcript length for {}", path.display()))?
        .len();
    Ok(file.take(length))
}

fn read_snapshot(
    input: Take<File>,
    path: &Path,
    cancellation: &CancellationScope,
    mut receive: impl FnMut(TranscriptEntry),
) -> Result<()> {
    let mut reader = BufReader::new(input);
    let mut line = Vec::new();
    for line_number in 1.. {
        cancellation.bail_if_cancelled()?;
        line.clear();
        reader.read_until(b'\n', &mut line).wrap_err_with(|| {
            format!(
                "could not read transcript {} at line {line_number}",
                path.display()
            )
        })?;
        let Some(record) = line.strip_suffix(b"\n") else {
            break;
        };
        let entry = decode_record(record).wrap_err_with(|| {
            format!(
                "invalid transcript record in {} at line {line_number}",
                path.display()
            )
        })?;
        receive(entry);
    }
    Ok(())
}

fn decode_record(record: &[u8]) -> Result<TranscriptEntry> {
    // Facet's root decoder can leave trailing bytes unread. A committed line
    // has to contain exactly one transcript entry.
    let raw: RawJson<'_> = facet_json::from_slice_borrowed(record)?;
    ensure!(
        raw.as_str().as_bytes() == record.trim_ascii(),
        "unexpected data after the JSON object"
    );
    Ok(facet_json::from_str(raw.as_str())?)
}
