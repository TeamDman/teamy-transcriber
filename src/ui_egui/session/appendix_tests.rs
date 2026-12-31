use super::*;
use crate::composition::ComposerCommand;
use crate::composition::MAX_TYPED_BYTES;
use crate::composition::compose;
use crate::history::TranscriptFolder;
use crate::transcript::TranscriptTextMode;
use crate::ui_egui::hotkeys::TranscriptCopyOptions;
use crate::ui_egui::hotkeys::copy_active_transcript_and_start_new_doc;
use eyre::Result;
use std::fs;

fn speech(seq: u64, path: PathBuf, words: &str) -> TranscriptUtterance {
    TranscriptUtterance {
        utterance_seq: seq,
        at: DateTime::<Utc>::UNIX_EPOCH,
        speaker: None,
        source: StudioSource::Microphone,
        words: words.into(),
        phonemes: "ipa".into(),
        dot_state: UtteranceDotState::NotTargeted,
        detailed_transcript_path: Some(path),
    }
}

fn event(seq: u64, words: &str) -> Result<String> {
    Ok(
        facet_json::to_string(&crate::live_microphone::StudioTranscriptEvent::Utterance {
            utterance_seq: Some(seq),
            captured_at: "2026-12-23T10:00:00Z".into(),
            duration_ms: 111,
            speaker: None,
            is_playback: false,
            words: vec![words.into()],
            phonemes: vec!["first".into(), "second".into()],
        })? + "\n",
    )
}

#[test]
fn appendix_recovers_exact_document_after_loss_of_live_owner() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let folder = TranscriptFolder::fixture(temp.path().to_owned());
    let path = folder.path.join("session-a.detailed.ndjson");
    let second = folder.path.join("session-b.detailed.ndjson");
    let original = event(1, "earlier")? + &event(2, "chosen")? + &event(3, "later")?;
    fs::write(&path, &original)?;
    fs::write(&second, event(2, "rotated")?)?;
    let mut studio = StudioData {
        composer_folder: Some(folder.clone()),
        ..StudioData::default()
    };
    studio.append_utterance(speech(1, path.clone(), "earlier"));
    studio.new_document();
    studio.append_utterance(speech(2, path.clone(), "chosen"));
    let document = studio.active_document().appendix.id;
    let first = ComposerCommand::Append {
        document,
        revision: 0,
        text: "initial".into(),
    };
    studio.composer(first.clone()).unwrap();
    let _rejection = studio.composer(first).unwrap_err();
    studio
        .composer(ComposerCommand::Edit {
            document,
            revision: 1,
            text: "note α".into(),
        })
        .unwrap();
    studio.append_utterance(speech(2, second, "rotated"));
    let reply = studio
        .composer(ComposerCommand::Append {
            document,
            revision: 2,
            text: "https://example.invalid".into(),
        })
        .unwrap();
    assert_eq!(reply.revision, 3);
    assert!(!format!("{reply:?}").contains("note α"));
    assert_eq!(studio.sharing_status(), (false, 0));
    #[cfg(feature = "dot")]
    assert_eq!(studio.collect_unsent_dot_utterances().len(), 0);
    // Recover the completed atomic revision from disk BEFORE Drop or normal shutdown.
    let key = reply.history_id.unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while studio.composer(ComposerCommand::Status).unwrap().storage != "saved" {
        assert!(Instant::now() < deadline, "appendix save stalled");
        std::thread::yield_now();
    }
    let before = folder.select(&key)?;
    assert_eq!(
        before.text,
        "chosen\nrotated\n\nAppendix (typed)\nnote α\nhttps://example.invalid"
    );
    assert_eq!(before.warnings.len(), 0);
    assert!(before.timeline.contains("[2026-12-23T10:00:00Z] Mic"));
    studio.new_document();
    let _rejection = studio
        .composer(ComposerCommand::Edit {
            document,
            revision: 3,
            text: "stale".into(),
        })
        .unwrap_err();
    studio.append_utterance(speech(3, path.clone(), "later"));
    drop(studio);
    let restarted = StudioData::default();
    assert!(restarted.active_document().is_empty());
    assert_eq!(restarted.sharing_status(), (false, 0));
    assert_eq!(folder.select(&key)?.text, before.text);
    assert_eq!(fs::read_to_string(path)?, original);
    Ok(())
}

