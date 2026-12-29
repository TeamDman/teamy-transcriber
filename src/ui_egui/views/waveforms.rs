//! Live waveform, level meters, VAD overlay, and captured-window queue.

use super::fixed_slot;
use super::format_dbfs;
use super::format_vad_compact;
use super::pill;
use super::playback_controls;
use super::slot_ltr;
use crate::ui_egui::audio_player::AudioPlayer;
use crate::ui_egui::session::AudioWindowEntry;
use crate::ui_egui::session::AudioWindowStatus;
use crate::ui_egui::session::DeviceInfo;
use crate::ui_egui::session::LEVEL_HISTORY_SECS;
use crate::ui_egui::session::LevelSample;
use crate::ui_egui::session::QueueStatus;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::session::StudioData;
use crate::ui_egui::session::TimelineKind;
use crate::ui_egui::session::WaveformBin;
use crate::ui_egui::theme::StudioTheme;
use crate::ui_egui::waveform::WaveformEnvelopePoint;
use crate::ui_egui::waveform::WaveformViewport;
use chrono::DateTime;
use chrono::Utc;
use eframe::egui::Align;
use eframe::egui::Align2;
use eframe::egui::Color32;
use eframe::egui::FontId;
use eframe::egui::Layout;
use eframe::egui::Mesh;
use eframe::egui::Painter;
use eframe::egui::Pos2;
use eframe::egui::ProgressBar;
use eframe::egui::Rect;
use eframe::egui::RichText;
use eframe::egui::Sense;
use eframe::egui::Shape;
use eframe::egui::Stroke;
use eframe::egui::Ui;
use egui_extras::Column;
use egui_extras::TableBuilder;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

/// Maximum gap between adjacent VAD points before splitting the polyline.
const VAD_GAP_SPLIT_THRESHOLD: Duration = Duration::from_millis(300);

/// Fixed width for the VAD readout slot in the waveforms telemetry row.
pub const WAVEFORMS_VAD_SLOT_WIDTH: f32 = 104.0;
const WAVEFORMS_SILENT_SLOT_WIDTH: f32 = 148.0;

/// Visual options for the shared waveform canvas across `Live` and `Waveforms`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WaveformCanvasOptions<'a> {
    pub is_live: bool,
    pub show_vad: bool,
    pub height: f32,
    pub show_corner_labels: bool,
    pub empty_hint: Option<&'a str>,
}

/// State owned by the Audio & Waveforms view.
#[derive(Debug)]
pub struct WaveformsViewState {
    pub show_vad: bool,
}

impl Default for WaveformsViewState {
    fn default() -> Self {
        Self { show_vad: true }
    }
}

/// Render the live waveform and queue view.
///
/// # Panics
///
/// Panics only if a previous holder panicked while mutating studio state.
pub fn show(
    ui: &mut Ui,
    state: &mut WaveformsViewState,
    studio: &Arc<Mutex<StudioData>>,
    player: &mut AudioPlayer,
) {
    let snapshot = {
        let data = studio.lock().expect("studio data lock poisoned");
        WaveformSnapshot {
            session: data.session,
            device: data.device.clone(),
            levels: data.levels.iter().cloned().collect(),
            waveform_bins: data.waveform_bins.iter().copied().collect(),
            queue: data.queue,
            vad_probability: data.vad_probability,
            speech_active: data.speech_active,
            silent_secs: data.silent_secs,
            windows: data
                .timeline
                .iter()
                .filter_map(|entry| match &entry.kind {
                    TimelineKind::AudioWindow(window) => Some((entry.at, window.clone())),
                    _ => None,
                })
                .collect(),
        }
    };
    show_device_line(ui, &snapshot, state);
    ui.add_space(4.0);
    queue_summary_row(ui, snapshot.queue, snapshot.silent_secs);
    ui.add_space(6.0);
    show_waveform(ui, &snapshot, state.show_vad);
    ui.add_space(4.0);
    show_level_meters(ui, &snapshot);
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);
    ui.strong("Captured audio windows");
    show_window_table(ui, &snapshot.windows, player);
}

struct WaveformSnapshot {
    session: SessionStatus,
    device: Option<DeviceInfo>,
    levels: Vec<LevelSample>,
    waveform_bins: Vec<WaveformBin>,
    queue: QueueStatus,
    vad_probability: Option<f32>,
    speech_active: bool,
    silent_secs: f32,
    windows: Vec<(DateTime<Utc>, AudioWindowEntry)>,
}

