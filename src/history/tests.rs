use super::*;
use crate::live_microphone::StudioTranscriptFile;
use crate::paths::AppHome;
use crate::ui_egui::transcript_directory::TranscriptDirectory;
use chrono::DateTime;
use chrono::Utc;
#[cfg(windows)]
use std::os::windows::fs::symlink_dir;
#[cfg(windows)]
use std::os::windows::fs::symlink_file;

#[test]
fn groups_pairs_orphans_legacy_and_interrupted_writers_without_rewriting() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let folder = TranscriptFolder::fixture(root.to_owned());
    let open = || {
        StudioTranscriptFile::create_in_dir(
            root,
            DateTime::<Utc>::UNIX_EPOCH,
            ["Mic".into(), "Playback".into()],
        )
    };
    let mut first = open()?;
    let mut second = open()?;
    first.write_chunk(
        DateTime::<Utc>::UNIX_EPOCH,
        110,
        None,
        ["f", "ə"],
        ["fixture"],
        Some(31),
    )?;
    second.write_chunk(
        DateTime::<Utc>::UNIX_EPOCH,
        120,
        None,
        ["t"],
        ["torn"],
        Some(32),
    )?;
    first.finish()?;
    // Simulate a lost owner. Drop must never mark this session closed.
    drop(second);
    let rows = folder.list()?;
    assert_eq!(rows.len(), 2);
    let closed = rows.iter().find(|r| r.state == "Closed").unwrap();
    let open = rows.iter().find(|r| r.state == "Unconfirmed").unwrap();
    assert_ne!(closed.id, open.id);
    let preview = folder.select(&closed.id)?;
    assert!(preview.text.contains("fixture"));
    assert!(preview.timeline.contains("1970-01-01") && preview.timeline.contains("Ended"));
    let path = open.detailed.as_ref().unwrap();
    let mut bytes = fs::read(path)?;
    bytes.extend_from_slice(b"{\"event\":\"utter");
    fs::write(path, &bytes)?;
    let plain = open.plain.as_ref().unwrap();
    fs::write(plain, "an earlier plain snapshot")?;
    let both = folder.select(&open.id)?;
    assert_eq!(both.text, "an earlier plain snapshot");
    assert_eq!(both.recovered.trim(), "torn");
    assert_eq!(fs::read_to_string(plain)?, "an earlier plain snapshot");
    fs::remove_file(plain)?;
    fs::write(root.join("lone.plain.txt"), "text only")?;
    fs::write(root.join("older.txt"), "legacy")?;
    fs::write(root.join("legacy.ndjson"), "{\"notes\":true}\n")?;
    fs::write(root.join("ignored.bin"), "outside index")?;
    let nested = root.join("other");
    fs::create_dir(&nested)?;
    fs::write(nested.join("unused.plain.txt"), "out of scope")?;
    assert_eq!(folder.list()?.len(), 5);
    let recovered = folder.select(&open.id)?;
    assert_eq!(recovered.entry.state, "Incomplete");
    assert_eq!(recovered.text.trim(), "torn");
    assert_ne!(recovered.warnings.len(), 0);
    assert_eq!(fs::read(path)?, bytes);
    assert_eq!(folder.select("lone")?.text, "text only");
    assert_eq!(folder.select("file:older.txt")?.text, "legacy");
    assert!(
        folder
            .select("file:legacy.ndjson")?
            .journal
            .contains("notes")
    );
    let _rejection = folder.select("../older.txt").unwrap_err();
    let _rejection = folder.select("other/unused").unwrap_err();
    let _rejection = folder.select(&path.display().to_string()).unwrap_err();
    Ok(())
}

