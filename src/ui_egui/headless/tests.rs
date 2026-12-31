#[cfg(feature = "tinyasr-cpu")]
mod recovery;

use super::*;
use crate::ui_egui::session::SessionController;
use eframe::egui::OutputCommand;
use eframe::egui::Ui;

/// Keep virtual platform effects as test data. No OS clipboard or input backend.
fn paint(
    ctx: &Context,
    events: Vec<Event>,
    draw: &mut impl FnMut(&mut Ui),
) -> (Frame, Vec<OutputCommand>) {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(960.0, 605.0))),
        events,
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, draw);
    // Semantic test only. No GPU or texture consumer is attached.
    output.textures_delta.clear();
    assert_eq!(output.viewport_output.len(), 1);
    let labels = output
        .shapes
        .iter()
        .filter_map(|item| {
            let Shape::Text(t) = &item.shape else {
                return None;
            };
            let pos = t.pos + t.galley.size() * 0.5;
            item.clip_rect
                .contains(pos)
                .then(|| (t.galley.text().to_owned(), pos))
        })
        .collect();
    (Frame(labels), output.platform_output.commands)
}

fn click(ctx: &Context, draw: &mut impl FnMut(&mut Ui), text: &str) -> Result<Vec<OutputCommand>> {
    let (frame, commands) = paint(ctx, vec![], draw);
    assert_eq!(commands.len(), 0);
    let pos = frame.center(text)?;
    let button = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    assert_eq!(
        paint(ctx, vec![Event::PointerMoved(pos), button(true)], draw)
            .1
            .len(),
        0
    );
    Ok(paint(ctx, vec![button(false)], draw).1)
}

pub(crate) fn click_private_setting(
    session: &SessionController,
    settings: &mut SessionSettings,
) -> Result<()> {
    use crate::ui_egui::control_bar::show_settings_drawer;
    use crate::ui_egui::control_bar_state::ControlBarState;
    use crate::ui_egui::session::DeviceInventory;
    use crate::ui_egui::speech_picker::SpeechPicker;
    let ctx = Context::default();
    let mut controls = ControlBarState::default();
    controls.speech = SpeechPicker::fixture();
    let mut devices = DeviceInventory::default();
    let mut draw = |ui: &mut Ui| {
        show_settings_drawer(
            ui,
            &mut controls,
            settings,
            &mut devices,
            session,
            |_, _, _| {},
        );
    };
    assert_eq!(click(&ctx, &mut draw, "Private")?.len(), 0);
    Ok(())
}