fn show_device_line(ui: &mut Ui, snapshot: &WaveformSnapshot, state: &mut WaveformsViewState) {
    let colors = StudioTheme::for_ui(ui);
    ui.horizontal_wrapped(|ui| {
        if let Some(device) = &snapshot.device {
            ui.label(
                RichText::new(format!(
                    "{} · {} Hz · {} ch · {}",
                    device.name, device.sample_rate_hz, device.channels, device.format_label
                ))
                .small()
                .color(colors.muted),
            );
        } else {
            ui.label(
                RichText::new("No device connected")
                    .small()
                    .color(colors.muted),
            );
        }
        ui.separator();
        ui.checkbox(&mut state.show_vad, "VAD overlay");
    });
}

fn show_waveform(ui: &mut Ui, snapshot: &WaveformSnapshot, show_vad: bool) {
    paint_waveform_canvas(
        ui,
        &snapshot.waveform_bins,
        &snapshot.levels,
        WaveformCanvasOptions {
            is_live: snapshot.session == SessionStatus::Live,
            show_vad,
            height: 170.0,
            show_corner_labels: true,
            empty_hint: Some("Waiting for audio..."),
        },
    );
}

/// Shared peak-waveform and Silero VAD canvas used by both `Live` and `Waveforms`.
pub(crate) fn paint_waveform_canvas(
    ui: &mut Ui,
    bins: &[WaveformBin],
    levels: &[LevelSample],
    options: WaveformCanvasOptions<'_>,
) {
    let colors = StudioTheme::for_ui(ui);
    let width = ui.available_width().max(120.0);
    let (response, painter) =
        ui.allocate_painter(eframe::egui::vec2(width, options.height), Sense::hover());
    painter.rect_filled(response.rect, 4.0, colors.bg);
    paint_waveform(
        &painter,
        response.rect,
        bins,
        levels,
        options,
        Instant::now(),
    );
}

fn show_level_meters(ui: &mut Ui, snapshot: &WaveformSnapshot) {
    let colors = StudioTheme::for_ui(ui);
    ui.horizontal_wrapped(|ui| {
        let latest = snapshot.levels.last();
        let peak = latest.map_or(-96.0, |sample| sample.peak_dbfs);
        let rms = latest.map_or(-96.0, |sample| sample.rms_dbfs);
        ui.add(
            ProgressBar::new(dbfs_fraction(peak))
                .desired_width(180.0)
                .fill(colors.level_color(peak))
                .text(RichText::new(format_dbfs("Peak", peak)).monospace().small()),
        );
        ui.add(
            ProgressBar::new(dbfs_fraction(rms))
                .desired_width(180.0)
                .fill(colors.accent)
                .text(RichText::new(format_dbfs("RMS", rms)).monospace().small()),
        );
        fixed_slot(ui, WAVEFORMS_VAD_SLOT_WIDTH, 20.0, slot_ltr(), |ui| {
            let vad_text = format_vad_compact(snapshot.speech_active, snapshot.vad_probability);
            ui.label(RichText::new(vad_text).monospace().small().strong().color(
                probability_color(colors, snapshot.vad_probability.unwrap_or(0.0)),
            ));
        });
        fixed_slot(ui, WAVEFORMS_SILENT_SLOT_WIDTH, 20.0, slot_ltr(), |ui| {
            if snapshot.silent_secs >= 3.0 {
                ui.label(
                    RichText::new(format!("Mic silent {:4.1}s", snapshot.silent_secs))
                        .monospace()
                        .small()
                        .strong()
                        .color(colors.danger),
                );
            }
        });
    });
}

fn show_window_table(
    ui: &mut Ui,
    windows: &[(DateTime<Utc>, AudioWindowEntry)],
    player: &mut AudioPlayer,
) {
    let colors = StudioTheme::for_ui(ui);
    if windows.is_empty() {
        ui.label(
            RichText::new("No saved windows yet. Start a session to capture audio.")
                .color(colors.muted),
        );
        return;
    }
    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::initial(92.0).at_least(68.0).clip(true))
        .column(Column::initial(64.0).at_least(48.0).clip(true))
        .column(Column::initial(74.0).at_least(54.0).clip(true))
        .column(Column::initial(64.0).at_least(48.0).clip(true))
        .column(Column::initial(98.0).at_least(68.0).clip(true))
        .column(Column::remainder().at_least(120.0).clip(true))
        .column(Column::initial(156.0).at_least(96.0).clip(true))
        .header(20.0, |mut header| {
            for label in [
                "Time", "Source", "Duration", "Peak", "Status", "Snippet", "Audio",
            ] {
                header.col(|ui| {
                    ui.strong(RichText::new(label).small());
                });
            }
        })
        .body(|body| {
            body.rows(24.0, windows.len(), |mut row| {
                let Some((at, window)) = windows.get(row.index()) else {
                    return;
                };
                row.col(|ui| {
                    ui.monospace(
                        RichText::new(at.format("%H:%M:%S").to_string())
                            .small()
                            .color(colors.muted),
                    );
                });
                row.col(|ui| {
                    ui.label(RichText::new(window.source.label()).small());
                });
                row.col(|ui| {
                    ui.monospace(format!("{:5.2}s", window.duration_secs));
                });
                row.col(|ui| {
                    ui.monospace(format!("{:5.1}", window.peak_dbfs));
                });
                row.col(|ui| show_window_status(ui, &window.status));
                row.col(|ui| {
                    ui.label(
                        RichText::new(if window.snippet.is_empty() {
                            "…"
                        } else {
                            &window.snippet
                        })
                        .small(),
                    );
                });
                row.col(|ui| {
                    playback_controls(ui, player, window.wav_path.as_deref());
                });
            });
        });
}