#[test]
fn invalid_or_unavailable_message_links_cannot_pull_in_unrelated_text() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("transcripts");
    fs::create_dir(&root)?;
    let folder = TranscriptFolder::fixture(root.clone());
    let id = uuid::Uuid::new_v4();
    let key = format!("message:{id}");
    let original = r#"{"event":"utterance","utterance_seq":42,"captured_at":"2026-12-23T11:00:01Z","duration_ms":401,"is_playback":false,"words":["wrong"],"phonemes":[]}"#;
    fs::write(tmp.path().join("outside.detailed.ndjson"), original)?;
    let mut message = crate::composition::SavedMessage {
        document: id,
        revision: 1,
        typed: "typed note".into(),
        entries: Vec::new(),
        updated_at: "2026-12-23T11:01:02Z".into(),
        sources: vec![("../outside.detailed.ndjson".into(), vec![42])],
        unavailable: 0,
    };
    message.save(&root)?;
    let _rejection = folder.select(&key).unwrap_err();
    message.sources[0].0 = "bounded.detailed.ndjson".into();
    message.save(&root)?;
    let missing = folder.select(&key)?;
    assert!(!missing.warnings.is_empty() && missing.text.ends_with("typed note"));
    fs::write(
        root.join("bounded.detailed.ndjson"),
        format!("{original}\n{original}\n"),
    )?;
    let duplicate = folder.select(&key)?;
    assert!(!duplicate.text.contains("wrong") && !duplicate.warnings.is_empty());
    let home = AppHome(tmp.path().to_owned());
    let _rejection =
        TranscriptFolder::resolve(&home, &TranscriptDirectory::Default, true).unwrap_err();
    let _rejection = TranscriptFolder::resolve(
        &home,
        &TranscriptDirectory::Custom(home.join("private/transcripts")),
        false,
    )
    .unwrap_err();
    Ok(())
}

#[test]
fn private_aliases_and_missing_custom_folders_fail_closed() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = AppHome(tmp.path().to_owned());
    let folder = |path| TranscriptFolder::resolve(&home, &TranscriptDirectory::Custom(path), false);
    let _rejection = folder(home.join("other/../private/transcripts")).unwrap_err();
    let missing = home.join("never-created");
    let custom = folder(missing.clone())?;
    let _rejection = custom.list().unwrap_err();
    assert!(custom.validate(true).is_err());
    assert!(!missing.exists());
    fs::create_dir_all(home.join("private/transcripts"))?;
    #[cfg(windows)]
    assert!(
        folder(home.join("PRIVATE/transcripts"))
            .and_then(|f| f.validate(false))
            .is_err()
    );
    let alias = home.join("alias");
    #[cfg(windows)]
    let link = symlink_dir(home.join("private/transcripts"), &alias);
    #[cfg(unix)]
    let link = std::os::unix::fs::symlink(home.join("private/transcripts"), &alias);
    #[cfg(any(unix, windows))]
    if link.is_ok() {
        let aliased = folder(alias)?;
        let _rejection = aliased.list().unwrap_err();
        assert!(aliased.validate(true).is_err());
    }
    Ok(())
}

#[test]
fn bounded_tail_keeps_aligned_completion_and_detects_long_damaged_lines() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let folder = TranscriptFolder::fixture(root.to_owned());
    fs::write(root.join("long.plain.txt"), "fixture")?;
    let journal = root.join("long.detailed.ndjson");
    let end = "{\"event\":\"session_end\",\"timestamp\":\"2026-12-23T12:00:00Z\"}\n";
    let padded = format!(
        "ignored earlier line\n{end}{}\n",
        " ".repeat(8191 - end.len())
    );
    fs::write(&journal, padded)?;
    assert_eq!(folder.entry("long")?.state, "Closed");
    fs::write(&journal, format!("{end}{}\n", "x".repeat(10000)))?;
    assert_eq!(folder.entry("long")?.state, "Incomplete");
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn never_follow_a_file_link_or_recurse() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("scoped");
    fs::create_dir(&root)?;
    let target = tmp.path().join("outside.txt");
    fs::write(&target, "synthetic")?;
    let link = root.join("link.plain.txt");
    #[cfg(windows)]
    if let Err(e) = symlink_file(&target, &link) {
        if e.raw_os_error() == Some(1314) {
            return Ok(());
        }
        return Err(e.into());
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link)?;
    assert!(checked(&root, &link).is_err());
    assert_eq!(TranscriptFolder::fixture(root).list()?.len(), 0);
    Ok(())
}