#[test]
fn overlay_editor_and_history_copy_keep_one_local_message() -> Result<()> {
    use crate::history::TranscriptFolder;
    use crate::ui_egui::control_bar_state::ControlBarState;
    use crate::ui_egui::views::appendix::Editor;
    use crate::ui_egui::views::history::HistoryView;
    let temp = tempfile::tempdir()?;
    let folder = TranscriptFolder::fixture(temp.path().to_owned());
    std::fs::write(temp.path().join("preview.detailed.ndjson"),
        r#"{"event":"utterance","utterance_seq":1,"captured_at":"2026-12-23T12:00:01Z","duration_ms":700,"is_playback":false,"words":["Blue bird"],"phonemes":[]}"#.to_owned()+"\n")?;
    let viewport = Viewport::fixture();
    let document = {
        let mut data = viewport.studio.lock().unwrap();
        data.composer_folder = Some(folder.clone());
        data.documents[0].utterances[0].detailed_transcript_path =
            Some(folder.path.join("preview.detailed.ndjson"));
        data.active_document().appendix.id
    };
    let mut editor = Editor::default();
    editor.visible = true;
    editor.focus = true;
    let ctx = Context::default();
    {
        let mut show = |ui: &mut Ui| editor.popup_body(ui, &viewport.studio, document);
        assert_eq!(paint(&ctx, vec![], &mut show).1.len(), 0);
        assert_eq!(
            paint(&ctx, vec![Event::Paste("typed context".into())], &mut show)
                .1
                .len(),
            0
        );
        assert_eq!(click(&ctx, &mut show, "Done")?.len(), 0);
    };
    assert!(!editor.visible);
    {
        let data = viewport.studio.lock().unwrap();
        assert_eq!(data.active_document().appendix.text(), "typed context");
        assert_eq!(data.active_document().appendix.revision, 1);
        assert_eq!(data.sharing_status(), (false, 0));
    };
    drop(viewport);
    let preview = folder.select(&format!("message:{document}"))?;
    assert_eq!(preview.warnings.len(), 0);
    let mut history = HistoryView::fixture(folder.list()?, preview);
    let mut controls = ControlBarState::default();
    let mut show = |ui: &mut Ui| history.show(ui, &mut controls, None);
    let ctx = Context::default();
    assert_eq!(paint(&ctx, vec![], &mut show).1.len(), 0);
    let copied = click(&ctx, &mut show, "Copy message")?;
    assert!(
        matches!(copied.as_slice(),[OutputCommand::CopyText(text)] if text=="Blue bird\n\nAppendix (typed)\ntyped context")
    );
    // A fresh frame accommodates the new confirmation bar.
    assert_eq!(paint(&ctx, vec![], &mut show).1.len(), 0);
    assert_eq!(click(&ctx, &mut show, "Typed only")?.len(), 0);
    let copied = click(&ctx, &mut show, "Copy text")?;
    assert!(matches!(copied.as_slice(),[OutputCommand::CopyText(text)] if text=="typed context"));
    Ok(())
}

#[test]
fn live_edit_via_pointer_and_keyboard_stays_local_across_new_document() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut viewport = Viewport::fixture();
    viewport.studio.lock().unwrap().composer_folder = Some(
        crate::history::TranscriptFolder::fixture(temp.path().to_owned()),
    );
    viewport.frame(vec![])?;
    let live = viewport.frame(vec![])?;
    assert!(live.contains("History"));
    let open = viewport.click(&live, "Add appendix")?;
    assert!(open.contains("Hide appendix"));
    viewport.frame(vec![Event::Paste("notes β".into())])?;
    let typed = viewport.frame(vec![])?;
    let hidden = viewport.click(&typed, "Hide appendix")?;
    assert!(hidden.contains("Appendix (typed)") && hidden.contains("notes β"));
    let fresh = viewport.click(&hidden, "New document")?;
    assert!(!fresh.contains("notes β"));
    let data = viewport.studio.lock().unwrap();
    assert_eq!(data.documents[0].appendix.text(), "notes β");
    assert!(data.active_document().is_empty());
    #[cfg(feature = "dot")]
    assert!(!viewport.dot.is_armed());
    assert_eq!(data.sharing_status(), (false, 0));
    Ok(())
}

#[test]
fn multi_block_appendix_editor_adds_and_deletes_timestamped_blocks() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut viewport = Viewport::fixture();
    viewport.studio.lock().unwrap().composer_folder = Some(
        crate::history::TranscriptFolder::fixture(temp.path().to_owned()),
    );
    viewport.frame(vec![])?;
    let live = viewport.frame(vec![])?;
    let open = viewport.click(&live, "Add appendix")?;
    assert!(open.contains("Hide appendix"));
    viewport.frame(vec![Event::Paste("first block".into())])?;
    let with_first = viewport.frame(vec![])?;
    assert!(with_first.contains("+ Add / Paste block"));

    let with_draft = viewport.click(&with_first, "+ Add / Paste block")?;
    assert!(with_draft.contains("Cancel"));
    viewport.frame(vec![Event::Paste("second block".into())])?;
    let with_both = viewport.frame(vec![])?;
    assert!(with_both.contains("2 blocks"));

    {
        let data = viewport.studio.lock().unwrap();
        let entries = data.active_document().appendix.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].text, "first block");
        assert_eq!(entries[1].text, "second block");
        assert!(entries[1].created_at >= entries[0].created_at);
    };

    // Clicking the first visible "Delete" button removes the first block cleanly.
    let after_delete = viewport.click(&with_both, "Delete")?;
    assert!(after_delete.contains("1 block"));
    let data = viewport.studio.lock().unwrap();
    let entries = data.active_document().appendix.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text, "second block");
    Ok(())
}

#[test]
fn compact_hotkeys_keep_both_actions_beside_their_binding_in_each_theme() {
    use crate::ui_egui::theme::StudioThemePreference;
    use crate::ui_egui::views::hotkeys::HotkeysViewState;

    let ctx = Context::default();
    StudioTheme::apply_visuals(&ctx);
    let mut state = HotkeysViewState::default();
    for preference in StudioThemePreference::ALL {
        preference.activate(&ctx);
        let (frame, actions) = paint(&ctx, vec![], &mut |ui| {
            // The 150% preview has 634 logical points left after its rail and margins.
            ui.set_width(634.0);
            screenshots::hotkey_fixture(ui, &mut state);
        });
        assert_eq!(actions.len(), 0);
        let rows = |label: &str| {
            frame
                .0
                .iter()
                .filter_map(|(text, center)| (text == label).then_some(center.y))
                .collect::<Vec<_>>()
        };
        let rebind = rows("Rebind");
        let remove = rows("Remove");
        assert_eq!(rebind.len(), 3);
        assert_eq!(remove.len(), 3);
        for (left, right) in rebind.iter().zip(remove) {
            assert!(
                (left - right).abs() < 1.0,
                "Detached Remove at {right}, Rebind at {left}"
            );
        }
    }
}