#[test]
fn appendix_is_private_by_default_and_copy_finish_never_queues_delivery() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = AppHome(temp.path().to_owned());
    let mut settings = SessionSettings {
        private: true,
        ..Default::default()
    };
    let mut studio = StudioData::default();
    let document = studio.active_document().appendix.id;
    let edit = |text: &str| ComposerCommand::Edit {
        document,
        revision: 0,
        text: text.into(),
    };
    let _rejection = studio
        .handle_composer(&home, &settings, edit("private"))
        .unwrap_err();
    assert!(!home.join("transcripts").exists());
    settings.private = false;
    let _rejection = studio
        .handle_composer(&home, &settings, edit(&"é".repeat(MAX_TYPED_BYTES / 2 + 1)))
        .unwrap_err();
    let _rejection = studio.composer(edit("line\0break")).unwrap_err();
    studio.composer(edit("typed only")).unwrap();
    assert!(!studio.active_document().is_empty());
    assert!(
        studio
            .active_document()
            .history_label(true)
            .contains("typed appendix")
    );
    let shared = Arc::new(Mutex::new(studio));
    let options = TranscriptCopyOptions::default();
    let mut pasted = String::new();
    let _rejection =
        copy_active_transcript_and_start_new_doc(
            &shared,
            &options,
            None,
            |_| Err("blocked".into()),
        )
        .unwrap_err();
    let result = copy_active_transcript_and_start_new_doc(&shared, &options, None, |text| {
        pasted = text.into();
        Ok(())
    })
    .unwrap();
    assert_eq!(pasted, "Appendix (typed)\ntyped only\n");
    assert_eq!(result, Some((0, 2)));
    assert!(
        copy_active_transcript_and_start_new_doc(&shared, &options, None, |_| Err(
            "unexpected second copy".into()
        ))
        .unwrap()
        .is_none()
    );
    let state = shared.lock().unwrap();
    assert!(state.active_document().is_empty());
    #[cfg(feature = "dot")]
    assert_eq!(state.collect_unsent_dot_utterances().len(), 0);
    assert_eq!(state.sharing_status(), (false, 0));
    assert_eq!(compose("untouched speech".into(), ""), "untouched speech");
    Ok(())
}

#[test]
fn changing_the_appendix_during_clipboard_write_never_finishes_a_different_draft() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut data = StudioData {
        composer_folder: Some(TranscriptFolder::fixture(tmp.path().to_owned())),
        ..StudioData::default()
    };
    let document = data.active_document().appendix.id;
    data.composer(ComposerCommand::Edit {
        document,
        revision: 0,
        text: "A".into(),
    })
    .unwrap();
    let studio = Arc::new(Mutex::new(data));
    let result = copy_active_transcript_and_start_new_doc(
        &studio,
        &TranscriptCopyOptions::default(),
        None,
        |text| {
            assert_eq!(text, "Appendix (typed)\nA\n");
            studio.lock().unwrap().composer(ComposerCommand::Edit {
                document,
                revision: 1,
                text: "B".into(),
            })?;
            Ok(())
        },
    );
    let _rejection = result.unwrap_err();
    let mut data = studio.lock().unwrap();
    assert_eq!(data.active_document().appendix.text(), "B");
    data.close_typed_document();
    assert!(data.active_document().is_empty());
    assert_eq!(data.documents[0].appendix.text(), "B");
    assert_eq!(data.sharing_status(), (false, 0));
    Ok(())
}

#[test]
fn a_live_note_stays_in_its_original_folder_until_cleared() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let first = TranscriptFolder::fixture(tmp.path().join("first"));
    let second = TranscriptFolder::fixture(tmp.path().join("second"));
    fs::create_dir(&first.path)?;
    fs::create_dir(&second.path)?;
    let mut state = StudioData {
        composer_folder: Some(first.clone()),
        ..StudioData::default()
    };
    let original = state.active_document_id;
    let document = state.active_document().appendix.id;
    let edit = |revision, text: &str| ComposerCommand::Edit {
        document,
        revision,
        text: text.into(),
    };
    state.composer(edit(0, "only in first")).unwrap();
    state.composer_folder = Some(second.clone());
    let _rejection = state.composer(ComposerCommand::Status).unwrap_err();
    let _rejection = state.composer(edit(1, "wrong destination")).unwrap_err();
    state.composer_folder = Some(first.clone());
    let cleared = state.composer(edit(1, "  \r\n  ")).unwrap();
    assert_eq!(cleared.typed_bytes, 0);
    assert!(cleared.history_id.is_none());
    let deadline = Instant::now() + Duration::from_secs(8);
    while state.composer(ComposerCommand::Status).unwrap().storage != "empty" {
        assert!(Instant::now() < deadline, "appendix removal stalled");
        std::thread::yield_now();
    }
    state.composer_folder = Some(second.clone());
    let current = state.composer(edit(2, "only in second")).unwrap();
    state.new_document();
    assert!(state.select_document(original));
    let _rejection = state.composer(ComposerCommand::Status).unwrap_err();
    let _rejection = state.composer(edit(3, "closed")).unwrap_err();
    state.return_to_live_document();
    assert_ne!(
        state.composer(ComposerCommand::Status).unwrap().document,
        document
    );
    drop(state);
    assert_eq!(first.list()?.len(), 0);
    assert_eq!(
        second.select(&current.history_id.unwrap())?.typed,
        "only in second"
    );
    Ok(())
}

