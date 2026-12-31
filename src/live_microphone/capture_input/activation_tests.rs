//! No audio devices. An independent clock, startup stalls and a shared-mic
//! publisher exercise the queues, permissions and cancellation boundaries.
use super::*;
use crate::live_microphone::Activation;
use crate::live_microphone::SpeechFlushSignal;
use crate::live_microphone::recovery::CapturePlan;
use crate::live_microphone::recovery::RecoveryQueue;
use crate::storage::RecordingStore;
use chrono::TimeDelta;
use chrono::Utc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;

fn plan(home: &tempfile::TempDir, queue: &Arc<RecoveryQueue>) -> CapturePlan {
    CapturePlan {
        queue: Arc::clone(queue),
        store: RecordingStore::new(home.path()),
        keep: true,
        words: true,
        phones: true,
        target: None,
        sequence: Arc::default(),
        session: uuid::Uuid::new_v4(),
    }
}

#[test]
fn overlay_activation_fresh_mux_reports_driver_error_after_its_entire_tail() -> Result<()> {
    let key = Instant::now();
    let lease = crate::daemon::failing_lease()?;
    let input = CaptureInput::from_multiplexed_lease(lease, None, Some(key));
    let mut received = Vec::new();
    let result = CancellationToken::new().with_scope(|scope| {
        (input.capture)(
            &scope,
            &mut |pcm, _, _| {
                received.extend_from_slice(pcm);
                Ok(())
            },
            None,
            None,
        )
    });
    assert_eq!(received, vec![0.25; 160]);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("synthetic device disconnected")
    );
    Ok(())
}

#[test]
fn overlay_activation_never_borrows_pre_keydown_frames() {
    let now = Instant::now();
    assert_eq!(pre_trigger_frames(None, now, 16_000), 0);
    assert_eq!(pre_trigger_frames(Some(now), now, 16_000), 0);
    assert_eq!(
        pre_trigger_frames(Some(now), now + Duration::from_millis(1), 16_000),
        0
    );
    assert_eq!(
        pre_trigger_frames(
            Some(now),
            now.checked_sub(Duration::from_millis(5)).unwrap(),
            16_000
        ),
        80
    );
    assert_eq!(
        pre_trigger_frames(
            Some(now),
            now.checked_sub(Duration::from_nanos(1)).unwrap(),
            16_000
        ),
        1
    );
    assert_eq!(
        pre_trigger_frames(
            Some(now),
            now.checked_sub(Duration::from_millis(1)).unwrap(),
            44_100
        ),
        45
    );
    assert_eq!(
        pre_trigger_frames(
            Some(now),
            now.checked_sub(Duration::from_millis(40)).unwrap(),
            48_000
        ),
        1_920
    );
}

#[test]
fn overlay_activation_flush_never_splits_the_first_packet_of_the_next_session() {
    let flush = SpeechFlushSignal::default();
    flush.set_recorder_count(2);
    let old = flush.request_flush();
    flush.clear_recorders();
    flush.set_recorder_count(2);
    let seen = flush.completed_epoch();
    assert_eq!(seen, old);
    assert_eq!(flush.pending_epoch(seen), None);
    let fresh = flush.request_flush();
    assert_eq!(flush.pending_epoch(seen), Some(fresh));
    flush.ack_recorder(fresh);
    assert!(!flush.is_flushed(fresh));
    flush.ack_recorder(fresh);
    assert!(flush.is_flushed(fresh));
}

#[test]
fn overlay_activation_setup_error_keeps_admitted_audio_local_and_retryable() -> Result<()> {
    let home = tempfile::tempdir()?;
    let queue = Arc::new(RecoveryQueue::default());
    let clock = Arc::new(Activation::new());
    let (done, ready) = mpsc::channel();
    let input = CaptureInput::new(LiveAudioSource::Microphone, move |_, sink| {
        sink(&[0.75, -0.25], 16_000, Utc::now())?;
        sink(&[0.125], 16_000, Utc::now())?;
        done.send(())?;
        Ok(())
    });
    let buffered =
        input.start_at_hotkey(Arc::clone(&clock), Arc::new(|_| {}), plan(&home, &queue))?;
    ready.recv_timeout(Duration::from_secs(3))?;
    assert!(clock.first_packet.get().is_some());
    assert!(clock.consumed.get().is_none());
    // Returning from the launch before the recorder exists while even
    // the interrupted-window checkpoint has no space for a source WAV.
    queue.fault.hold(&["source-create"]);
    drop(buffered);
    let state = queue.snapshot();
    assert_eq!(state.pending.len(), 1);
    assert!(state.pending[0].can_retry);
    let item = queue.find(state.pending[0].recording_id).unwrap();
    assert!(item.local_only());
    assert_eq!(&*item.samples, &[0.75, -0.25, 0.125]);
    assert!(!item.source_saved());
    assert!(state.pending[0].can_flush);
    queue.fault.hold(&[]);
    let saved = queue.flush(None)?;
    assert!(item.source_saved());
    assert_eq!(saved.pending.len(), 1);
    assert!(saved.pending[0].can_retry);
    assert!(item.local_only());
    Ok(())
}