#[test]
fn overlay_activation_timing_fields_open_in_event_log_without_content() -> Result<()> {
    use crate::live_microphone::Activation;
    use crate::ui_egui::views::event_log;
    use std::time::Duration;
    use teamy_tracing::capture::CaptureLayer;
    use teamy_tracing::capture::LogBuffer;
    use tracing_subscriber::Registry;
    use tracing_subscriber::prelude::*;

    let buffer = LogBuffer::new();
    let subscriber =
        Registry::default().with(CaptureLayer::new(&buffer, Arc::new(|| true), |_| {}));
    tracing::subscriber::with_default(subscriber, || {
        let clock = Activation::new();
        clock.first_packet.set(Duration::from_millis(10)).unwrap();
        clock.observe(&LiveTelemetryEvent::WordPreview {
            source: LiveAudioSource::Microphone,
            text: WORDS.to_owned(),
        });
        clock.report();
        clock.report();
    });
    let rows = buffer.records_since(&mut 0);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].fields.len(), 12);
    assert!(!format!("{:?}", rows[0].fields).contains(WORDS));
    let ctx = Context::default();
    StudioTheme::apply_visuals(&ctx);
    let mut state = event_log::EventLogViewState::default();
    state.view.filter = "Dictation activation".into();
    let mut draw = |ui: &mut Ui| {
        event_log::show(ui, &mut state, &buffer);
    };
    assert_eq!(
        click(&ctx, &mut draw, "Info · Dictation activation")?.len(),
        0
    );
    for _ in 0..16 {
        let (frame, commands) = paint(&ctx, vec![], &mut draw);
        assert_eq!(commands.len(), 0);
        if frame.contains("first_packet_us: Some(10000)")
            && frame.contains("partial_us: Some(")
            && frame.contains("overlay_waveform_us: None")
        {
            return Ok(());
        }
    }
    Err(eyre!("Activation diagnostics missing from Event Log"))
}

#[test]
fn theme_switch_preserves_log_filters_and_retained_records() {
    use crate::ui_egui::theme::StudioThemePreference;
    use crate::ui_egui::views::event_log;
    use std::time::SystemTime;
    use teamy_tracing::capture::LogBuffer;
    use teamy_tracing::capture::LogLevel;
    use teamy_tracing::capture::LogRecord;
    use teamy_tracing::capture::LogValue;

    let buffer = LogBuffer::new();
    buffer.push(LogRecord {
        level: LogLevel::Error,
        message: "Synthetic issue".into(),
        target: "synthetic".into(),
        fields: vec![("example".into(), LogValue::Text("fixture".into()))],
        file: None,
        line: None,
        timestamp: SystemTime::UNIX_EPOCH,
        spans: vec![],
    });
    let mut state = event_log::EventLogViewState::default();
    let ctx = Context::default();
    StudioTheme::apply_visuals(&ctx);
    for choice in StudioThemePreference::ALL {
        choice.activate(&ctx);
        for (filter, found) in [("missing", false), ("FIXTURE", true)] {
            state.view.filter = filter.into();
            let (frame, actions) = paint(&ctx, vec![], &mut |ui| {
                event_log::show(ui, &mut state, &buffer);
            });
            assert_eq!(frame.contains("Synthetic issue"), found);
            assert_eq!(actions.len(), 0);
        }
        assert_eq!(buffer.records_since(&mut 0).len(), 1);
    }
}

