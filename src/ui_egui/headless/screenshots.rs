//! Synthetic layouts only. No attachment to an open Studio, host clipboard or GPU.
use super::Viewport;
use super::WORDS;
use super::raster::SoftwarePainter;
use crate::cli::window::capture::write_png_atomic_no_clobber;
use crate::composition::compose;
use crate::history::Entry;
use crate::history::Preview;
use crate::ui_egui::control_bar_state::ControlBarState;
use crate::ui_egui::hotkeys::OverlayPhase;
use crate::ui_egui::hotkeys::OverlayState;
use crate::ui_egui::nav::NavRailState;
use crate::ui_egui::nav::PageKind;
use crate::ui_egui::nav::nav_rail;
use crate::ui_egui::overlay::canvas::OverlayFrameInput;
use crate::ui_egui::overlay::canvas::OverlayRenderer;
use crate::ui_egui::theme::StudioTheme;
use crate::ui_egui::views::history::HistoryView;
use crate::ui_egui::views::live;
use crate::ui_egui::window_capture::encode_png;
use eframe::egui::Color32;
use eframe::egui::ColorImage;
use eframe::egui::Context;
use eframe::egui::RawInput;
use eframe::egui::Rect;
use eframe::egui::Ui;
use eframe::egui::ViewportId;
use eframe::egui::vec2;
use eframe::egui::{self};
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use facet::Facet;
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;

const NOTE: &str = "Reference notes for the blue bird study\nhttps://example.invalid/field-notes";

#[derive(Facet)]
pub(crate) struct Capture {
    path: PathBuf,
    width: u32,
    height: u32,
    scale: f32,
}

fn save(root: &Path, name: &str, scale: f32, image: &ColorImage) -> Result<Capture> {
    let path = root.join(format!("{name}-{scale}x.png"));
    let (bytes, width, height) = encode_png(image, None)?;
    write_png_atomic_no_clobber(&path, &bytes)?;
    Ok(Capture {
        path,
        width,
        height,
        scale,
    })
}

/// Egui tessellates in points. Rasterize mesh and scissor in physical pixels.
fn render(size: [u16; 2], scale: f32, mut paint: impl FnMut(&mut Ui)) -> Result<ColorImage> {
    let ctx = Context::default();
    StudioTheme::apply_visuals(&ctx);
    let mut raster =
        SoftwarePainter::with_clear_color(StudioTheme::PANEL.to_normalized_gamma_f32());
    let rect = Rect::from_min_size(
        egui::Pos2::ZERO,
        vec2(f32::from(size[0]), f32::from(size[1])) / scale,
    );
    for frame in 0..4 {
        let mut input = RawInput {
            screen_rect: Some(rect),
            time: Some(f64::from(frame) / 60.),
            ..Default::default()
        };
        let info = input.viewports.entry(ViewportId::ROOT).or_default();
        info.native_pixels_per_point = Some(scale);
        info.inner_rect = Some(rect);
        info.outer_rect = Some(rect);
        info.focused = Some(true);
        let mut output = ctx.run_ui(input, |ui| paint(ui));
        let changes = std::mem::take(&mut output.textures_delta.set);
        let free = std::mem::take(&mut output.textures_delta.free);
        ensure!(
            output.platform_output.commands.is_empty() && output.viewport_output.len() == 1,
            "Virtual paint requested platform work"
        );
        raster.update(
            changes
                .into_iter()
                .flat_map(|(id, patches)| patches.into_iter().map(move |patch| (id, patch))),
        )?;
        if frame == 3 {
            let mut jobs = ctx.tessellate(output.shapes, output.pixels_per_point);
            for job in &mut jobs {
                job.clip_rect.min *= scale;
                job.clip_rect.max *= scale;
                if let egui::epaint::Primitive::Mesh(mesh) = &mut job.primitive {
                    for vertex in &mut mesh.vertices {
                        vertex.pos *= scale;
                    }
                }
            }
            return raster.paint(size, &jobs);
        }
        raster.free(&free);
    }
    Err(eyre!("No synthetic frame"))
}

