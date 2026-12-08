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
use crate::ui_egui::session::LevelSample;
use crate::ui_egui::session::QueueStatus;
use crate::ui_egui::session::StudioData;
use crate::ui_egui::session::TimelineKind;
use crate::ui_egui::theme::StudioTheme;
use chrono::DateTime;
use chrono::Utc;
use eframe::egui::Align;
use eframe::egui::Align2;
use eframe::egui::Color32;
use eframe::egui::FontId;
use eframe::egui::Layout;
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

/// State owned by one waveform tab.
#[derive(Debug)]
pub struct WaveformsTabState {
    pub show_vad: bool,
}

impl Default for WaveformsTabState {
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
    state: &mut WaveformsTabState,
    studio: &Arc<Mutex<StudioData>>,
    player: &mut AudioPlayer,
) {
    let snapshot = {
        let data = studio.lock().expect("studio data lock poisoned");
        WaveformSnapshot {
            device: data.device.clone(),
            levels: data.levels.iter().cloned().collect(),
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
    device: Option<DeviceInfo>,
    levels: Vec<LevelSample>,
    queue: QueueStatus,
    vad_probability: Option<f32>,
    speech_active: bool,
    silent_secs: f32,
    windows: Vec<(DateTime<Utc>, AudioWindowEntry)>,
}

fn show_device_line(ui: &mut Ui, snapshot: &WaveformSnapshot, state: &mut WaveformsTabState) {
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
    paint_waveform_canvas(ui, &snapshot.levels, show_vad, 170.0);
}

/// Shared peak-waveform and Silero VAD canvas used by both `Live` and `Waveforms`.
pub(crate) fn paint_waveform_canvas(
    ui: &mut Ui,
    levels: &[LevelSample],
    show_vad: bool,
    height: f32,
) {
    let width = ui.available_width().max(120.0);
    let (response, painter) =
        ui.allocate_painter(eframe::egui::vec2(width, height), Sense::hover());
    painter.rect_filled(response.rect, 4.0, StudioTheme::BG);
    paint_waveform(&painter, response.rect, levels, show_vad);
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
        fixed_slot(ui, 104.0, 20.0, slot_ltr(), |ui| {
            let vad_text = format_vad_compact(snapshot.speech_active, snapshot.vad_probability);
            ui.label(
                RichText::new(vad_text)
                    .monospace()
                    .small()
                    .strong()
                    .color(probability_color(snapshot.vad_probability.unwrap_or(0.0))),
            );
        });
        fixed_slot(ui, 148.0, 20.0, slot_ltr(), |ui| {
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
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "waveform drawing maps bounded sample buckets onto screen pixels"
)]
fn paint_waveform(painter: &Painter, rect: Rect, levels: &[LevelSample], show_vad: bool) {
    let center = rect.center().y;
    let half = rect.height() * 0.42;
    painter.line_segment(
        [
            Pos2::new(rect.left(), center),
            Pos2::new(rect.right(), center),
        ],
        Stroke::new(1.0, StudioTheme::BORDER),
    );
    let peaks = levels
        .iter()
        .flat_map(|sample| sample.waveform.iter().copied())
        .collect::<Vec<f32>>();
    if !peaks.is_empty() {
        let buckets = (rect.width() / 2.0).max(1.0) as usize;
        let mut column_peaks = vec![0.0_f32; buckets];
        for (index, peak) in peaks.iter().enumerate() {
            let bucket = index * buckets / peaks.len();
            if let Some(slot) = column_peaks.get_mut(bucket) {
                *slot = slot.max(peak.abs());
            }
        }
        for (index, peak) in column_peaks.iter().enumerate() {
            let x = rect.left() + (index as f32 + 0.5) * rect.width() / buckets as f32;
            let amplitude = (peak * half).clamp(0.0, half);
            painter.line_segment(
                [
                    Pos2::new(x, center - amplitude),
                    Pos2::new(x, center + amplitude),
                ],
                Stroke::new(1.5, StudioTheme::WAVE),
            );
        }
    }
    paint_vad(painter, rect, levels, show_vad);
    painter.text(
        rect.left_top() + eframe::egui::vec2(8.0, 6.0),
        Align2::LEFT_TOP,
        if levels.is_empty() {
            "Waiting for audio..."
        } else {
            "Last 15 s"
        },
        FontId::proportional(11.0),
        StudioTheme::MUTED,
    );
    if show_vad {
        painter.text(
            rect.right_top() + eframe::egui::vec2(-8.0, 6.0),
            Align2::RIGHT_TOP,
            "Silero VAD",
            FontId::proportional(11.0),
            StudioTheme::SPEECH,
        );
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "VAD overlay maps a bounded sample count onto screen pixels"
)]
fn paint_vad(painter: &Painter, rect: Rect, levels: &[LevelSample], show_vad: bool) {
    if !show_vad || levels.len() < 2 {
        return;
    }
    let points = levels
        .iter()
        .enumerate()
        .filter_map(|(index, sample)| {
            sample.vad_probability.map(|probability| {
                let x = rect.left() + index as f32 * rect.width() / (levels.len() - 1) as f32;
                let y = rect.bottom() - probability.clamp(0.0, 1.0) * rect.height();
                Pos2::new(x, y)
            })
        })
        .collect::<Vec<Pos2>>();
    if points.len() > 1 {
        painter.add(Shape::line(points, Stroke::new(1.5, StudioTheme::SPEECH)));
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
}
