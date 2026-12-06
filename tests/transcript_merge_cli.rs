use eyre::Result;
use facet::Facet;
use std::fs;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use teamy_transcriber::transcript::TranscriptEntry;
use uuid::Uuid;

#[derive(Facet)]
struct JsonLine {
    started_at: String,
    speaker: String,
    text: String,
}

fn merge(root: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_teamy-transcriber"))
        .args(args)
        .args(["transcript", "merge", "--mic"])
        .arg(root.join("my mic.jsonl"))
        .arg("--playback")
        .arg(root.join("playback.jsonl"))
        .env("TEAMY_TRANSCRIBER_HOME_DIR", root.join("app"))
        .env("TEAMY_TRANSCRIBER_CACHE_DIR", root.join("cache"))
        .output()?)
}

fn test_root() -> Result<PathBuf> {
    let root = std::env::temp_dir().join(format!("transcript-merge-{}", Uuid::new_v4()));
    fs::create_dir(&root)?;
    Ok(root)
}

fn record(started_at: &str, text: &str) -> Result<String> {
    Ok(facet_json::to_string(&TranscriptEntry {
        started_at: started_at.parse()?,
        text: text.into(),
    })?)
}

#[test]
fn merge_sorts_capture_times_and_reads_open_transcripts() -> Result<()> {
    let root = test_root()?;
    let mic_path = root.join("my mic.jsonl");
    let mut mic = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(mic_path)?;
    let t0 = "2026-12-01T21:38:01Z";
    let t1 = "2026-12-01T21:38:01.125Z";
    let t2 = "2026-12-01T21:38:02Z";
    writeln!(mic, "{}", record(t2, "First mic entry")?)?;
    writeln!(mic, "{}", record(t0, "Salut, ça va?")?)?;
    writeln!(mic, "{}", record(t2, "Second mic entry")?)?;
    write!(mic, "{}", record(t0, "Uncommitted mic entry")?)?;
    mic.flush()?;
    fs::write(
        root.join("playback.jsonl"),
        format!(
            "{}\n{}\n",
            record(t2, "Same time")?,
            record(t1, "Très bien!\nMerci.")?,
        ),
    )?;

    let output = merge(&root, &[])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!(
            "[{t0}] Mic: Salut, ça va?\n[{t1}] Playback: Très bien!\n[{t1}] Playback: Merci.\n[{t2}] Mic: First mic entry\n[{t2}] Mic: Second mic entry\n[{t2}] Playback: Same time\n"
        )
    );

    let json = merge(&root, &["--output-format", "json"])?;
    assert!(
        json.status.success(),
        "{}",
        String::from_utf8_lossy(&json.stderr)
    );
    let lines: Vec<JsonLine> = facet_json::from_slice(&json.stdout)?;
    assert_eq!(lines.len(), 5);
    assert_eq!(lines[0].speaker, "mic");
    assert_eq!(lines[1].started_at, t1);
    assert_eq!(lines[1].speaker, "playback");
    assert_eq!(lines[1].text, "Très bien!\nMerci.");

    drop(mic);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn merge_rejects_malformed_committed_records_with_a_line_number() -> Result<()> {
    let root = test_root()?;
    let valid = record("2026-12-01T21:38:01Z", "Valid entry")?;
    fs::write(root.join("playback.jsonl"), b"")?;
    for invalid in ["{".to_owned(), format!("{valid} {valid}")] {
        fs::write(
            root.join("my mic.jsonl"),
            format!("{valid}\r\n{invalid}\r\n"),
        )?;
        let output = merge(&root, &[])?;
        assert!(!output.status.success());
        assert_eq!(output.stdout, b"");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("my mic.jsonl") && error.contains("line 2"),
            "{error}"
        );
    }

    fs::remove_dir_all(root)?;
    Ok(())
}
