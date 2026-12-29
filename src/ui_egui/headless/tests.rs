use super::*;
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
    assert!(commands.is_empty());
    let pos = frame.center(text)?;
    let button = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    assert!(
        paint(ctx, vec![Event::PointerMoved(pos), button(true)], draw)
            .1
            .is_empty()
    );
    Ok(paint(ctx, vec![button(false)], draw).1)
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
        assert!(paint(&ctx, vec![], &mut show).1.is_empty());
        assert!(
            paint(&ctx, vec![Event::Paste("typed context".into())], &mut show)
                .1
                .is_empty()
        );
        assert!(click(&ctx, &mut show, "Done")?.is_empty());
    }
    assert!(!editor.visible);
    {
        let data = viewport.studio.lock().unwrap();
        assert_eq!(data.active_document().appendix.text, "typed context");
        assert_eq!(data.active_document().appendix.revision, 1);
        assert!(!data.dot_batches.is_armed() && data.dot_batches.unsent_batches() == 0);
    }
    drop(viewport);
    let preview = folder.select(&format!("message:{document}"))?;
    assert!(preview.warnings.is_empty());
    let mut history = HistoryView::fixture(folder.list()?, preview);
    let mut controls = ControlBarState::default();
    let mut show = |ui: &mut Ui| history.show(ui, &mut controls, None);
    let ctx = Context::default();
    assert!(paint(&ctx, vec![], &mut show).1.is_empty());
    let copied = click(&ctx, &mut show, "Copy message")?;
    assert!(
        matches!(copied.as_slice(),[OutputCommand::CopyText(text)] if text=="Blue bird\n\nAppendix (typed)\ntyped context")
    );
    // A fresh frame accommodates the new confirmation bar.
    assert!(paint(&ctx, vec![], &mut show).1.is_empty());
    assert!(click(&ctx, &mut show, "Typed only")?.is_empty());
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
    assert_eq!(data.documents[0].appendix.text, "notes β");
    assert!(data.active_document().is_empty());
    assert!(!data.dot_batches.is_armed() && !viewport.dot.is_armed());
    assert_eq!(data.dot_batches.unsent_batches(), 0);
    Ok(())
}