#[test]
fn theme_picker_operates_while_capture_controls_are_disabled() -> Result<()> {
    use crate::ui_egui::control_bar;
    use crate::ui_egui::theme::StudioThemePreference;
    use eframe::egui::Theme;

    let mut v = Viewport::fixture();
    let ctx = v.ctx.clone();
    let mut draw = |ui: &mut Ui| {
        let previous = v.settings.theme;
        control_bar::show_session_settings_row(ui, &mut v.settings, true);
        if previous != v.settings.theme {
            v.settings.theme.activate(ui.ctx());
        }
    };
    for (label, choice, expected) in [
        ("System (dark)", "Light", Theme::Light),
        ("Light", "Dark", Theme::Dark),
        ("Dark", "System", Theme::Dark),
    ] {
        assert_eq!(click(&ctx, &mut draw, label)?.len(), 0);
        assert_eq!(click(&ctx, &mut draw, choice)?.len(), 0);
        let (frame, commands) = paint(&ctx, vec![], &mut draw);
        assert_eq!(commands.len(), 0);
        assert!(frame.contains(choice));
        assert_eq!(ctx.theme(), expected);
    }
    assert_eq!(v.settings.theme, StudioThemePreference::System);
    let data = v.studio.lock().unwrap();
    assert_eq!(data.sharing_status(), (false, 0));
    Ok(())
}
#[test]
fn recovery_panel_flushes_the_real_queue_and_leaves_private_work_separate() -> Result<()> {
    use crate::live_microphone::recovery::CapturePlan;
    use crate::live_microphone::recovery::Results;
    use crate::native_whisper::cuda::CudaWhisperOptions;
    use crate::paths::AppHome;
    use crate::paths::CacheHome;
    use crate::storage::RecordingStore;
    use crate::ui_egui::views::recovery_panel::RecoveryPanel;
    use std::sync::atomic::AtomicU64;
    let root = tempfile::tempdir()?;
    let mut session = SessionController::new(
        AppHome(root.path().into()),
        CacheHome(root.path().join("cache")),
        CudaWhisperOptions::default(),
    );
    for private in [false, true] {
        let queue = session.recovery(private);
        let plan = CapturePlan {
            queue: Arc::clone(&queue),
            store: RecordingStore::new(if private {
                root.path().join("private")
            } else {
                root.path().to_path_buf()
            }),
            keep: true,
            words: false,
            phones: false,
            target: None,
            sequence: Arc::new(AtomicU64::new(1)),
            session: Uuid::new_v4(),
        };
        queue.fault.once("source-create");
        let row = plan.admit(
            LiveAudioSource::Microphone,
            Utc::now(),
            16_000,
            vec![0.3; 3200],
        )?;
        row.complete(Results::default());
        assert!(!row.source_saved());
    }
    let ctx = Context::default();
    StudioTheme::apply_visuals(&ctx);
    let mut panel = RecoveryPanel::default();
    let mut draw = |ui: &mut Ui| panel.show(ui, &mut session, false, false);
    let first = paint(&ctx, vec![], &mut draw).0;
    assert!(first.contains("WAV in memory") && first.contains("Recording recovery"));
    assert_eq!(click(&ctx, &mut draw, "Flush all")?.len(), 0);
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while session.recovery_busy() {
        session.poll();
        ensure!(
            std::time::Instant::now() < limit,
            "flush worker did not finish"
        );
        std::thread::yield_now();
    }
    assert!(!session.recovery(false).snapshot().unsaved());
    assert!(session.recovery(true).snapshot().unsaved());
    assert!(session.unsaved());
    assert_eq!(session.lock().sharing_status(), (false, 0));
    let second = paint(&ctx, vec![], &mut |ui| {
        panel.show(ui, &mut session, false, false);
    })
    .0;
    assert!(second.contains("Pending files saved"));
    Ok(())
}

#[test]
fn retry_controls_require_selection_and_return_the_displayed_recording_only() -> Result<()> {
    use crate::live_microphone::recovery::RecoveryAction;
    use crate::ui_egui::views::recovery_panel::RecoveryPanel;
    let ctx = Context::default();
    StudioTheme::apply_visuals(&ctx);
    let mut panel = RecoveryPanel::default();
    let id = RecordingId::new();
    let actions = std::cell::RefCell::new(Vec::new());
    let mut draw = |ui: &mut Ui| {
        if let Some(action) = panel.retained_controls(ui, id, false) {
            actions.borrow_mut().push(action);
        }
    };
    let _ = paint(&ctx, vec![], &mut draw);
    for label in ["Run retry", "Words", "Phonemes (IPA)"] {
        assert_eq!(click(&ctx, &mut draw, label)?.len(), 0);
        assert!(actions.borrow().is_empty());
    }
    assert_eq!(click(&ctx, &mut draw, "Run retry")?.len(), 0);
    assert_eq!(
        *actions.borrow(),
        [RecoveryAction::RetryRecording {
            recording_id: id,
            words: true,
            phonemes: true
        }]
    );
    Ok(())
}