#[test]
fn recovers_legacy_and_multi_block_interwoven_appendices_in_chronological_order() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("transcripts");
    fs::create_dir(&root)?;
    let folder = TranscriptFolder::fixture(root.clone());

    let journal_name = "session.detailed.ndjson";
    let journal_lines = concat!(
        r#"{"event":"utterance","utterance_seq":1,"captured_at":"2026-12-30T10:00:10Z","duration_ms":500,"is_playback":false,"words":["First","spoken"],"phonemes":[]}"#,
        "\n",
        r#"{"event":"utterance","utterance_seq":2,"captured_at":"2026-12-30T10:00:30Z","duration_ms":500,"is_playback":false,"words":["Second","spoken"],"phonemes":[]}"#,
        "\n",
    );
    fs::write(root.join(journal_name), journal_lines)?;

    // 1. Legacy .appendix.json file without the `entries` field loads cleanly and interweaves
    //    using its `updated_at` timestamp (placed between utterance 1 and utterance 2).
    let legacy_id = uuid::Uuid::new_v4();
    let legacy_json = format!(
        r#"{{"document":"{legacy_id}","revision":1,"updated_at":"2026-12-30T10:00:20Z","typed":"legacy middle note","sources":[["{journal_name}",[1,2]]],"unavailable":0}}"#
    );
    fs::write(root.join(format!("{legacy_id}.appendix.json")), legacy_json)?;
    let legacy_preview = folder.select(&format!("message:{legacy_id}"))?;
    assert_eq!(legacy_preview.warnings.len(), 0);
    assert_eq!(legacy_preview.typed, "legacy middle note");
    assert_eq!(
        legacy_preview.text,
        "First spoken\n\nAppendix (typed)\nlegacy middle note\n\nSecond spoken"
    );

    // 2. Multi-block timestamped appendix interweaves before, between, and after utterances.
    let multi_id = uuid::Uuid::new_v4();
    let multi_message = crate::composition::SavedMessage {
        document: multi_id,
        revision: 3,
        updated_at: "2026-12-30T10:00:45Z".into(),
        typed: "before note\nmid note\nafter note".into(),
        entries: vec![
            crate::composition::SavedAppendixEntry {
                id: uuid::Uuid::new_v4(),
                created_at: "2026-12-30T10:00:05Z".into(),
                updated_at: "2026-12-30T10:00:05Z".into(),
                text: "before note".into(),
            },
            crate::composition::SavedAppendixEntry {
                id: uuid::Uuid::new_v4(),
                created_at: "2026-12-30T10:00:20Z".into(),
                updated_at: "2026-12-30T10:00:45Z".into(),
                text: "mid note".into(),
            },
            crate::composition::SavedAppendixEntry {
                id: uuid::Uuid::new_v4(),
                created_at: "2026-12-30T10:00:40Z".into(),
                updated_at: "2026-12-30T10:00:40Z".into(),
                text: "after note".into(),
            },
        ],
        sources: vec![(journal_name.into(), vec![1, 2])],
        unavailable: 0,
    };
    multi_message.save(&root)?;
    let multi_preview = folder.select(&format!("message:{multi_id}"))?;
    assert_eq!(multi_preview.warnings.len(), 0);
    assert_eq!(
        multi_preview.text,
        concat!(
            "Appendix (typed)\n",
            "before note\n\n",
            "First spoken\n\n",
            "Appendix (typed)\n",
            "mid note\n\n",
            "Second spoken\n\n",
            "Appendix (typed)\n",
            "after note",
        )
    );
    Ok(())
}