fn show_window_status(ui: &mut Ui, status: &AudioWindowStatus) {
    let colors = StudioTheme::for_ui(ui);
    match status {
        AudioWindowStatus::Queued => {
            pill(ui, "Queued", colors.warning);
        }
        AudioWindowStatus::Transcribing => {
            pill(ui, "Transcribing", colors.accent);
        }
        AudioWindowStatus::Done => {
            ui.label(RichText::new("Done").small().color(colors.muted));
        }
        AudioWindowStatus::Failed(error) => {
            pill(ui, "Failed", colors.danger).on_hover_text(error);
        }
    }
}

fn queue_summary_row(ui: &mut Ui, queue: QueueStatus, silent_secs: f32) {
    let colors = StudioTheme::for_ui(ui);
    let backlog_color = if queue.draining {
        colors.warning
    } else if queue.unprocessed_audio_secs >= 5.0 || queue.queued_windows >= 3 {
        colors.danger
    } else if queue.unprocessed_audio_secs > 0.0 || queue.queued_windows > 0 {
        colors.warning
    } else {
        colors.muted
    };
    ui.horizontal_wrapped(|ui| {
        fixed_slot(ui, 152.0, 20.0, slot_ltr(), |ui| {
            ui.label(
                RichText::new(format!("Unprocessed {:5.2}s", queue.unprocessed_audio_secs))
                    .monospace()
                    .small()
                    .color(backlog_color),
            );
        });
        fixed_slot(ui, 112.0, 20.0, slot_ltr(), |ui| {
            ui.label(
                RichText::new(format!("Queued {:>3}", queue.queued_windows))
                    .monospace()
                    .small()
                    .color(backlog_color),
            );
        });
        fixed_slot(ui, 148.0, 20.0, slot_ltr(), |ui| {
            ui.label(
                RichText::new(format!("Capture lag {:5.2}s", queue.queued_capture_secs))
                    .monospace()
                    .small()
                    .color(colors.muted),
            );
        });
        fixed_slot(ui, 140.0, 20.0, slot_ltr(), |ui| {
            if queue.draining {
                ui.label(
                    RichText::new(format!("Draining ({:>3} left)", queue.remaining_windows))
                        .monospace()
                        .small()
                        .strong()
                        .color(colors.warning),
                );
            } else if silent_secs >= 3.0 {
                ui.label(
                    RichText::new(format!("Mic silent {silent_secs:4.1}s"))
                        .monospace()
                        .small()
                        .strong()
                        .color(colors.danger),
                );
            }
        });
    });
}

fn dbfs_fraction(dbfs: f32) -> f32 {
    ((dbfs + 60.0) / 60.0).clamp(0.0, 1.0)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "LEVEL_HISTORY_SECS is 15 which fits exactly in f32"
)]
const WAVEFORM_WINDOW_SECS: f32 = LEVEL_HISTORY_SECS as f32;

