//! A bounded, CPU-only exercise of Studio's Live view. This module owns no
//! native services, GUI runtime, window, clipboard, capture or delivery lane.
mod preview_theme;
mod raster;
mod screenshots;
#[cfg(feature = "dot")]
use super::dot_delivery::DotDelivery;
use super::session::DiagnosticsInfo;
use super::session::SessionSettings;
use super::session::StudioData;
use super::session::StudioMode;
use super::theme::StudioTheme;
use super::views::live::LiveViewState;
use super::views::live::{self};
use crate::capture::LiveAudioSource;
use crate::domain::RecordingId;
use crate::live_microphone::LiveTelemetryEvent;
use chrono::DateTime;
use chrono::TimeDelta;
use chrono::Utc;
use eframe::egui::Context;
use eframe::egui::Event;
use eframe::egui::Modifiers;
use eframe::egui::PointerButton;
use eframe::egui::Pos2;
use eframe::egui::RawInput;
use eframe::egui::Rect;
use eframe::egui::Shape;
use eframe::egui::Vec2;
use eframe::egui::ViewportId;
use eframe::egui::vec2;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use facet::Facet;
pub use preview_theme::PreviewTheme;
pub(crate) use screenshots::screenshots;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use uuid::Uuid;

const WORDS: &str = "Blue bird";
const IPA: &str = "bluː bɜːd";
const PLAIN_PATH: &str = "synthetic/20261223T120000Z.plain.txt";
const DETAILED_PATH: &str = "synthetic/20261223T120000Z.detailed.ndjson";

#[expect(
    clippy::struct_excessive_bools,
    reason = "headless check report serializes independent boolean invariants"
)]
#[derive(Facet)]
pub(crate) struct HeadlessReport {
    display: &'static str,
    view: &'static str,
    frames: u32,
    words_visible: bool,
    ipa_before_toggle: bool,
    ipa_after_toggle: bool,
    documents: usize,
    original_preserved: bool,
    sharing_armed: bool,
    pending_batches: usize,
}

struct Viewport {
    ctx: Context,
    size: Vec2,
    frames: u32,
    studio: Arc<Mutex<StudioData>>,
    live: LiveViewState,
    settings: SessionSettings,
    diagnostics: DiagnosticsInfo,
    #[cfg(feature = "dot")]
    dot: DotDelivery,
}

struct Frame(Vec<(String, Pos2)>);

impl Frame {
    fn contains(&self, value: &str) -> bool {
        self.0.iter().any(|(text, _)| text.contains(value))
    }

    fn center(&self, label: &str) -> Result<Pos2> {
        self.0
            .iter()
            .find(|(text, _)| text == label)
            .map(|(_, pos)| *pos)
            .ok_or_else(|| eyre!("Missing visible control {label}"))
    }
}

impl Viewport {
    fn fixture() -> Self {
        let ctx = Context::default();
        // Use the same styles and egui's bundled fonts, without OS font discovery.
        StudioTheme::apply_visuals(&ctx);
        let mut data = StudioData::default();
        data.composer_folder = Some(crate::history::TranscriptFolder::fixture(
            "Synthetic / Transcripts".into(),
        ));
        data.apply(LiveTelemetryEvent::StudioTranscriptOpened {
            plain_path: PathBuf::from(PLAIN_PATH),
            detailed_path: PathBuf::from(DETAILED_PATH),
        });
        data.apply(LiveTelemetryEvent::WindowTranscribed {
            local_only: false,
            recording_id: RecordingId::from(Uuid::from_u128(1)),
            utterance_seq: Some(1),
            source: LiveAudioSource::Microphone,
            started_at: DateTime::<Utc>::UNIX_EPOCH,
            duration_ms: 700,
            phones_ms: Some(8),
            whisper_ms: Some(12),
            words: vec![(TimeDelta::zero(), WORDS.into())],
            phonemes: vec![
                (TimeDelta::zero(), "bluː".into()),
                (TimeDelta::milliseconds(350), "bɜːd".into()),
            ],
            wav_path: PathBuf::default(),
            retained: false,
            queued_windows: 0,
            unprocessed_secs: 0.0,
        });
        Self {
            ctx,
            size: vec2(1140.0, 680.0),
            frames: 0,
            studio: Arc::new(Mutex::new(data)),
            live: LiveViewState::default(),
            settings: SessionSettings {
                mode: StudioMode::WordsAndPhonemes,
                listen_only_in_overlay: true,
                ..Default::default()
            },
            diagnostics: DiagnosticsInfo {
                word_engine: crate::speech::SpeechEngine::Whisper,
                word_model: Ok(PathBuf::default()),
                phone_model: Ok(PathBuf::default()),
                vad_present: true,
                cuda_label: String::new(),
            },
            #[cfg(feature = "dot")]
            dot: DotDelivery::default(),
        }
    }