#[test]
fn missing_journal_reports_partial_without_making_an_extra_copy_of_speech() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let folder = TranscriptFolder::fixture(tmp.path().to_owned());
    let mut state = StudioData {
        composer_folder: Some(folder.clone()),
        ..StudioData::default()
    };
    let document = state.active_document().appendix.id;
    let mut voice = speech(7, PathBuf::new(), "never save these words");
    voice.detailed_transcript_path = None;
    state.append_utterance(voice);
    let status = state
        .composer(ComposerCommand::Append {
            document,
            revision: 0,
            text: "typed".into(),
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while state.composer(ComposerCommand::Status).unwrap().storage != "partial" {
        assert!(Instant::now() < deadline, "partial save stalled");
        std::thread::yield_now();
    }
    let preview = folder.select(&status.history_id.unwrap())?;
    assert_ne!(preview.warnings.len(), 0);
    assert_eq!(preview.text, "Appendix (typed)\ntyped");
    assert!(!fs::read_to_string(preview.entry.message.unwrap())?.contains("never save"));
    assert_eq!(state.sharing_status(), (false, 0));
    Ok(())
}

#[test]
fn completion_updates_recovery_links_without_changing_typed_time_or_adding_a_send() -> Result<()> {
    use crate::domain::RecordingId;
    use crate::live_microphone::StudioTranscriptFile;
    let temp = tempfile::tempdir()?;
    let folder = TranscriptFolder::fixture(temp.path().to_owned());
    let mut studio = StudioData {
        composer_folder: Some(folder.clone()),
        ..StudioData::default()
    };
    let at = DateTime::<Utc>::UNIX_EPOCH;
    let mut writer =
        StudioTranscriptFile::create_in_dir(temp.path(), at, ["Mic".into(), "Playback".into()])?;
    let pair = folder.list()?.pop().unwrap();
    studio.apply(LiveTelemetryEvent::StudioTranscriptOpened {
        plain_path: pair.plain.unwrap(),
        detailed_path: pair.detailed.unwrap(),
    });
    let document = studio.active_document().appendix.id;
    let status = studio
        .composer(ComposerCommand::Edit {
            document,
            revision: 0,
            text: "local link".into(),
        })
        .unwrap();
    let edited = studio.active_document().appendix.edited_at;
    let seq = writer.write_chunk(at, 700, None, ["bluː", "bɜːd"], ["blue bird"], Some(84))?;
    studio.apply(LiveTelemetryEvent::WindowTranscribed {
        local_only: false,
        recording_id: RecordingId::new(),
        utterance_seq: seq,
        source: LiveAudioSource::Microphone,
        started_at: at,
        duration_ms: 700,
        phones_ms: Some(10),
        whisper_ms: Some(13),
        words: vec![(TimeDelta::zero(), "blue bird".into())],
        phonemes: vec![
            (TimeDelta::zero(), "bluː".into()),
            (TimeDelta::milliseconds(300), "bɜːd".into()),
        ],
        wav_path: PathBuf::new(),
        retained: false,
        queued_windows: 0,
        unprocessed_secs: 0.0,
    });
    writer.finish()?;
    assert_eq!(studio.active_document().appendix.edited_at, edited);
    assert!(
        studio
            .active_document()
            .history_label(false)
            .contains("1 line + appendix")
    );
    let shared = Arc::new(Mutex::new(studio));
    let mut clipboard = String::new();
    copy_active_transcript_and_start_new_doc(
        &shared,
        &TranscriptCopyOptions::default(),
        None,
        |s| {
            clipboard = s.to_owned();
            Ok(())
        },
    )
    .unwrap();
    assert!(
        clipboard.contains("blue bird") && clipboard.ends_with("Appendix (typed)\nlocal link\n")
    );
    assert_eq!(clipboard.matches("local link").count(), 1);
    assert_eq!(shared.lock().unwrap().sharing_status(), (false, 0));
    drop(shared);
    let message = folder.select(&status.history_id.unwrap())?;
    assert!(message.timeline.contains(&edited.to_rfc3339()));
    assert!(message.timeline.contains("[1970-01-01"));
    assert_eq!(message.text, "blue bird\n\nAppendix (typed)\nlocal link");
    assert_eq!(message.warnings.len(), 0);
    Ok(())
}

#[test]
fn clearing_does_not_resurrect_a_previous_revision() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let folder = TranscriptFolder::fixture(tmp.path().to_owned());
    let mut state = StudioData {
        composer_folder: Some(folder.clone()),
        ..StudioData::default()
    };
    let document = state.active_document().appendix.id;
    for revision in 0..50 {
        let text = if revision == 49 {
            String::new()
        } else {
            format!("draft {revision}")
        };
        state
            .composer(ComposerCommand::Edit {
                document,
                revision,
                text,
            })
            .unwrap();
    }
    drop(state);
    assert_eq!(folder.list()?.len(), 0);
    Ok(())
}