#[test]
fn overlay_activation_fast_close_drains_exact_tail_after_delayed_consumer() -> Result<()> {
    let home = tempfile::tempdir()?;
    let queue = Arc::new(RecoveryQueue::default());
    let clock = Arc::new(Activation::new());
    clock.overlay_only.store(true, Ordering::Release);
    let (done, ready) = mpsc::channel();
    let input = CaptureInput::new(LiveAudioSource::Microphone, move |scope, sink| {
        sink(&[0.5, -0.125], 16_000, Utc::now())?;
        done.send(())?;
        let timeout = Instant::now() + Duration::from_secs(3);
        while !scope.is_cancelled() && Instant::now() < timeout {
            std::thread::yield_now();
        }
        assert!(scope.is_cancelled());
        // Part of a final device packet already accepted by the native callback.
        sink(&[0.25], 16_000, Utc::now())
    });
    let buffered =
        input.start_at_hotkey(Arc::clone(&clock), Arc::new(|_| {}), plan(&home, &queue))?;
    ready.recv_timeout(Duration::from_secs(3))?;
    clock.finish_input();
    assert!(!clock.listening());
    let mut samples = Vec::new();
    CancellationToken::new().with_scope(|scope| {
        (buffered.capture)(
            &scope,
            &mut |s, _, _| {
                samples.extend_from_slice(s);
                Ok(())
            },
            None,
            None,
        )
    })?;
    assert_eq!(samples, vec![0.5, -0.125, 0.25]);
    assert!(clock.consumed.get().is_some());
    assert!(!queue.unsaved());
    Ok(())
}

#[test]
fn overlay_activation_already_accepted_packet_drains_even_if_closed_before_reader_scheduled()
-> Result<()> {
    let home = tempfile::tempdir()?;
    let queue = Arc::new(RecoveryQueue::default());
    let clock = Arc::new(Activation::new());
    clock.overlay_only.store(true, Ordering::Release);
    clock.finish_input();
    let input = CaptureInput::new(LiveAudioSource::Microphone, move |scope, sink| {
        assert!(scope.is_cancelled());
        sink(&[0.375, 0.125], 16_000, Utc::now())
    });
    let buffered =
        input.start_at_hotkey(Arc::clone(&clock), Arc::new(|_| {}), plan(&home, &queue))?;
    let mut samples = Vec::new();
    CancellationToken::new().with_scope(|scope| {
        (buffered.capture)(
            &scope,
            &mut |s, _, _| {
                samples.extend_from_slice(s);
                Ok(())
            },
            None,
            None,
        )
    })?;
    assert_eq!(samples, vec![0.375, 0.125]);
    assert!(!clock.listening());
    assert!(!queue.unsaved());
    Ok(())
}

#[test]
fn overlay_activation_fresh_direct_device_keeps_backdated_first_callback() -> Result<()> {
    let home = tempfile::tempdir()?;
    let queue = Arc::new(RecoveryQueue::default());
    let clock = Arc::new(Activation::new());
    let key = clock.opened_utc;
    let (sent, admitted) = mpsc::channel();
    let input = CaptureInput::new(LiveAudioSource::Microphone, move |_, sink| {
        // A fresh device is authorized before it is opened. The UTC estimate
        // for packet one may precede key-down even though all audio is new.
        sink(&[0.75; 80], 16_000, key - TimeDelta::milliseconds(5))?;
        sink(&[0.25; 80], 16_000, key)?;
        sent.send(())?;
        Ok(())
    });
    let buffered =
        input.start_at_hotkey(Arc::clone(&clock), Arc::new(|_| {}), plan(&home, &queue))?;
    // Hold the consumer until both callbacks have entered the queue so
    // peak occupancy is independent of OS scheduling.
    admitted.recv_timeout(Duration::from_secs(3))?;
    let mut samples = Vec::new();
    CancellationToken::new().with_scope(|scope| {
        (buffered.capture)(
            &scope,
            &mut |s, _, at| {
                assert_eq!(
                    at,
                    if samples.is_empty() {
                        key - TimeDelta::milliseconds(5)
                    } else {
                        key
                    }
                );
                samples.extend_from_slice(s);
                Ok(())
            },
            None,
            None,
        )
    })?;
    assert_eq!(samples, [vec![0.75; 80], vec![0.25; 80]].concat());
    assert_eq!(clock.peak_samples.load(Ordering::Acquire), 160);
    assert!(!queue.unsaved());
    Ok(())
}

#[test]
fn overlay_activation_startup_backpressure_drains_the_high_water_packet() -> Result<()> {
    let home = tempfile::tempdir()?;
    let queue = Arc::new(RecoveryQueue::default());
    for frames in [1, 2048] {
        let clock = Arc::new(Activation::new());
        let (done, ready) = mpsc::channel();
        let input = CaptureInput::new(LiveAudioSource::Microphone, move |scope, sink| {
            let batch = vec![0.5; frames];
            let mut total = 0usize;
            while !scope.is_cancelled() {
                sink(&batch, 48_000, Utc::now())?;
                total += batch.len();
            }
            done.send(total)?;
            Ok(())
        });
        let buffered =
            input.start_at_hotkey(Arc::clone(&clock), Arc::new(|_| {}), plan(&home, &queue))?;
        let sent = ready.recv_timeout(Duration::from_secs(5))?;
        assert_eq!(sent, if frames == 1 { 3072 } else { 1_572_864 });
        assert!(clock.pressure.load(Ordering::Acquire));
        let mut received = 0;
        let result = CancellationToken::new().with_scope(|scope| {
            (buffered.capture)(
                &scope,
                &mut |s, _, _| {
                    received += s.len();
                    Ok(())
                },
                None,
                None,
            )
        });
        assert!(result.unwrap_err().to_string().contains("memory limit"));
        assert_eq!(received, sent);
        assert_eq!(clock.peak_samples.load(Ordering::Acquire), sent);
        assert!(!queue.unsaved());
    }
    Ok(())
}
