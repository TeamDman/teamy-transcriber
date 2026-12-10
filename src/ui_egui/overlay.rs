//! Translucent, always-on-top floating dictation overlay viewport.
//!
//! Opens near the mouse cursor without stealing keyboard focus from the target app,
//! previews live voice activity and streaming transcript lines, and stays visible
//! while pending speech finishes transcribing before pasting.

use crate::ui_egui::hotkeys::HotkeyManager;
use crate::ui_egui::hotkeys::OVERLAY_DEFAULT_SIZE;
use crate::ui_egui::hotkeys::OverlayPhase;
use crate::ui_egui::hotkeys::OverlayState;
use crate::ui_egui::session::LevelSample;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::session::StudioData;
use crate::ui_egui::session::WaveformBin;
use crate::ui_egui::theme::StudioTheme;
use crate::ui_egui::views::live::TranscriptDisplayOptions;
use crate::ui_egui::views::live::format_transcript;
use crate::ui_egui::views::waveforms::WaveformCanvasOptions;
use crate::ui_egui::views::waveforms::paint_waveform_canvas;
use crate::ui_egui::win32_window;
use eframe::egui::Align;
use eframe::egui::Button;
use eframe::egui::CentralPanel;
use eframe::egui::Color32;
use eframe::egui::Context;
use eframe::egui::CornerRadius;
use eframe::egui::Frame;
use eframe::egui::Layout;
use eframe::egui::Margin;
use eframe::egui::RichText;
use eframe::egui::ScrollArea;
use eframe::egui::Sense;
use eframe::egui::Stroke;
use eframe::egui::Ui;
use eframe::egui::ViewportBuilder;
use eframe::egui::ViewportCommand;
use eframe::egui::ViewportId;
use eframe::egui::pos2;
use eframe::egui::vec2;
use std::sync::Arc;
use std::sync::Mutex;

const OVERLAY_WINDOW_TITLE: &str = "Teamy Transcriber Overlay";
const OVERLAY_CARD_FILL: Color32 = Color32::from_rgb(18, 20, 25);
const OVERLAY_ALPHA: u8 = 236;
const OVERLAY_WAVEFORM_HEIGHT: f32 = 42.0;

/// Stable viewport ID for the persistent floating dictation overlay window.
#[must_use]
pub fn viewport_id() -> ViewportId {
    ViewportId::from_hash_of("dictation-overlay")
}

struct OverlaySnapshot {
    session: SessionStatus,
    levels: Vec<LevelSample>,
    waveform_bins: Vec<WaveformBin>,
    transcript: String,
}

