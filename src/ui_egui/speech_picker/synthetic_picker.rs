//! Drive real egui controls without a window, model inference or any input device.
use super::*;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::speech::Selection;
use eframe::egui::Event;
use eframe::egui::PointerButton;
use eframe::egui::Pos2;
use eframe::egui::RawInput;
use eframe::egui::Rect;
use eframe::egui::Shape;
use eframe::egui::vec2;
use std::time::Instant;

fn click(picker: &mut SpeechPicker, ctx: &Context, running: bool, caption: &str) -> Option<Action> {
    let mut frame = |events| {
        let mut action = None;
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(710.0, 500.0))),
                events,
                ..Default::default()
            },
            |ui| action = picker.draw(ui, running),
        );
        // This test only inspects button geometry. No native renderer is attached.
        output.textures_delta.clear();
        let target = output.shapes.iter().find_map(|item| match &item.shape {
            Shape::Text(text) if text.galley.text() == caption => {
                let bounds = Rect::from_min_size(text.pos, text.galley.size());
                assert!(item.clip_rect.contains_rect(bounds), "{caption} clipped");
                Some(bounds.center())
            }
            _ => None,
        });
        (target, action)
    };
    let pos = frame(vec![]).0.expect("picker button");
    let button = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: eframe::egui::Modifiers::default(),
    };
    assert!(
        frame(vec![Event::PointerMoved(pos), button(true)])
            .1
            .is_none()
    );
    frame(vec![button(false)]).1
}

fn finish(picker: &mut SpeechPicker, ctx: &Context, diagnostics: &mut DiagnosticsInfo) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while picker.busy() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        picker.poll(diagnostics, false, ctx);
    }
    assert!(
        !picker.busy() && picker.error.is_none(),
        "{:?}",
        picker.error
    );
}

#[test]
#[ignore = "requires the pinned English package for a real Check and Save"]
fn picker_checks_before_saving_and_disables_changes_during_capture() -> eyre::Result<()> {
    let fixture = tempfile::tempdir()?;
    let home = AppHome(fixture.path().join("home"));
    let cache = CacheHome(fixture.path().join("cache"));
    let session = SessionController::new(home.clone(), cache, CudaWhisperOptions::default());
    let mut diagnostics = DiagnosticsInfo {
        word_engine: SpeechEngine::Whisper,
        word_model: Err("fixture".into()),
        phone_model: Err("fixture".into()),
        vad_present: false,
        cuda_label: String::new(),
    };
    let mut picker = SpeechPicker::fixture();
    picker.selected.as_mut().unwrap().selected = SpeechEngine::Whisper;
    picker.dir = std::env::var("TEAMY_TEST_TINYASR_PACK")?;
    picker.edited();
    let ctx = Context::default();
    let save = "Use for new sessions";
    assert!(click(&mut picker, &ctx, false, save).is_none());
    let check = click(&mut picker, &ctx, false, "Check").expect("Check click");
    assert_eq!(check, Action::Check);
    picker.request(check, &session, ctx.clone());
    finish(&mut picker, &ctx, &mut diagnostics);
    assert!(picker.ready());
    assert!(click(&mut picker, &ctx, true, save).is_none());
    assert!(!home.join("speech-model.json").exists());
    assert_eq!(diagnostics.word_engine, SpeechEngine::Whisper);
    let action = click(&mut picker, &ctx, false, save).expect("Save click");
    assert_eq!(action, Action::Save);
    picker.request(action, &session, ctx.clone());
    finish(&mut picker, &ctx, &mut diagnostics);
    assert!(picker.saved);
    assert_eq!(diagnostics.word_engine, SpeechEngine::Tinyasr);
    assert_eq!(Selection::read(&home)?.engine, SpeechEngine::Tinyasr);
    assert!(diagnostics.vad_present && !session.is_running());
    assert!(!home.join("recordings").exists());
    Ok(())
}
