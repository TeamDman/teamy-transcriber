use super::Fault;
use super::JournalRow;
use super::JournalTarget;
use super::PendingCapture;
use super::Results;
use super::lock;
use crate::live_microphone::StudioTranscriptFile;
use crate::live_microphone::StudioTranscriptPaths;
use crate::live_microphone::TranscriptFile;
use crate::transcript::TranscriptSpeaker;
use chrono::DateTime;
use chrono::Utc;
use eyre::Result;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

/// One immutable destination per rotation, including while opening is deferred.
/// Never skip ahead over a torn row. The receipt outlives the ingest worker.
pub(crate) struct Journal {
    opened: DateTime<Utc>,
    pair: Option<JournalTarget>,
    pub(super) explicit: Option<PathBuf>,
    pub(super) owner: uuid::Uuid,
    announced: Option<bool>,
    fault: Fault,
    studio: Option<StudioTranscriptFile>,
    plain: Option<TranscriptFile>,
    rows: VecDeque<JournalRow>,
    // A final marker cannot overtake a window already bound to this rotation.
    in_flight: usize,
    closing: Option<DateTime<Utc>>,
    pub(super) closed: bool,
    pub(crate) issue: Option<String>,
}

impl Journal {
    pub(super) fn new(
        pair: Option<JournalTarget>,
        explicit: Option<PathBuf>,
        at: DateTime<Utc>,
        fault: Fault,
        owner: uuid::Uuid,
    ) -> Self {
        Self {
            opened: at,
            owner,
            announced: None,
            pair,
            explicit,
            fault,
            studio: None,
            plain: None,
            rows: VecDeque::new(),
            in_flight: 0,
            closing: None,
            closed: false,
            issue: None,
        }
    }

    pub(crate) fn paths(&self) -> Option<StudioTranscriptPaths> {
        self.studio.as_ref().map(|writer| writer.paths().clone())
    }

    /// Signal a deferred file becoming available, without emitting the same
    /// path every time a new speech window arrives.
    pub(crate) fn take_path_change(&mut self) -> bool {
        let available = self.studio.is_some();
        self.announced.replace(available) != Some(available)
    }

    pub(crate) fn explicit_path(&self) -> Option<&std::path::Path> {
        self.plain.as_ref().map(TranscriptFile::path)
    }

    pub(super) fn reserve(&mut self) -> Result<()> {
        eyre::ensure!(
            !self.closed && self.closing.is_none(),
            "transcript rotation is already closing"
        );
        self.in_flight += 1;
        Ok(())
    }

    pub(super) fn complete_bound(
        &mut self,
        capture: &PendingCapture,
        result: &Results,
        speaker: Option<TranscriptSpeaker>,
    ) {
        self.in_flight -= 1;
        self.push(capture, result, speaker);
    }

    pub(crate) fn push(
        &mut self,
        capture: &PendingCapture,
        result: &Results,
        speaker: Option<TranscriptSpeaker>,
    ) {
        let durable = Arc::new(AtomicBool::new(false));
        lock(&capture.journal).push(Arc::clone(&durable));
        self.rows.push_back(JournalRow {
            id: capture.id,
            at: capture.at,
            duration_ms: capture.duration_ms,
            seq: capture.seq(),
            dual: capture.words && capture.phones,
            speaker,
            result: result.clone(),
            durable,
        });
        if self.issue.is_none() {
            self.flush();
        }
    }

    pub(crate) fn close(&mut self) {
        self.closing.get_or_insert_with(Utc::now);
        if self.issue.is_none() {
            self.flush();
        }
    }

    pub(crate) fn flush(&mut self) {
        self.flush_through(None);
    }

    pub(super) fn flush_through(&mut self, through: Option<crate::domain::RecordingId>) {
        if self.closed {
            return;
        }
        self.issue = self
            .try_flush(through)
            .err()
            .map(|error| crate::diagnostic::bounded(&format!("{error:#}"), 480));
        if self.issue.is_none() && !self.rows.is_empty() {
            self.issue = Some("More transcript rows are waiting for a flush.".into());
        }
    }

    fn try_flush(&mut self, through: Option<crate::domain::RecordingId>) -> Result<()> {
        if self.plain.is_none()
            && let Some(path) = &self.explicit
        {
            self.plain = Some(TranscriptFile::create(path)?);
        }
        if self.studio.is_none()
            && let Some(pair) = &self.pair
        {
            self.studio = Some(pair.open(self.opened, self.fault.clone())?);
        }
        while let Some(row) = self.rows.front() {
            if let Some(file) = &mut self.plain {
                file.append_row(&row.explicit()?, &self.fault)?;
            } else if let Some(file) = &mut self.studio {
                file.write_chunk(
                    row.at,
                    row.duration_ms,
                    row.speaker,
                    row.result.phone_lines().into_iter().map(|(_, text)| text),
                    row.result.word_lines().into_iter().map(|(_, text)| text),
                    Some(row.seq),
                )?;
            }
            row.durable.store(true, Ordering::Release);
            let reached = through == Some(row.id);
            self.rows.pop_front();
            if reached && !self.rows.is_empty() {
                return Ok(());
            }
        }
        if self.in_flight == 0
            && let Some(end) = self.closing
        {
            if let Some(file) = &mut self.studio {
                file.finish_at(end)?;
            }
            self.closed = true;
        }
        Ok(())
    }

    pub(super) fn contains(&self, id: crate::domain::RecordingId) -> bool {
        self.rows.iter().any(|row| row.id == id)
    }

    pub(super) fn finished(&self) -> bool {
        self.closed && self.rows.is_empty() && self.in_flight == 0
    }

    pub(crate) fn pending(&self) -> bool {
        !self.finished()
            && (self.issue.is_some() || !self.rows.is_empty() || self.closing.is_some())
    }
}