fn history(paired: bool) -> HistoryView {
    let examples = [
        ("message:1948d415-4b54-43ba-9861-9cebf828d0c1", "Appendix"),
        ("20261223T120000Z", "Closed"),
        ("20261223T115745Z", "Incomplete"),
        ("20261223T110000Z", "Unconfirmed"),
        ("file:field notes.txt", "Legacy"),
    ];
    let rows: Vec<_> = examples
        .into_iter()
        .map(|(id, state)| Entry {
            id: id.into(),
            state: state.into(),
            modified: "2026-12-23T12:00:00.000Z".into(),
            bytes: 468,
            message: id
                .strip_prefix("message:")
                .map(|key| PathBuf::from(format!("{key}.appendix.json"))),
            plain: (state == "Closed" || state == "Unconfirmed")
                .then(|| PathBuf::from(format!("{id}.plain.txt"))),
            detailed: (!id.contains(':')).then(|| PathBuf::from(format!("{id}.detailed.ndjson"))),
        })
        .collect();
    let preview = if paired {
        Preview {
            entry: rows[1].clone(),
            text: WORDS.into(),
            timeline: format!(
                "Started 2026-12-23T12:00:00Z · Mic / Playback\n[12:00:01] Mic · {WORDS}\nEnded 2026-12-23T12:00:10Z"
            ),
            journal: r#"{"event":"session_end","timestamp":"2026-12-23T12:00:10Z"}"#.into(),
            ..Preview::default()
        }
    } else {
        Preview {
            entry: rows[0].clone(),
            text: compose(WORDS.into(), NOTE),
            typed: NOTE.into(),
            timeline: format!("[12:00:01] Mic · {WORDS}"),
            ..Preview::default()
        }
    };
    HistoryView::fixture(rows, preview)
}

fn overlay(scale: f32) -> Result<ColorImage> {
    let mut renderer = OverlayRenderer::synthetic()?;
    let frame = renderer.render(
        &OverlayFrameInput {
            phase: OverlayPhase::Listening,
            hotkey_label: "F23".into(),
            accent_color: StudioTheme::ACCENT,
            is_live: false,
            speech_active: false,
            vad_probability: None,
            waveform_bins: Vec::new(),
            transcript: crate::composition::overlay_preview(WORDS.into(), NOTE),
            now: Instant::now(),
            close_hovered: false,
            controls: OverlayState {
                phase: OverlayPhase::Listening,
                show_phonemes: false,
                appendix_available: true,
                has_appendix: true,
                ..Default::default()
            },
        },
        scale,
    );
    ensure!(frame.appendix_rect.width > 0, "Appendix action missing");
    let mut image = ColorImage::filled(
        [frame.width as usize, frame.height as usize],
        Color32::TRANSPARENT,
    );
    for (pixel, p) in image.pixels.iter_mut().zip(frame.bgra.as_chunks::<4>().0) {
        *pixel = Color32::from_rgba_premultiplied(p[2], p[1], p[0], p[3]);
    }
    Ok(image)
}

pub(crate) fn screenshots(root: &Path) -> Result<Vec<Capture>> {
    let mut files = Vec::new();
    for (scale, size) in [(1.0, [1200, 745]), (1.5, [1065, 825])] {
        let mut v = Viewport::fixture();
        // The bundled fallback lacks several IPA glyphs. The semantic Live check
        // exercises IPA independently, screenshots show the words-only toggle.
        v.live.transcript.show_phonemes = false;
        let mut browser = history(false);
        let mut controls = ControlBarState::default();
        let mut rail = NavRailState::default();
        for (label, mut page) in [
            ("live", PageKind::Live),
            ("appendix", PageKind::Live),
            ("history", PageKind::History),
            ("session", PageKind::History),
        ] {
            if label == "session" {
                browser = history(true);
            }
            if label == "appendix" {
                let mut data = v.studio.lock().map_err(|_poisoned| eyre!("Fixture lock"))?;
                let doc = &mut data.documents[0];
                doc.appendix.text = NOTE.into();
                v.live.appendix.visible = true;
            }
            let image = render(size, scale, |ui| {
                let strip = nav_rail::reserve_rail_strip(ui, page);
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::new()
                            .fill(StudioTheme::PANEL)
                            .inner_margin(egui::Margin::symmetric(14, 10)),
                    )
                    .show(ui, |ui| {
                        if page == PageKind::History {
                            browser.show(ui, &mut controls, None);
                        } else {
                            let _ = live::show(
                                ui,
                                &mut v.live,
                                &v.studio,
                                &v.diagnostics,
                                v.settings.mode,
                                v.settings.listen_only_in_overlay,
                                false,
                                false,
                            );
                        }
                    });
                nav_rail::show_drawer(ui, strip, &mut page, &mut rail);
            })?;
            files.push(save(root, label, scale, &image)?);
        }
        let data = v.studio.lock().map_err(|_poisoned| eyre!("Fixture lock"))?;
        ensure!(
            !data.dot_batches.is_armed() && data.dot_batches.unsent_batches() == 0,
            "Sharing changed"
        );
        let document = data.active_document().appendix.id;
        drop(data);
        let editor_size = if scale > 1.0 { [630, 345] } else { [510, 220] };
        let editor = render(editor_size, scale, |ui| {
            v.live.appendix.popup_body(ui, &v.studio, document);
        })?;
        files.push(save(root, "editor", scale, &editor)?);
        files.push(save(root, "dictation", scale, &overlay(scale)?)?);
    }
    Ok(files)
}
