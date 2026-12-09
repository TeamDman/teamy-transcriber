//! Live waveform, level meters, VAD overlay, and captured-window queue.

use super::fixed_slot;
use super::format_dbfs;
use super::format_vad_compact;
use super::pill;
use super::playback_controls;
use super::slot_ltr;
use crate::live_microphone::telemetry::WAVEFORM_BIN_DURATION;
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

/// Small display lag absorbs telemetry batching and OS wakeup jitter so the
/// right edge of the rolling waveform never stalls waiting for a packet.
const WAVEFORM_DISPLAY_LAG: Duration = Duration::from_millis(35);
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
    ui.horizontal_wrapped(|ui| {
        if let Some(device) = &snapshot.device {
            ui.label(
                RichText::new(format!(
                    "{} · {} Hz · {} ch · {}",
                    device.name, device.sample_rate_hz, device.channels, device.format_label
                ))
                .small()
                .color(StudioTheme::MUTED),
            );
        } else {
            ui.label(
                RichText::new("No device connected")
                    .small()
                    .color(StudioTheme::MUTED),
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
    let width = ui.available_width().max(120.0);
    let (response, painter) =
        ui.allocate_painter(eframe::egui::vec2(width, options.height), Sense::hover());
    painter.rect_filled(response.rect, 4.0, StudioTheme::BG);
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
    ui.horizontal_wrapped(|ui| {
        let latest = snapshot.levels.last();
        let peak = latest.map_or(-96.0, |sample| sample.peak_dbfs);
        let rms = latest.map_or(-96.0, |sample| sample.rms_dbfs);
        ui.add(
            ProgressBar::new(dbfs_fraction(peak))
                .desired_width(180.0)
                .fill(StudioTheme::level_color(peak))
                .text(RichText::new(format_dbfs("Peak", peak)).monospace().small()),
        );
        ui.add(
            ProgressBar::new(dbfs_fraction(rms))
                .desired_width(180.0)
                .fill(StudioTheme::ACCENT)
                .text(RichText::new(format_dbfs("RMS", rms)).monospace().small()),
        );
        fixed_slot(ui, WAVEFORMS_VAD_SLOT_WIDTH, 20.0, slot_ltr(), |ui| {
            let vad_text = format_vad_compact(snapshot.speech_active, snapshot.vad_probability);
            ui.label(
                RichText::new(vad_text)
                    .monospace()
                    .small()
                    .strong()
                    .color(probability_color(snapshot.vad_probability.unwrap_or(0.0))),
            );
        });
        fixed_slot(ui, WAVEFORMS_SILENT_SLOT_WIDTH, 20.0, slot_ltr(), |ui| {
            if snapshot.silent_secs >= 3.0 {
                ui.label(
                    RichText::new(format!("Mic silent {:4.1}s", snapshot.silent_secs))
                        .monospace()
                        .small()
                        .strong()
                        .color(StudioTheme::DANGER),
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
    if windows.is_empty() {
        ui.label(
            RichText::new("No saved windows yet. Start a session to capture audio.")
                .color(StudioTheme::MUTED),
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
                            .color(StudioTheme::MUTED),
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
    match status {
        AudioWindowStatus::Queued => {
            pill(ui, "Queued", StudioTheme::WARNING);
        }
        AudioWindowStatus::Transcribing => {
            pill(ui, "Transcribing", StudioTheme::ACCENT);
        }
        AudioWindowStatus::Done => {
            ui.label(RichText::new("Done").small().color(StudioTheme::MUTED));
        }
        AudioWindowStatus::Failed(error) => {
            pill(ui, "Failed", StudioTheme::DANGER).on_hover_text(error);
        }
    }
}

fn queue_summary_row(ui: &mut Ui, queue: QueueStatus, silent_secs: f32) {
    let backlog_color = if queue.draining {
        StudioTheme::WARNING
    } else if queue.unprocessed_audio_secs >= 5.0 || queue.queued_windows >= 3 {
        StudioTheme::DANGER
    } else if queue.unprocessed_audio_secs > 0.0 || queue.queued_windows > 0 {
        StudioTheme::WARNING
    } else {
        StudioTheme::MUTED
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
                    .color(StudioTheme::MUTED),
            );
        });
        fixed_slot(ui, 140.0, 20.0, slot_ltr(), |ui| {
            if queue.draining {
                ui.label(
                    RichText::new(format!("Draining ({:>3} left)", queue.remaining_windows))
                        .monospace()
                        .small()
                        .strong()
                        .color(StudioTheme::WARNING),
                );
            } else if silent_secs >= 3.0 {
                ui.label(
                    RichText::new(format!("Mic silent {silent_secs:4.1}s"))
                        .monospace()
                        .small()
                        .strong()
                        .color(StudioTheme::DANGER),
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

fn waveform_display_now(
    bins: &[WaveformBin],
    levels: &[LevelSample],
    is_live: bool,
    now: Instant,
) -> Option<Instant> {
    if is_live {
        Some(now.checked_sub(WAVEFORM_DISPLAY_LAG).unwrap_or(now))
    } else {
        bins.last()
            .map(|bin| bin.at)
            .or_else(|| levels.last().map(|sample| sample.monotonic_at))
    }
}

fn time_to_x(at: Instant, display_now: Instant, rect: Rect) -> f32 {
    let px_per_sec = rect.width() / WAVEFORM_WINDOW_SECS;
    if display_now >= at {
        let age_secs = display_now.duration_since(at).as_secs_f32();
        rect.right() - age_secs * px_per_sec
    } else {
        let lead_secs = at.duration_since(display_now).as_secs_f32();
        rect.right() + lead_secs * px_per_sec
    }
}

/// Choose a power-of-two bin stride based solely on canvas width so world-time
/// grouping (`bin.id / stride`) stays invariant across frames (zero shimmer).
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "positive clamped bin stride always fits in 1..=64 u64"
)]
fn stable_bin_stride(canvas_width: f32) -> u64 {
    let bins_in_window = WAVEFORM_WINDOW_SECS / WAVEFORM_BIN_DURATION.as_secs_f32();
    let target = ((bins_in_window / canvas_width.max(1.0)) * 1.5)
        .round()
        .clamp(1.0, 64.0) as u64;
    target.next_power_of_two().min(64)
}

struct GroupedBin {
    group_id: u64,
    center_at: Instant,
    peak: f32,
}

fn build_envelope_runs(
    bins: &[WaveformBin],
    display_now: Instant,
    rect: Rect,
    stride: u64,
) -> Vec<Vec<(f32, f32)>> {
    if bins.is_empty() {
        return Vec::new();
    }
    let stride = stride.max(1);
    let half_group_offset = WAVEFORM_BIN_DURATION
        .saturating_mul(u32::try_from(stride.saturating_sub(1)).unwrap_or(0))
        / 2;
    let margin_px = 40.0;
    let min_x = rect.left() - margin_px;
    let max_x = rect.right() + margin_px;
    let gap_threshold = WAVEFORM_BIN_DURATION
        .saturating_mul(u32::try_from(stride).unwrap_or(1))
        .saturating_mul(4);

    let mut grouped: Vec<GroupedBin> = Vec::new();
    for &bin in bins {
        let group_id = bin.id / stride;
        let offset_in_group = u32::try_from(bin.id % stride).unwrap_or(0);
        let group_start = bin
            .at
            .checked_sub(WAVEFORM_BIN_DURATION.saturating_mul(offset_in_group))
            .unwrap_or(bin.at);
        let center_at = group_start + half_group_offset;
        if let Some(last) = grouped.last_mut()
            && last.group_id == group_id
            && center_at
                .checked_duration_since(last.center_at)
                .is_none_or(|gap| gap <= gap_threshold)
        {
            last.peak = last.peak.max(bin.peak.abs());
        } else {
            grouped.push(GroupedBin {
                group_id,
                center_at,
                peak: bin.peak.abs(),
            });
        }
    }

    let mut runs: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut current: Vec<(f32, f32)> = Vec::new();
    let mut prev_at: Option<Instant> = None;

    for item in grouped {
        let x = time_to_x(item.center_at, display_now, rect);
        if x < min_x || x > max_x {
            if !current.is_empty() {
                runs.push(std::mem::take(&mut current));
            }
            prev_at = None;
            continue;
        }
        let has_gap = prev_at.is_some_and(|prev| {
            item.center_at
                .checked_duration_since(prev)
                .is_none_or(|gap| gap > gap_threshold)
        });
        if has_gap && !current.is_empty() {
            runs.push(std::mem::take(&mut current));
        }
        current.push((x, item.peak));
        prev_at = Some(item.center_at);
    }
    if !current.is_empty() {
        runs.push(current);
    }
    runs
}

fn paint_waveform(
    painter: &Painter,
    rect: Rect,
    bins: &[WaveformBin],
    levels: &[LevelSample],
    options: WaveformCanvasOptions<'_>,
    now: Instant,
) {
    let center = rect.center().y;
    let half = rect.height() * 0.42;
    painter.line_segment(
        [
            Pos2::new(rect.left(), center),
            Pos2::new(rect.right(), center),
        ],
        Stroke::new(1.0, StudioTheme::BORDER),
    );
    if let Some(display_now) = waveform_display_now(bins, levels, options.is_live, now) {
        let clipped = painter.with_clip_rect(rect);
        let stride = stable_bin_stride(rect.width());
        let runs = build_envelope_runs(bins, display_now, rect, stride);
        let fill_color = StudioTheme::WAVE.gamma_multiply(0.30);
        let outline_stroke = Stroke::new(1.25, StudioTheme::WAVE);

        for run in runs {
            if run.len() == 1 {
                let (x, peak) = run[0];
                let amp = (peak * half).clamp(0.0, half);
                clipped.line_segment(
                    [Pos2::new(x, center - amp), Pos2::new(x, center + amp)],
                    Stroke::new(1.5, StudioTheme::WAVE),
                );
                continue;
            }
            let mut mesh = Mesh::default();
            let mut top_points = Vec::with_capacity(run.len());
            let mut bottom_points = Vec::with_capacity(run.len());
            for &(x, peak) in &run {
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
        paint_vad(&clipped, rect, levels, display_now, options.show_vad);
    }
    if bins.is_empty() && levels.is_empty() {
        if let Some(hint) = options.empty_hint {
            painter.text(
                rect.left_top() + eframe::egui::vec2(8.0, 6.0),
                Align2::LEFT_TOP,
                hint,
                FontId::proportional(11.0),
                StudioTheme::MUTED,
            );
        }
    } else if options.show_corner_labels {
        painter.text(
            rect.left_top() + eframe::egui::vec2(8.0, 6.0),
            Align2::LEFT_TOP,
            "Last 15 s",
            FontId::proportional(11.0),
            StudioTheme::MUTED,
        );
    }
    if options.show_corner_labels && options.show_vad {
        painter.text(
            rect.right_top() + eframe::egui::vec2(-8.0, 6.0),
            Align2::RIGHT_TOP,
            "Silero VAD",
            FontId::proportional(11.0),
            StudioTheme::SPEECH,
        );
    }
}

fn paint_vad(
    painter: &Painter,
    rect: Rect,
    levels: &[LevelSample],
    display_now: Instant,
    show_vad: bool,
) {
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
                    Stroke::new(1.5, StudioTheme::SPEECH),
                ));
            } else {
                run.clear();
            }
            prev_at = None;
            continue;
        };
        let x = time_to_x(sample.monotonic_at, display_now, rect);
        if x < min_x || x > max_x {
            if run.len() > 1 {
                painter.add(Shape::line(
                    std::mem::take(&mut run),
                    Stroke::new(1.5, StudioTheme::SPEECH),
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
                    Stroke::new(1.5, StudioTheme::SPEECH),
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
        painter.add(Shape::line(run, Stroke::new(1.5, StudioTheme::SPEECH)));
    }
}

/// Color used by the VAD badge for a probability.
#[must_use]
pub fn probability_color(probability: f32) -> Color32 {
    if probability >= 0.8 {
        StudioTheme::SPEECH
    } else if probability >= 0.5 {
        StudioTheme::ACCENT
    } else {
        StudioTheme::MUTED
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
        assert_eq!(probability_color(0.1), StudioTheme::MUTED);
        assert_eq!(probability_color(0.6), StudioTheme::ACCENT);
        assert_eq!(probability_color(0.9), StudioTheme::SPEECH);
    }

    #[test]
    fn time_to_x_advances_smoothly_at_subpixel_intervals_without_jumping() {
        let rect = Rect::from_min_size(Pos2::new(100.0, 0.0), eframe::egui::vec2(1_500.0, 120.0));
        // 1500 px / 15 s = 100 px/s -> 8 ms (125 Hz frame) shifts by exactly 0.8 px.
        let sample_at = Instant::now();
        let x_frame_0 = time_to_x(sample_at, sample_at + Duration::from_secs(1), rect);
        let x_frame_1 = time_to_x(sample_at, sample_at + Duration::from_millis(1_008), rect);
        let shift = x_frame_0 - x_frame_1;
        assert!(
            (shift - 0.8).abs() < 0.01,
            "expected smooth 0.8 px shift per 8 ms frame, got {shift}"
        );
    }

    #[test]
    fn stable_envelope_grouping_keeps_peak_amplitudes_invariant_as_time_advances() {
        let rect = Rect::from_min_size(Pos2::ZERO, eframe::egui::vec2(1_000.0, 120.0));
        let stride = stable_bin_stride(rect.width());
        let base = Instant::now();
        let bins: Vec<WaveformBin> = (0..40_u64)
            .map(|id| WaveformBin {
                id,
                at: base + WAVEFORM_BIN_DURATION.saturating_mul(u32::try_from(id).unwrap()),
                peak: if id == 13 { 0.9 } else { 0.1 },
            })
            .collect();

        let runs_a = build_envelope_runs(&bins, base + Duration::from_millis(300), rect, stride);
        let runs_b = build_envelope_runs(&bins, base + Duration::from_millis(308), rect, stride);
        assert_eq!(runs_a.len(), 1);
        assert_eq!(runs_b.len(), 1);
        assert_eq!(runs_a[0].len(), runs_b[0].len());
        for ((xa, pa), (xb, pb)) in runs_a[0].iter().zip(runs_b[0].iter()) {
            assert!(
                (pa - pb).abs() < f32::EPSILON,
                "peaks must not re-bucket or shimmer as display_now advances"
            );
            assert!(
                xa > xb,
                "every grouped point must scroll smoothly from right to left"
            );
        }
    }

    #[test]
    fn waveform_freezes_at_last_sample_when_idle_and_splits_across_pauses() {
        let base = Instant::now();
        let bins = vec![
            WaveformBin {
                id: 0,
                at: base,
                peak: 0.4,
            },
            WaveformBin {
                id: 1,
                at: base + Duration::from_millis(5),
                peak: 0.5,
            },
            WaveformBin {
                id: 2,
                at: base + Duration::from_secs(2),
                peak: 0.6,
            },
            WaveformBin {
                id: 3,
                at: base + Duration::from_millis(2_005),
                peak: 0.7,
            },
        ];
        let idle_now = waveform_display_now(&bins, &[], false, base + Duration::from_secs(10));
        assert_eq!(idle_now, Some(base + Duration::from_millis(2_005)));

        let rect = Rect::from_min_size(Pos2::ZERO, eframe::egui::vec2(1_500.0, 120.0));
        let runs = build_envelope_runs(&bins, idle_now.unwrap(), rect, 1);
        assert_eq!(runs.len(), 2, "a 2-second pause must split into two runs");
    }
}