#[test]
fn interwoven_copy_places_timestamped_blocks_chronologically_and_preserves_created_at_on_edit()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let folder = TranscriptFolder::fixture(tmp.path().to_owned());
    let mut studio = StudioData {
        composer_folder: Some(folder),
        ..StudioData::default()
    };
    let document = studio.active_document().appendix.id;

    let t_before = DateTime::parse_from_rfc3339("2026-12-23T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let t_u1 = DateTime::parse_from_rfc3339("2026-12-23T10:00:10Z")
        .unwrap()
        .with_timezone(&Utc);
    let t_mid = DateTime::parse_from_rfc3339("2026-12-23T10:00:20Z")
        .unwrap()
        .with_timezone(&Utc);
    let t_u2 = DateTime::parse_from_rfc3339("2026-12-23T10:00:30Z")
        .unwrap()
        .with_timezone(&Utc);
    let t_after = DateTime::parse_from_rfc3339("2026-12-23T10:00:40Z")
        .unwrap()
        .with_timezone(&Utc);

    let mut u1 = speech(1, PathBuf::new(), "First sentence");
    u1.at = t_u1;
    u1.phonemes.clear();
    let mut u2 = speech(2, PathBuf::new(), "Second sentence");
    u2.at = t_u2;
    u2.phonemes.clear();
    studio.append_utterance(u1);
    studio.append_utterance(u2);

    // Append entries at specific timestamps directly on the active document's appendix,
    // then edit the middle entry through ComposerCommand::EditEntry (at Utc::now())
    // and verify its original created_at is preserved so it stays between u1 and u2!
    let doc = studio.documents.last_mut().unwrap();
    let _ = doc
        .appendix
        .append_entry("Before note".into(), t_before)
        .unwrap();
    let mid_id = doc
        .appendix
        .append_entry("Middle typo".into(), t_mid)
        .unwrap()
        .unwrap();
    let _ = doc
        .appendix
        .append_entry("After note".into(), t_after)
        .unwrap();
    let revision = doc.appendix.revision;

    let status = studio
        .composer(ComposerCommand::EditEntry {
            document,
            revision,
            entry_id: mid_id,
            text: "Middle fixed".into(),
        })
        .unwrap();
    assert_eq!(status.revision, revision + 1);
    let edited_entry = studio
        .active_document()
        .appendix
        .entries()
        .iter()
        .find(|e| e.id == mid_id)
        .unwrap();
    assert_eq!(edited_entry.created_at, t_mid);
    assert!(edited_entry.updated_at >= t_mid);

    let shared = Arc::new(Mutex::new(studio));
    let options = TranscriptCopyOptions::default();
    options.set_text_mode(TranscriptTextMode::Words);
    let mut copied = String::new();
    let outcome = copy_active_transcript_and_start_new_doc(&shared, &options, None, |text| {
        copied = text.to_owned();
        Ok(())
    })
    .unwrap();
    assert_eq!(outcome, Some((2, 2)));
    assert_eq!(
        copied,
        concat!(
            "Appendix (typed)\n",
            "Before note\n\n",
            "First sentence\n\n",
            "Appendix (typed)\n",
            "Middle fixed\n\n",
            "Second sentence\n\n",
            "Appendix (typed)\n",
            "After note\n",
        )
    );
    Ok(())
}