/// Keep the persistent floating dictation overlay viewport registered and render it when visible.
pub fn show(
    ctx: &Context,
    overlay: &OverlayState,
    studio: &Arc<Mutex<StudioData>>,
    display: &TranscriptDisplayOptions,
    hotkeys: &HotkeyManager,
) {
    let visible = overlay.phase != OverlayPhase::Hidden;
    let mut builder = ViewportBuilder::default()
        .with_title(OVERLAY_WINDOW_TITLE)
        .with_inner_size(OVERLAY_DEFAULT_SIZE)
        .with_decorations(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_active(false)
        .with_resizable(false)
        .with_visible(visible);
    if let Some([x, y]) = overlay.position {
        builder = builder.with_position(pos2(x, y));
    }

    let snapshot = visible.then(|| collect_snapshot(studio, display));
    ctx.show_viewport_immediate(viewport_id(), builder, |ui, _class| {
        if ui.ctx().input(|input| input.viewport().close_requested()) {
            hotkeys.dismiss_overlay();
            return;
        }
        let Some(snapshot) = &snapshot else {
            return;
        };
        win32_window::apply_overlay_opacity(OVERLAY_WINDOW_TITLE, OVERLAY_ALPHA);
        CentralPanel::default().frame(Frame::NONE).show(ui, |ui| {
            show_overlay_card(ui, overlay, snapshot, hotkeys);
        });
    });
}

fn collect_snapshot(
    studio: &Arc<Mutex<StudioData>>,
    display: &TranscriptDisplayOptions,
) -> OverlaySnapshot {
    let Ok(data) = studio.lock() else {
        return OverlaySnapshot {
            session: SessionStatus::Idle,
            levels: Vec::new(),
            waveform_bins: Vec::new(),
            transcript: String::new(),
        };
    };
    let transcript = format_transcript(
        &data.active_document().utterances,
        display.show_phonemes,
        display.show_timestamps,
    );
    OverlaySnapshot {
        session: data.session,
        levels: data.levels.iter().cloned().collect(),
        waveform_bins: data.waveform_bins.iter().copied().collect(),
        transcript,
    }
}

fn show_overlay_card(
    ui: &mut Ui,
    overlay: &OverlayState,
    snapshot: &OverlaySnapshot,
    hotkeys: &HotkeyManager,
) {
    let border_color = match overlay.phase {
        OverlayPhase::Listening => StudioTheme::ACCENT.gamma_multiply(0.75),
        OverlayPhase::Finishing => StudioTheme::WARNING.gamma_multiply(0.85),
        OverlayPhase::Hidden => StudioTheme::BORDER,
    };

    Frame::new()
        .fill(OVERLAY_CARD_FILL)
        .stroke(Stroke::new(1.5, border_color))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            show_overlay_header(ui, overlay, hotkeys);
            ui.add_space(6.0);
            paint_waveform_canvas(
                ui,
                &snapshot.waveform_bins,
                &snapshot.levels,
                WaveformCanvasOptions {
                    is_live: snapshot.session == SessionStatus::Live,
                    show_vad: true,
                    height: OVERLAY_WAVEFORM_HEIGHT,
                    show_corner_labels: false,
                    empty_hint: Some("Listening..."),
                },
            );
            ui.add_space(6.0);
            show_overlay_transcript(ui, overlay.phase, &snapshot.transcript);
        });
}

fn show_overlay_header(ui: &mut Ui, overlay: &OverlayState, hotkeys: &HotkeyManager) {
    let header_response = ui.horizontal(|ui| {
        let (dot_color, status_text) = match overlay.phase {
            OverlayPhase::Listening => (StudioTheme::ACCENT, "Listening"),
            OverlayPhase::Finishing => (StudioTheme::WARNING, "Finishing transcription..."),
            OverlayPhase::Hidden => (StudioTheme::MUTED, ""),
        };

        let (dot_rect, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
        ui.painter()
            .circle_filled(dot_rect.center(), 4.0, dot_color);
        ui.label(RichText::new(status_text).small().strong().color(dot_color));

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    Button::new(RichText::new("×").small().color(StudioTheme::MUTED))
                        .frame(false)
                        .min_size(vec2(18.0, 18.0)),
                )
                .on_hover_text("Cancel without pasting")
                .clicked()
            {
                hotkeys.dismiss_overlay();
            }
            if overlay.phase == OverlayPhase::Listening && !overlay.hotkey_label.is_empty() {
                ui.label(
                    RichText::new(format!("{} to paste", overlay.hotkey_label))
                        .small()
                        .monospace()
                        .color(StudioTheme::MUTED),
                );
            }
        });
    });

    if header_response.response.interact(Sense::drag()).dragged() {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

fn show_overlay_transcript(ui: &mut Ui, phase: OverlayPhase, transcript: &str) {
    ScrollArea::vertical()
        .id_salt("dictation-overlay-transcript")
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if transcript.is_empty() {
                let placeholder = match phase {
                    OverlayPhase::Finishing => "Waiting for speech to finish...",
                    OverlayPhase::Listening | OverlayPhase::Hidden => "Speak now...",
                };
                ui.label(RichText::new(placeholder).small().color(StudioTheme::MUTED));
            } else {
                ui.label(RichText::new(transcript).color(StudioTheme::TEXT));
            }
        });
}
