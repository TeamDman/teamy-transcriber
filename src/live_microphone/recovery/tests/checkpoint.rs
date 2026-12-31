//! Optional local timing probe. No live recorder, models, retained files or IPC.
use super::*;
use std::io::Write;
use std::time::Instant;

#[test]
#[ignore = "writes generated PCM and durable synthetic receipts under temporary folders"]
fn measure_checkpoint_cost() -> Result<()> {
    let mut stage = Vec::new();
    let mut finish = Vec::new();
    let mut large = Vec::new();
    for n in 0..33 {
        let root = tempfile::tempdir()?;
        let plan = plan(root.path());
        let row = accept(&plan)?;
        let result = synthetic_result("checkpoint fixture");
        let start = Instant::now();
        row.save_source();
        let staged = start.elapsed().as_micros();
        let start = Instant::now();
        row.complete(result);
        let committed = start.elapsed().as_micros();
        check_once(&row, "checkpoint fixture")?;
        if n > 0 {
            stage.push(staged);
            finish.push(committed);
        }
    }
    let pcm = vec![0.125; 30 * 48_000];
    for n in 0..13 {
        let root = tempfile::tempdir()?;
        let plan = plan(root.path());
        let row = plan.admit(LiveAudioSource::Microphone, Utc::now(), 48_000, pcm.clone())?;
        let start = Instant::now();
        row.save_source();
        let elapsed = start.elapsed().as_micros();
        assert!(row.source_saved());
        if n > 0 {
            large.push(elapsed);
        }
    }
    for (case, mut times) in [("stage", stage), ("finish", finish), ("30s", large)] {
        times.sort_unstable();
        let count = times.len();
        writeln!(
            std::io::stderr(),
            "checkpoint case={case} trials={count} median_us={} p95_us={}",
            times[(count - 1) / 2],
            times[(count * 95).div_ceil(100) - 1],
        )?;
    }
    Ok(())
}
