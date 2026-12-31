//! A local recognition is visible before I/O. Only the first successful
//! completion enters the existing sharing gate, never a recovery operation.
use super::Arc;
use super::LiveConsumerBackend;
use super::LiveTelemetryEvent;
use super::LiveTelemetrySink;
use super::LiveTranscriptionOptions;
use super::Mutex;
use super::Ordering;
use super::QueueSnapshot;
use super::Recognition;
use super::Result;
use super::SavedWindow;
use super::TimeDelta;
use super::TranscriptOutput;
use super::TranscriptSpeaker;
use super::TranscriptStream;
use super::TranscriptText;
use super::WhisperModelDir;
use super::recovery::CapturePlan;
use super::recovery::Journal;
use super::recovery::PendingCapture;
use super::recovery::Results;
use super::telemetry;

pub(super) fn announce(writer: Option<&Arc<Mutex<Journal>>>, sink: Option<&LiveTelemetrySink>) {
    if let Some(journal) = writer {
        let paths = {
            let mut state = journal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.take_path_change() {
                return;
            }
            state.paths()
        };
        telemetry::emit(
            sink,
            paths.map_or(LiveTelemetryEvent::JournalUnavailable, |paths| {
                LiveTelemetryEvent::StudioTranscriptOpened {
                    plain_path: paths.plain,
                    detailed_path: paths.detailed,
                }
            }),
        );
    }
}

fn write_output(
    output: &TranscriptOutput<'_, '_>,
    started_at: chrono::DateTime<chrono::Utc>,
    speaker: Option<TranscriptSpeaker>,
    dual: bool,
    words: &[(TimeDelta, String)],
    phonemes: &[(TimeDelta, String)],
) -> Result<()> {
    // Preserve CLI stream numbering and ordering even though the two
    // independent recognizers can finish in a different order.
    for (kind, lines) in [
        (TranscriptStream::Phonemes, phonemes),
        (TranscriptStream::Words, words),
    ] {
        let stream = if dual {
            kind
        } else {
            TranscriptStream::Unnumbered
        };
        for (elapsed, text) in lines {
            if let Some(speaker) = speaker {
                let at = started_at
                    .checked_add_signed(*elapsed)
                    .ok_or_else(|| eyre::eyre!("transcript time exceeds range"))?;
                output.write_sourced_line(at, speaker, stream, TranscriptText::new(text))?;
            } else {
                output.write_line(stream, TranscriptText::new(text))?;
            }
        }
    }
    output.finish_chunk();
    Ok(())
}

fn bind_destination(
    plan: &CapturePlan,
    row: &PendingCapture,
    options: &LiveTranscriptionOptions,
    journal: &mut Option<Arc<Mutex<Journal>>>,
    speaker: Option<TranscriptSpeaker>,
) -> Result<()> {
    let started_at = row.at;
    let end = started_at
        .checked_add_signed(TimeDelta::milliseconds(i64::try_from(row.duration_ms)?))
        .unwrap_or(started_at);
    if plan.target.is_some()
        && options
            .rotate_signal
            .as_ref()
            .is_some_and(|s| s.take_if_due(end).is_some())
    {
        // Keep the old pair attached to its own pending rows. No fall-back
        // to a different folder or a previously closed document on failure.
        plan.close(journal.as_ref());
        *journal = plan.open(started_at, None)?;
        announce(journal.as_ref(), options.telemetry.as_ref());
    }
    row.bind(journal.as_ref(), speaker)?;
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "one accepted capture, current speech owner, output and rotation context"
)]
pub(super) fn consume(
    backend: &mut LiveConsumerBackend,
    plan: &CapturePlan,
    model_dir: &WhisperModelDir,
    recognition: &Recognition,
    options: &LiveTranscriptionOptions,
    window: SavedWindow,
    queue: QueueSnapshot,
    show_source: bool,
    output: &TranscriptOutput<'_, '_>,
    journal: &mut Option<Arc<Mutex<Journal>>>,
) -> Result<()> {
    let row = window
        .pending
        .ok_or_else(|| eyre::eyre!("unregistered live window"))?;
    let id = window.id;
    let source = window.source;
    let started_at = window.started_at;
    let duration_ms = window.duration_ms;
    let speaker = show_source.then(|| TranscriptSpeaker::from(source));
    let sink = options.telemetry.as_ref();
    telemetry::emit(
        sink,
        LiveTelemetryEvent::WindowTranscribing {
            recording_id: id,
            source,
            queued_windows: queue.queued_windows,
            unprocessed_secs: queue.unprocessed_secs,
        },
    );
    bind_destination(plan, &row, options, journal, speaker)?;
    let mut results = Results::default();
    let (whisper_ms, phones_ms) = backend.recognize_window(
        &row,
        &mut results,
        recognition
            .includes_words()
            .then(|| options.word_options(model_dir)),
        recognition.phone_model_dir(),
        sink,
    );
    let words = results.word_lines();
    let phonemes = results.phone_lines();
    let emitted = write_output(
        output,
        started_at,
        speaker,
        row.words && row.phones,
        &words,
        &phonemes,
    );
    let seq = (!words.is_empty() || !phonemes.is_empty()).then(|| row.seq());
    let failed = results.failed();
    if emitted.is_err() {
        row.preserve.store(true, Ordering::Release);
    }
    row.complete(results);
    announce(journal.as_ref(), sink);
    let retained = row.source_saved() && (row.keep || !row.saved() || emitted.is_err());
    let local_only = failed || row.local_only() || emitted.is_err();
    telemetry::emit(
        sink,
        LiveTelemetryEvent::WindowTranscribed {
            local_only,
            recording_id: id,
            utterance_seq: seq,
            source,
            started_at,
            duration_ms,
            phones_ms,
            whisper_ms,
            words,
            phonemes,
            wav_path: window.wav_path.clone(),
            retained,
            queued_windows: queue.queued_windows,
            unprocessed_secs: queue.unprocessed_secs,
        },
    );
    if failed {
        telemetry::emit(
            sink,
            LiveTelemetryEvent::WindowFailed {
                recording_id: id,
                source,
                error: row
                    .diagnostic()
                    .unwrap_or_else(|| "Recognition incomplete".into()),
                wav_path: window.wav_path,
            },
        );
    }
    if let Some(drain) = queue.draining {
        tracing::debug!(
            window_index = drain.index,
            window_count = drain.total,
            peak_dbfs = window.peak_dbfs,
            "Draining capture"
        );
    }
    plan.queue.sweep();
    emitted
}
