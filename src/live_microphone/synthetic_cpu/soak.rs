//! Real, paced, device-free capture through staging, VAD, draft, daemon
//! scheduling, final recognition and cleanup. Only a checksum-pinned fixture.
use super::*;
use crate::paths::AppHome;
use std::collections::HashMap;

#[derive(Default)]
struct Counters {
    pending: HashMap<RecordingId, Instant>,
    latencies: Vec<u128>,
    high_water: usize,
    drafts: usize,
    finals: usize,
    words: usize,
    failures: usize,
    anchor_hits: usize,
}

impl Counters {
    fn observe(&mut self, event: LiveTelemetryEvent) {
        match event {
            LiveTelemetryEvent::WordPreview { text, .. } if !text.is_empty() => {
                self.drafts += 1;
            }
            LiveTelemetryEvent::WindowQueued {
                recording_id,
                queued_windows,
                ..
            } => {
                self.pending.insert(recording_id, Instant::now());
                self.high_water = self.high_water.max(queued_windows);
            }
            LiveTelemetryEvent::WindowTranscribed {
                recording_id,
                words,
                phonemes,
                ..
            } => {
                assert_eq!(phonemes.len(), 0);
                if let Some(queued) = self.pending.remove(&recording_id) {
                    self.latencies.push(queued.elapsed().as_millis());
                }
                self.finals += 1;
                for (_, line) in words {
                    self.words += line.split_whitespace().count();
                    self.anchor_hits += line.to_lowercase().matches("train").count();
                }
            }
            LiveTelemetryEvent::WindowFailed { .. } => self.failures += 1,
            _ => {}
        }
    }
}

#[test]
#[ignore = "paced CPU and file I/O, pinned TinyASR weights and synthetic fixture required"]
fn paced_studio_cpu_soak() -> Result<()> {
    let _trace = crate::speech::qualification_trace();
    let temp = tempfile::tempdir()?;
    let home = AppHome(temp.path().join("app"));
    let store = RecordingStore::new(home.as_ref());
    let dir = PathBuf::from(std::env::var("TEAMY_TEST_TINYASR_PACK")?);
    let package = WhisperModelDir::from(dir.canonicalize()?);
    let mut samples = synthetic_utterance()?;
    // Pad each utterance to a 20ms packet boundary and force speech end.
    samples.resize(samples.len().next_multiple_of(320) + 16_000, 0.0);
    let periods = std::env::var("TEAMY_TEST_LIVE_ROUNDS").map_or(Ok(48usize), |n| n.parse())?;
    ensure!((1..=128).contains(&periods), "choose 1..128 repeats");
    let counters = Arc::new(Mutex::new(Counters::default()));
    let measured = Arc::clone(&counters);
    let options = LiveTranscriptionOptions {
        engine: SpeechEngine::Tinyasr,
        cuda: CudaWhisperOptions::default(),
        chunk_ms: MicrophoneChunkMilliseconds::try_from(30_000).unwrap(),
        keep_recording: false,
        inactivity: None,
        transcript_file: None,
        studio_transcript_dir: None,
        telemetry: Some(Arc::new(move |event| {
            measured.lock().unwrap().observe(event);
        })),
        flush_signal: None,
        rotate_signal: None,
        recovery: None,
        utterance_sequence: None,
    };
    let scheduler = Arc::new(PriorityInferenceScheduler::start_with_state(
        SharedModelHost::for_home(Arc::default(), &home),
    )?);
    let started = Instant::now();
    let capture = CaptureInput::new(LiveAudioSource::Microphone, move |_, sink| {
        let _capture_trace = crate::speech::qualification_trace();
        let epoch = Utc::now();
        let clock = Instant::now();
        let mut offset = 0usize;
        let mut max_late = 0;
        for n in 0..periods {
            for block in samples.as_chunks::<320>().0 {
                let due = Duration::from_millis(u64::try_from(offset / 16)?);
                std::thread::sleep(due.saturating_sub(clock.elapsed()));
                max_late = max_late.max(clock.elapsed().saturating_sub(due).as_millis());
                sink(block, 16_000, packet_sample_time(epoch, offset, 16_000)?)?;
                offset += block.len();
            }
            if (n + 1).is_multiple_of(8) || n + 1 == periods {
                tracing::info!(target: "speech_measure",
                    "repeats={} paced_audio_ms={} max_late_ms={max_late}",
                    n + 1,
                    offset / 16
                );
            }
        }
        Ok(())
    });
    CancellationToken::new().with_scope(|scope| {
        run_live_session_with_shared_scheduler(
            &store,
            &package,
            &Recognition::Words,
            &options,
            &scope,
            vec![capture],
            &mut std::io::sink(),
            &scheduler,
        )
    })?;
    scheduler.shutdown();
    let mut c = counters.lock().unwrap();
    c.latencies.sort_unstable();
    let n = c.latencies.len();
    let quantile = |pct: usize| {
        c.latencies
            .get((n * pct).div_ceil(100).saturating_sub(1))
            .copied()
    };
    tracing::info!(target:"speech_measure",
        "elapsed_ms={} drafts={} finished={} words={} anchors={} failed={} high_water={} observed={} queue_to_final_ms p50={:?} p95={:?} max={:?}",
        started.elapsed().as_millis(),
        c.drafts,
        c.finals,
        c.words,
        c.anchor_hits,
        c.failures,
        c.high_water,
        n,
        quantile(50),
        quantile(95),
        quantile(100)
    );
    ensure!(
        c.failures == 0 && c.anchor_hits == periods && c.drafts >= periods,
        "missing or duplicated synthetic speech"
    );
    ensure!(
        n > 0 && store.list_recordings()?.is_empty(),
        "incomplete drain"
    );
    Ok(())
}