    fn frame(&mut self, events: Vec<Event>) -> Result<Frame> {
        let rect = Rect::from_min_size(Pos2::ZERO, self.size);
        let mut input = RawInput {
            screen_rect: Some(rect),
            time: Some(f64::from(self.frames) / 60.0),
            events,
            ..Default::default()
        };
        let root = input.viewports.entry(ViewportId::ROOT).or_default();
        root.native_pixels_per_point = Some(1.0);
        root.inner_rect = Some(rect);
        root.outer_rect = Some(rect);
        root.focused = Some(true);
        self.frames += 1;
        #[cfg(feature = "dot")]
        let mut requested = false;
        let mut output = self.ctx.run_ui(input, |ui| {
            // Render the actual unverified control. Never dispatch its action,
            // even if a regression were to make the checkbox clickable.
            #[cfg(feature = "dot")]
            let (ready, armed) = {
                requested |= self.dot.arm_checkbox(ui).is_some();
                (self.dot.ready(), self.dot.is_armed())
            };
            #[cfg(not(feature = "dot"))]
            let (ready, armed) = (false, false);
            let _action = live::show(
                ui,
                &mut self.live,
                &self.studio,
                &self.diagnostics,
                self.settings.mode,
                self.settings.listen_only_in_overlay,
                ready,
                armed,
            );
        });
        output.textures_delta.clear();
        #[cfg(feature = "dot")]
        ensure!(!requested, "Unverified sharing requested consent");
        ensure!(
            output.platform_output.commands.is_empty(),
            "Unexpected platform request"
        );
        ensure!(
            output.viewport_output.len() == 1
                && output.viewport_output.contains_key(&ViewportId::ROOT),
            "Unexpected viewport"
        );
        let labels = output
            .shapes
            .iter()
            .filter_map(|item| {
                let Shape::Text(t) = &item.shape else {
                    return None;
                };
                let center = t.pos + t.galley.size() * 0.5;
                (rect.contains(center) && item.clip_rect.contains(center))
                    .then(|| (t.galley.text().to_owned(), center))
            })
            .collect();
        let meshes = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        ensure!(!meshes.is_empty(), "Studio produced no paint primitives");
        Ok(Frame(labels))
    }

    fn click(&mut self, frame: &Frame, label: &str) -> Result<Frame> {
        let pos = frame.center(label)?;
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![Event::PointerMoved(pos), button(true)])?;
        self.frame(vec![button(false)])?;
        // The toolbar changes the document or display options after the
        // transcript snapshot is made. Observe the next frame.
        self.frame(vec![])
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::click_private_setting;

pub(crate) fn run() -> Result<HeadlessReport> {
    let mut viewport = Viewport::fixture();
    viewport.frame(vec![])?;
    let start = viewport.frame(vec![])?;
    #[cfg(feature = "dot")]
    let guarded = viewport.click(&start, "Send messages to Dot")?;
    #[cfg(not(feature = "dot"))]
    let guarded = {
        ensure!(
            !start.contains("Send messages to Dot"),
            "Standalone exposed a sharing control"
        );
        viewport.frame(vec![])?
    };
    let ipa_only = viewport.click(&guarded, "IPA only")?;
    ensure!(
        ipa_only.contains(IPA) && !ipa_only.contains(WORDS),
        "IPA-only display mode must show phonemes without English words"
    );
    let words_only = viewport.click(&ipa_only, "Words")?;
    viewport.size = vec2(760.0, 520.0);
    viewport.frame(vec![])?;
    let compact = viewport.frame(vec![])?;
    let fresh = viewport.click(&compact, "New document")?;
    let data = viewport
        .studio
        .lock()
        .map_err(|_poisoned| eyre!("Studio fixture unavailable"))?;
    let (sharing_armed, pending_batches) = data.sharing_status();
    #[cfg(feature = "dot")]
    let sharing_armed = sharing_armed || viewport.dot.is_armed();
    let report = HeadlessReport {
        display: "headless",
        view: "live",
        frames: viewport.frames,
        words_visible: start.contains(WORDS)
            && words_only.contains(WORDS)
            && compact.contains(WORDS),
        ipa_before_toggle: start.contains(IPA),
        ipa_after_toggle: words_only.contains(IPA) || compact.contains(IPA),
        documents: data.documents.len(),
        original_preserved: data
            .documents
            .first()
            .and_then(|doc| doc.utterances.first())
            .is_some_and(|line| line.words == WORDS && line.phonemes == IPA),
        sharing_armed,
        pending_batches,
    };
    ensure!(
        start.contains(PLAIN_PATH) && start.contains(DETAILED_PATH),
        "Active plain and detailed transcript paths must render visibly without hover"
    );
    ensure!(
        report.words_visible && report.ipa_before_toggle && !report.ipa_after_toggle,
        "Live transcript or IPA display check failed"
    );
    ensure!(
        report.documents == 2
            && report.original_preserved
            && data.active_document().is_empty()
            && !fresh.contains(WORDS),
        "New document check failed"
    );
    ensure!(
        !report.sharing_armed && report.pending_batches == 0,
        "Unexpected sharing state"
    );
    Ok(report)
}