fn paint_waveform(
    painter: &Painter,
    rect: Rect,
    bins: &[WaveformBin],
    levels: &[LevelSample],
    options: WaveformCanvasOptions<'_>,
    now: Instant,
) {
    let colors = StudioTheme::for_theme(painter.ctx().theme());
    let center = rect.center().y;
    let half = rect.height() * 0.42;
    painter.line_segment(
        [
            Pos2::new(rect.left(), center),
            Pos2::new(rect.right(), center),
        ],
        Stroke::new(1.0, colors.border),
    );
    if let Some(viewport) = WaveformViewport::from_clock(
        rect.left(),
        rect.width(),
        WAVEFORM_WINDOW_SECS,
        bins,
        levels.last().map(|sample| sample.monotonic_at),
        options.is_live,
        now,
    ) {
        let clipped = painter.with_clip_rect(rect);
        let runs = viewport.envelope_runs(bins, 40.0);
        let fill_color = colors.wave.gamma_multiply(0.30);
        let outline_stroke = Stroke::new(1.25, colors.wave);

        for run in runs {
            if run.len() == 1 {
                let WaveformEnvelopePoint { x, peak } = run[0];
                let amp = (peak * half).clamp(0.0, half);
                clipped.line_segment(
                    [Pos2::new(x, center - amp), Pos2::new(x, center + amp)],
                    Stroke::new(1.5, colors.wave),
                );
                continue;
            }
            let mut mesh = Mesh::default();
            let mut top_points = Vec::with_capacity(run.len());
            let mut bottom_points = Vec::with_capacity(run.len());
            for &WaveformEnvelopePoint { x, peak } in &run {
                let amp = (peak * half).clamp(0.0, half);
                let top = Pos2::new(x, center - amp);
                let bottom = Pos2::new(x, center + amp);
                top_points.push(top);
                bottom_points.push(bottom);
                mesh.colored_vertex(top, fill_color);
                mesh.colored_vertex(bottom, fill_color);
            }
            for segment in 0..run.len().saturating_sub(1) {
                let Ok(base) = u32::try_from(segment * 2) else {
                    break;
                };
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base + 1, base + 3, base + 2);
            }
            clipped.add(Shape::mesh(mesh));
            clipped.add(Shape::line(top_points, outline_stroke));
            clipped.add(Shape::line(bottom_points, outline_stroke));
        }
        paint_vad(&clipped, rect, levels, viewport, options.show_vad);
    }
    if bins.is_empty() && levels.is_empty() {
        if let Some(hint) = options.empty_hint {
            painter.text(
                rect.left_top() + eframe::egui::vec2(8.0, 6.0),
                Align2::LEFT_TOP,
                hint,
                FontId::proportional(11.0),
                colors.muted,
            );
        }
    } else if options.show_corner_labels {
        painter.text(
            rect.left_top() + eframe::egui::vec2(8.0, 6.0),
            Align2::LEFT_TOP,
            "Last 15 s",
            FontId::proportional(11.0),
            colors.muted,
        );
    }
    if options.show_corner_labels && options.show_vad {
        painter.text(
            rect.right_top() + eframe::egui::vec2(-8.0, 6.0),
            Align2::RIGHT_TOP,
            "Silero VAD",
            FontId::proportional(11.0),
            colors.speech,
        );
    }
}

fn paint_vad(
    painter: &Painter,
    rect: Rect,
    levels: &[LevelSample],
    viewport: WaveformViewport,
    show_vad: bool,
) {
    let colors = StudioTheme::for_theme(painter.ctx().theme());
    if !show_vad || levels.len() < 2 {
        return;
    }
    let margin_px = 40.0;
    let min_x = rect.left() - margin_px;
    let max_x = rect.right() + margin_px;
    let mut run: Vec<Pos2> = Vec::new();
    let mut prev_at: Option<Instant> = None;

    for sample in levels {
        let Some(probability) = sample.vad_probability else {
            if run.len() > 1 {
                painter.add(Shape::line(
                    std::mem::take(&mut run),
                    Stroke::new(1.5, colors.speech),
                ));
            } else {
                run.clear();
            }
            prev_at = None;
            continue;
        };
        let x = viewport.time_to_x(sample.monotonic_at);
        if x < min_x || x > max_x {
            if run.len() > 1 {
                painter.add(Shape::line(
                    std::mem::take(&mut run),
                    Stroke::new(1.5, colors.speech),
                ));
            } else {
                run.clear();
            }
            prev_at = None;
            continue;
        }
        let has_gap = prev_at.is_some_and(|prev| {
            sample
                .monotonic_at
                .checked_duration_since(prev)
                .is_none_or(|gap| gap > VAD_GAP_SPLIT_THRESHOLD)
        });
        if has_gap {
            if run.len() > 1 {
                painter.add(Shape::line(
                    std::mem::take(&mut run),
                    Stroke::new(1.5, colors.speech),
                ));
            } else {
                run.clear();
            }
        }
        let y = rect.bottom() - probability.clamp(0.0, 1.0) * rect.height();
        run.push(Pos2::new(x, y));
        prev_at = Some(sample.monotonic_at);
    }
    if run.len() > 1 {
        painter.add(Shape::line(run, Stroke::new(1.5, colors.speech)));
    }
}

/// Color used by the VAD badge for a probability.
#[must_use]
pub fn probability_color(colors: &StudioTheme, probability: f32) -> Color32 {
    if probability >= 0.8 {
        colors.speech
    } else if probability >= 0.5 {
        colors.accent
    } else {
        colors.muted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_fraction_covers_the_display_range() {
        assert_eq!(dbfs_fraction(-96.0), 0.0);
        assert_eq!(dbfs_fraction(0.0), 1.0);
        assert!((dbfs_fraction(-30.0) - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn probability_colors_escalate() {
        let colors = &StudioTheme::DARK;
        assert_eq!(probability_color(colors, 0.1), colors.muted);
        assert_eq!(probability_color(colors, 0.6), colors.accent);
        assert_eq!(probability_color(colors, 0.9), colors.speech);
    }
}
