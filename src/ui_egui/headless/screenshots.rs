//! Synthetic layouts only. No attachment to an open Studio, host clipboard or GPU.
use super::PreviewTheme;
use super::Viewport;
use super::WORDS;
use super::raster::SoftwarePainter;
use crate::cli::window::capture::write_png_atomic_no_clobber;
use crate::composition::compose;
use crate::history::Entry;
use crate::history::Preview;
use crate::transcript::TranscriptTextMode;
use crate::ui_egui::control_bar;
use crate::ui_egui::control_bar_state::ControlBarState;
use crate::ui_egui::hotkeys::HotkeyAction;
use crate::ui_egui::hotkeys::HotkeyBinding;
use crate::ui_egui::hotkeys::HotkeyChord;
use crate::ui_egui::hotkeys::HotkeyKey;
use crate::ui_egui::hotkeys::OverlayPhase;
use crate::ui_egui::hotkeys::OverlayState;
use crate::ui_egui::hotkeys::RegistrationStatus;
use crate::ui_egui::nav::NavRailState;
use crate::ui_egui::nav::PageKind;
use crate::ui_egui::nav::nav_rail;
use crate::ui_egui::overlay::canvas::OverlayFrameInput;
use crate::ui_egui::overlay::canvas::OverlayRenderer;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::speech_picker::SpeechPicker;
use crate::ui_egui::theme::StudioTheme;
use crate::ui_egui::views::event_log;
use crate::ui_egui::views::history::HistoryView;
use crate::ui_egui::views::hotkeys;
use crate::ui_egui::views::live;
use crate::ui_egui::views::recordings;
use crate::ui_egui::views::recovery_panel::RecoveryPanel;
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
use std::time::SystemTime;
use teamy_tracing::capture::LogBuffer;
use teamy_tracing::capture::LogLevel;
use teamy_tracing::capture::LogRecord;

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
fn render(
    size: [u16; 2],
    scale: f32,
    preview: PreviewTheme,
    mut paint: impl FnMut(&mut Ui),
) -> Result<(ColorImage, Context)> {
    let ctx = Context::default();
    StudioTheme::apply_visuals(&ctx);
    ctx.options_mut(|options| options.sync_window_theme = false);
    preview.preference().activate(&ctx);
    let colors = StudioTheme::for_theme(preview.expected());
    let mut raster = SoftwarePainter::with_clear_color(colors.panel.to_normalized_gamma_f32());
    let rect = Rect::from_min_size(
        egui::Pos2::ZERO,
        vec2(f32::from(size[0]), f32::from(size[1])) / scale,
    );
    for frame in 0..4 {
        let mut input = RawInput {
            screen_rect: Some(rect),
            system_theme: Some(preview.system()),
            time: Some(f64::from(frame) / 60.),
            ..Default::default()
        };
        let info = input.viewports.entry(ViewportId::ROOT).or_default();
        info.native_pixels_per_point = Some(scale);
        info.inner_rect = Some(rect);
        info.outer_rect = Some(rect);
        info.focused = Some(true);
        let mut output = ctx.run_ui(input, |ui| paint(ui));
        ensure!(
            ctx.theme() == preview.expected()
                && ctx.global_style().visuals.panel_fill == colors.panel,
            "Virtual OS and effective Studio style disagree with {preview:?}"
        );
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
            return Ok((raster.paint(size, &jobs)?, ctx));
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

fn log_fixture() -> LogBuffer {
    let events = LogBuffer::new();
    for (level, message) in [
        (LogLevel::Info, "Synthetic recording ready"),
        (LogLevel::Warn, "A simulated input is unavailable"),
        (LogLevel::Error, "Example hotkey conflict"),
    ] {
        events.push(LogRecord {
            timestamp: SystemTime::UNIX_EPOCH,
            level,
            target: "fixture".into(),
            message: message.into(),
            fields: Vec::new(),
            spans: Vec::new(),
            file: None,
            line: None,
        });
    }
    events
}

pub(super) fn hotkey_fixture(ui: &mut Ui, state: &mut hotkeys::HotkeysViewState) {
    let binding = |id, action, key| HotkeyBinding {
        id,
        action,
        chord: HotkeyChord {
            ctrl: true,
            shift: false,
            win: false,
            alt: true,
            key,
        },
    };
    let bindings = [
        binding(1, HotkeyAction::ToggleDictationOverlay, HotkeyKey::F9),
        binding(2, HotkeyAction::CopyNewDocAndPaste, HotkeyKey::F10),
        binding(3, HotkeyAction::ToggleDictationOverlay, HotkeyKey::F11),
    ];
    let _ = hotkeys::show_editor(
        ui,
        state,
        &bindings,
        |id| match id {
            1 => RegistrationStatus::Active,
            2 => RegistrationStatus::Failed("Example conflict".into()),
            _ => RegistrationStatus::Paused,
        },
        None,
    );
}

fn overlay(scale: f32, colors: &'static StudioTheme, listening: bool) -> Result<ColorImage> {
    let mut renderer = OverlayRenderer::synthetic()?;
    let frame = renderer.render(
        &OverlayFrameInput {
            phase: OverlayPhase::Listening,
            hotkey_label: "F23".into(),
            colors,
            accent_color: colors.overlay_accent(None),
            is_live: listening,
            speech_active: false,
            vad_probability: None,
            waveform_bins: Vec::new(),
            transcript: if listening {
                crate::composition::overlay_preview(WORDS.into(), NOTE)
            } else {
                String::new()
            },
            now: Instant::now(),
            close_hovered: false,
            controls: OverlayState {
                phase: OverlayPhase::Listening,
                text_mode: TranscriptTextMode::Words,
                appendix_available: true,
                has_appendix: listening,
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

fn prepare_scene(v: &mut Viewport, browser: &mut HistoryView, label: &str) -> Result<()> {
    if label == "session" {
        *browser = history(true);
    }
    {
        let mut data = v.studio.lock().map_err(|_poisoned| eyre!("Fixture lock"))?;
        if label == "models" {
            data.apply(crate::live_microphone::LiveTelemetryEvent::SessionStopped);
        } else if label == "draft" {
            data.word_engine = crate::speech::SpeechEngine::Tinyasr;
            data.session = SessionStatus::Live;
            data.apply(crate::live_microphone::LiveTelemetryEvent::WordPreview {
                source: crate::capture::LiveAudioSource::Microphone,
                text: "Checking the afternoon train".into(),
            });
        } else if label == "live" {
            data.word_engine = v.diagnostics.word_engine;
            data.apply(crate::live_microphone::LiveTelemetryEvent::SessionStopped);
        }
    }
    if label == "appendix" {
        let mut data = v.studio.lock().map_err(|_poisoned| eyre!("Fixture lock"))?;
        let doc = &mut data.documents[0];
        let fixture_at = chrono::DateTime::parse_from_rfc3339("2026-12-23T12:00:05Z")
            .map_or(chrono::DateTime::<chrono::Utc>::UNIX_EPOCH, |dt| {
                dt.with_timezone(&chrono::Utc)
            });
        doc.appendix.set_fixture_text(NOTE, fixture_at);
        v.live.appendix.visible = true;
    }

    Ok(())
}

fn preview_settings(ui: &mut Ui, v: &mut Viewport) {
    control_bar::settings_frame(ui).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        // A running session disables Chunk, but never the theme picker.
        control_bar::show_session_settings_row(ui, &mut v.settings, true);
        #[cfg(feature = "dot")]
        {
            ui.separator();
            let _ = v.dot.arm_checkbox(ui);
        }
    });
}

fn save_overlays(
    files: &mut Vec<Capture>,
    root: &Path,
    colors: &'static StudioTheme,
    overlay_scales: &[f32],
) -> Result<()> {
    for &dpi_scale in overlay_scales {
        for (name, listening) in [("dictation", true), ("dictation-starting", false)] {
            files.push(save(
                root,
                name,
                dpi_scale,
                &overlay(dpi_scale, colors, listening)?,
            )?);
        }
    }
    Ok(())
}

pub(crate) fn screenshots(root: &Path, preview: PreviewTheme) -> Result<Vec<Capture>> {
    let mut files = Vec::new();
    // The layered overlay also needs a half-pixel margin and rounded bitmap height at 125%.
    for (scale, size, overlay_scales) in [
        (1.0, [1200, 745], &[1.0, 1.25][..]),
        (1.5, [1065, 825], &[1.5][..]),
    ] {
        let mut v = Viewport::fixture();
        v.settings.theme = preview.preference();
        let mut hotkeys = hotkeys::HotkeysViewState::default();
        let mut events = event_log::EventLogViewState::default();
        let buffer = log_fixture();
        // The bundled fallback lacks several IPA glyphs. The semantic Live check
        // exercises IPA independently, screenshots show the words-only mode.
        v.live.transcript.text_mode = TranscriptTextMode::Words;
        let mut browser = history(false);
        let mut controls = ControlBarState::default();
        let mut picker = SpeechPicker::fixture();
        let mut rail = NavRailState::default();
        for (label, mut page) in [
            ("hotkeys", PageKind::Hotkeys),
            ("event-log", PageKind::EventLog),
            ("settings", PageKind::Live),
            ("models", PageKind::Live),
            ("draft", PageKind::Live),
            ("live", PageKind::Live),
            ("appendix", PageKind::Live),
            ("history", PageKind::History),
            ("prune", PageKind::Recordings),
            ("recovery", PageKind::Recordings),
            ("session", PageKind::History),
        ] {
            if label == "draft" && !cfg!(feature = "tinyasr-cpu") {
                continue;
            }
            prepare_scene(&mut v, &mut browser, label)?;
            let (image, _) = render(size, scale, preview, |ui| {
                if label == "models" {
                    control_bar::settings_frame(ui).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        picker.preview(ui);
                    });
                }
                if label == "settings" {
                    preview_settings(ui, &mut v);
                }
                let strip = nav_rail::reserve_rail_strip(ui, page);
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::new()
                            .fill(ui.visuals().panel_fill)
                            .inner_margin(egui::Margin::symmetric(14, 10)),
                    )
                    .show(ui, |ui| {
                        if page == PageKind::Hotkeys {
                            hotkey_fixture(ui, &mut hotkeys);
                        } else if page == PageKind::EventLog {
                            event_log::show(ui, &mut events, &buffer);
                        } else if page == PageKind::Recordings {
                            if label == "recovery" {
                                RecoveryPanel::fixture(ui);
                            } else {
                                recordings::prune_fixture(ui);
                            }
                        } else if page == PageKind::History {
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
        ensure!(data.sharing_status() == (false, 0), "Sharing changed");
        let document = data.active_document().appendix.id;
        drop(data);
        let editor_size = if scale > 1.0 { [630, 345] } else { [510, 220] };
        let (editor, ctx) = render(editor_size, scale, preview, |ui| {
            v.live.appendix.popup_body(ui, &v.studio, document);
        })?;
        files.push(save(root, "editor", scale, &editor)?);
        let colors = StudioTheme::for_overlay(&ctx, None);
        save_overlays(&mut files, root, colors, overlay_scales)?;
    }
    Ok(files)
}
