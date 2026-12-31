use super::*;
use crate::transcription::read_normalized_wav;
use eyre::ensure;
use sha2::Digest;
use std::path::Path;
use std::time::Duration;
use std::time::Instant;

#[test]
fn dropped_block_invalidates_a_whole_preview_until_the_next_boundary() {
    let (sender, rx) = sync_channel(1);
    let mut preview = Preview {
        sender: Some(sender),
        epoch: Arc::new(AtomicU64::new(0)),
        update: Arc::new(Mutex::new(Some("old".into()))),
        worker: None,
        overloaded: false,
        pending: std::collections::VecDeque::default(),
        depth: Arc::default(),
        high_water: 0,
    };
    for _ in 0..1_000 {
        preview.push(&[0.0; 512], false);
    }
    assert_eq!(preview.pending.len(), 10);
    preview.push(&[0.5; 512], true);
    assert!(preview.overloaded);
    let stale = rx.try_recv().unwrap();
    assert_ne!(stale.0, preview.epoch.load(Ordering::Acquire));
    assert_eq!(preview.take().as_deref(), Some(""));
    preview.push(&[0.5; 512], true);
    rx.try_recv().unwrap_err();
    preview.clear();
    assert_eq!(rx.try_recv().unwrap().1.len(), 0);
    preview.push(&[0.25; 512], true);
    assert_eq!(rx.try_recv().unwrap().1, [0.25; 512]);
}

#[test]
#[ignore = "paced CPU soak requires pinned models and the generated 16 kHz WAV"]
fn paced_soak() -> Result<()> {
    let _trace = crate::speech::qualification_trace();
    let folder = std::env::var("TEAMY_TEST_SAPI_FIXTURES")?;
    let wav = Path::new(&folder).join("ordinary.wav");
    ensure!(
        format!("{:x}", sha2::Sha256::digest(std::fs::read(&wav)?))
            == "f8530fc4df580da1341a34b2249a5789b682a54600023227bf6a4066ba8e9a54",
        "unexpected fixture"
    );
    let samples = read_normalized_wav(&wav)?;
    let model = TinyModel::load(Path::new(&std::env::var("TEAMY_TEST_TINYASR_PACK")?))?;
    let mut preview = Preview::start(Arc::new(model))?;
    let mut first = Vec::new();
    let mut tardy = 0;
    let mut skipped = 0;
    let mut updates = 0;
    // Simulate continuous speech through the upper duration limit,
    // each session boundary starts a fresh stream with the same weights.
    let rounds = std::env::var("TEAMY_TEST_SOAK_ROUNDS").map_or(Ok(10u32), |v| v.parse())?;
    ensure!((1..=100).contains(&rounds), "choose 1 to 100 rounds");
    let start = Instant::now();
    let mut seen = 0u64;
    for round in 1..=rounds {
        let mut began = false;
        let then = start.elapsed();
        for _ in 0..5 {
            for block in samples.chunks(512) {
                seen += u64::try_from(block.len())?;
                let due = Duration::from_micros(seen * 1_000_000 / 16_000);
                std::thread::sleep(due.saturating_sub(start.elapsed()));
                tardy = tardy.max(start.elapsed().saturating_sub(due).as_millis());
                preview.push(block, true);
                if preview.take().is_some_and(|s| !s.is_empty()) {
                    if !began {
                        began = true;
                        first.push(start.elapsed().saturating_sub(then).as_millis());
                    }
                    updates += 1;
                }
            }
        }
        if preview.overloaded {
            skipped += 1;
        }
        preview.clear();
        tracing::info!(target:"speech_measure",
            "window={round} elapsed_ms={} updates={updates} shed={skipped} observed_high_water={} max_pacer_late_ms={tardy}",
            start.elapsed().as_millis(),
            preview.high_water
        );
    }
    first.sort_unstable();
    tracing::info!(target:"speech_measure","first_draft_ms={first:?}");
    ensure!(
        first.len() == usize::try_from(rounds)? && skipped == 0 && preview.high_water <= 17,
        "preview fell behind"
    );
    Ok(())
}
