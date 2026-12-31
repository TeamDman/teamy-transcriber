//! Opt-in test drives actual egui controls and the selected word worker.
//! No native window, capture, playback, connected owner or clipboard.
use super::*;
use crate::live_microphone::StudioTranscriptEvent;
use crate::live_microphone::recovery::CapturePlan;
use crate::live_microphone::recovery::PendingCapture;
use crate::live_microphone::synthetic_cpu::synthetic_utterance;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::speech;
use crate::speech::SpeechEngine;
use crate::storage::RecordingStore;
use crate::ui_egui::audio_player::AudioPlayer;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::views::recordings;
use crate::ui_egui::views::recordings::RecordingsViewState;
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use std::time::Instant;

fn drain(session: &mut SessionController) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(90);
    while session.recovery_busy() {
        session.poll();
        ensure!(Instant::now() < deadline, "recovery did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!session.is_running());
    assert_eq!(session.lock().sharing_status(), (false, 0));
    #[cfg(feature = "dot")]
    assert_empty_outbox(session);
    Ok(())
}

#[cfg(feature = "dot")]
fn assert_empty_outbox(session: &SessionController) {
    let mut studio = session.lock();
    studio.dot_batches.flush();
    assert!(studio.dot_batches.next_batch().is_none());
    assert_eq!(studio.collect_unsent_dot_utterances().len(), 0);
}

fn verify_retained_retry(
    ctx: &Context,
    session: &mut SessionController,
    home: &AppHome,
    id: RecordingId,
) -> Result<()> {
    let mut view = RecordingsViewState::default();
    view.refresh(home);
    let limit = Instant::now() + Duration::from_secs(10);
    while view.is_scanning() {
        view.poll_scan();
        ensure!(Instant::now() < limit, "synthetic recording scan timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(view.entries.len(), 1);
    assert_eq!(view.entries[0].id, id);
    let mut player = AudioPlayer::new();
    let mut draw = |ui: &mut Ui| recordings::show(ui, &mut view, home, &mut player, session);
    paint(ctx, vec![], &mut draw);
    assert_eq!(click(ctx, &mut draw, "Retry…")?.len(), 0);
    let options = paint(ctx, vec![], &mut draw).0;
    assert!(options.contains("Retry a saved recording") && options.contains(&id.to_string()));
    assert_eq!(click(ctx, &mut draw, "Run retry")?.len(), 0);
    drain(session)?;
    assert!(!player.is_playing());
    let last = session.last_recovery(false).unwrap().as_ref().unwrap();
    assert!(!last.report.unsaved());
    let attempt = last
        .report
        .attempt
        .as_ref()
        .unwrap()
        .retry_id
        .as_ref()
        .unwrap();
    let dir = RecordingStore::new(home.as_ref()).recording_dir(id);
    let file = dir.join(format!("recovery-{attempt}-words.json"));
    assert!(fs::read_to_string(file)?.to_lowercase().contains("train"));
    assert!(
        !dir.join(format!("recovery-{attempt}-phonemes.json"))
            .try_exists()?
    );
    Ok(())
}

/// Every nonempty detailed utterance must have exactly the expected
/// sequence and words. The plain output may be a prefix during recovery.
fn verify_projection(row: &PendingCapture, directory: &Path) -> Result<usize> {
    let lines = row
        .results
        .lock()
        .unwrap()
        .word_lines()
        .into_iter()
        .map(|(_, line)| line)
        .collect::<Vec<_>>();
    let expected = format!("{}\n", lines.join("\n"));
    let mut detailed = Vec::new();
    let mut plain = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().ends_with(".plain.txt") {
            plain.extend(fs::read(entry.path())?);
        } else if entry
            .file_name()
            .to_string_lossy()
            .ends_with(".detailed.ndjson")
        {
            for line in fs::read_to_string(entry.path())?.lines() {
                if let StudioTranscriptEvent::Utterance {
                    utterance_seq: Some(seq),
                    words,
                    ..
                } = facet_json::from_str::<StudioTranscriptEvent>(line)?
                {
                    detailed.push((seq, words));
                }
            }
        }
    }
    assert_eq!(detailed, vec![(row.seq(), lines)]);
    assert!(!plain.is_empty() && expected.as_bytes().starts_with(&plain));
    Ok(expected.len() - plain.len())
}

fn verify_partial_flushes(
    ctx: &Context,
    session: &mut SessionController,
    view: &mut RecordingsViewState,
    home: &AppHome,
    player: &mut AudioPlayer,
    row: &PendingCapture,
) -> Result<()> {
    let queue = session.recovery(false);
    let journal = home.join("transcripts");
    let result = row.results.lock().unwrap().clone();
    let (text, _) = result.text();
    let original = result.words.unwrap();
    let unchanged = || {
        let current = row.results.lock().unwrap();
        Arc::ptr_eq(&original, current.words.as_ref().unwrap())
    };
    assert!(text.to_lowercase().contains("train"));
    let source = row
        .store
        .recording_dir(row.id)
        .join("source/microphone.wav");
    // After the original ENOSPC the detailed event succeeds. Repeated
    // failures leave only a prefix of plain text and no finalized WAV.
    queue.fault.hold(&["plain", "source-finalize"]);
    let mut previous_missing = usize::MAX;
    for _ in 0..2 {
        let mut draw = |ui: &mut Ui| recordings::show(ui, view, home, player, session);
        assert_eq!(click(ctx, &mut draw, "Flush all")?.len(), 0);
        drain(session)?;
        let report = queue.snapshot();
        assert_eq!(report.pending.len(), 1);
        let item = &report.pending[0];
        assert_eq!(item.recording_id, row.id);
        assert!(item.journal_pending && item.can_flush && !item.can_retry);
        assert!(!item.source_saved && !source.try_exists()?);
        assert!(row.diagnostic().unwrap().contains("112"));
        assert!(row.local_only() && unchanged());
        let missing = verify_projection(row, &journal)?;
        assert!(missing > 0 && missing < previous_missing);
        previous_missing = missing;
        let mut draw = |ui: &mut Ui| recordings::show(ui, view, home, player, session);
        let frame = paint(ctx, vec![], &mut draw).0;
        assert!(frame.contains(&text));
        let _absent = frame.center("Retry missing").unwrap_err();
    }

    queue.fault.hold(&[]);
    let mut draw = |ui: &mut Ui| recordings::show(ui, view, home, player, session);
    assert_eq!(click(ctx, &mut draw, "Flush all")?.len(), 0);
    drain(session)?;
    assert!(unchanged());
    assert!(!queue.flush(None)?.unsaved());
    let audio = hound::WavReader::open(source)?;
    assert_eq!(audio.spec().sample_rate, row.rate);
    assert_eq!(audio.spec().channels, 1);
    let decoded = audio
        .into_samples::<f32>()
        .collect::<hound::Result<Vec<_>>>()?;
    assert_eq!(decoded.len(), row.samples.len());
    assert!(
        decoded
            .iter()
            .zip(row.samples.iter())
            .all(|(a, b)| a.to_bits() == b.to_bits())
    );
    assert_eq!(row.store.list_recordings()?.len(), 1);
    assert_eq!(verify_projection(row, &journal)?, 0);
    Ok(())
}

#[test]
#[ignore = "pinned English INT4 and synthetic speech required"]
fn headless_retry_missing_flush_and_saved_recording_use_real_cpu_inference() -> Result<()> {
    let root = tempfile::tempdir()?;
    let home = AppHome(root.path().to_path_buf());
    let cache = CacheHome(root.path().join("cache"));
    let model = std::env::var("TEAMY_TEST_TINYASR_PACK")?;
    speech::configure(
        &home,
        &cache,
        SpeechEngine::Tinyasr,
        Some(&model),
        Some("cpu"),
        None,
        true,
    )?;
    let mut session = SessionController::new(home.clone(), cache, CudaWhisperOptions::default());
    let queue = session.recovery(false);
    queue.fault.hold(&["source-create", "pair"]);
    let transcripts = home.join("transcripts");
    let plan = CapturePlan {
        queue: Arc::clone(&queue),
        store: RecordingStore::new(home.as_ref()),
        keep: true,
        words: true,
        phones: false,
        target: Some((transcripts.clone(), ["Mic".into(), "PC".into()])),
        sequence: Arc::new(AtomicU64::new(1)),
        session: Uuid::new_v4(),
    };
    let row = plan.admit(
        LiveAudioSource::Microphone,
        Utc::now(),
        16_000,
        synthetic_utterance()?,
    )?;
    let journal = plan.open(row.at, None)?;
    row.bind(journal.as_ref(), None)?;
    drop(plan);
    let ctx = Context::default();
    StudioTheme::apply_visuals(&ctx);
    let mut view = RecordingsViewState::default();
    let mut player = AudioPlayer::new();
    let mut draw = |ui: &mut Ui| recordings::show(ui, &mut view, &home, &mut player, &mut session);
    paint(&ctx, vec![], &mut draw);
    assert_eq!(click(&ctx, &mut draw, "Retry missing")?.len(), 0);
    drain(&mut session)?;
    assert!(row.local_only() && !row.source_saved());
    assert!(queue.snapshot().pending[0].can_flush);
    let mut draw = |ui: &mut Ui| recordings::show(ui, &mut view, &home, &mut player, &mut session);
    let result = paint(&ctx, vec![], &mut draw).0;
    assert!(
        result
            .0
            .iter()
            .any(|(text, _)| text.to_lowercase().contains("train"))
    );
    assert!(!queue.snapshot().pending[0].can_retry);
    let _absent_button = result.center("Retry missing").unwrap_err();
    verify_partial_flushes(&ctx, &mut session, &mut view, &home, &mut player, &row)?;
    assert!(!player.is_playing());
    assert!(!session.unsaved());
    assert!(row.saved() && row.source_saved() && row.local_only());
    let original = fs::read(row.store.events_path(row.id))?;
    verify_retained_retry(&ctx, &mut session, &home, row.id)?;
    assert_eq!(fs::read(row.store.events_path(row.id))?, original);
    assert_eq!(verify_projection(&row, &transcripts)?, 0);
    Ok(())
}
