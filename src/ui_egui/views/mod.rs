//! Per-tab view state and shared inline playback controls.

pub mod diagnostics;
pub mod event_log;
pub mod live;
pub mod recordings;
pub mod timeline;
pub mod waveforms;

use crate::ui_egui::audio_player::AudioPlayer;
use crate::ui_egui::chrome::tab::PageKind;
use crate::ui_egui::icons::Icon;
use crate::ui_egui::icons::icon_label_button;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Align;
use eframe::egui::Layout;
use eframe::egui::ProgressBar;
use eframe::egui::RichText;
use eframe::egui::Ui;
use eframe::egui::vec2;
use std::path::Path;

/// Independent state owned by one tab.
#[derive(Debug)]
pub enum TabView {
    Live(live::LiveTabState),
    Timeline(timeline::TimelineTabState),
    Waveforms(waveforms::WaveformsTabState),
    EventLog(event_log::EventLogTabState),
    Recordings(recordings::RecordingsTabState),
    Diagnostics(diagnostics::DiagnosticsTabState),
}

impl TabView {
    /// Create default state for a page kind.
    #[must_use]
    pub fn for_page(page: PageKind) -> Self {
        match page {
            PageKind::Live => Self::Live(live::LiveTabState::default()),
            PageKind::Timeline => Self::Timeline(timeline::TimelineTabState::default()),
            PageKind::Waveforms => Self::Waveforms(waveforms::WaveformsTabState::default()),
            PageKind::EventLog => Self::EventLog(event_log::EventLogTabState::default()),
            PageKind::Recordings => Self::Recordings(recordings::RecordingsTabState::default()),
            PageKind::Diagnostics => Self::Diagnostics(diagnostics::DiagnosticsTabState::default()),
        }
    }

    /// Create a timeline tab with a preset filter.
    #[must_use]
    pub fn timeline(preset: timeline::TimelinePreset) -> Self {
        Self::Timeline(timeline::TimelineTabState::new(preset))
    }
}

/// Inline play/stop controls with a thin progress bar.
///
/// Returns `true` when the playback state changed this frame.
pub fn playback_controls(ui: &mut Ui, player: &mut AudioPlayer, path: Option<&Path>) -> bool {
    let snapshot = player.state();
    let playing = path
        .is_some_and(|path| snapshot.playing_path.as_deref() == Some(path) && player.is_playing());
    let (icon, label, color) = if playing {
        (Icon::Stop, "Stop", StudioTheme::DANGER)
    } else {
        (Icon::Play, "Play", StudioTheme::ACCENT)
    };
    let mut changed = false;
    ui.horizontal(|ui| {
        let enabled = path.is_some();
        if icon_label_button(ui, icon, label, color, None, vec2(58.0, 20.0), enabled).clicked() {
            if playing {
                player.stop();
            } else if let Some(path) = path {
                player.play(path.to_path_buf());
            }
            changed = true;
        }
        if playing && snapshot.duration_secs > 0.0 {
            let fraction = (snapshot.position_secs / snapshot.duration_secs).clamp(0.0, 1.0);
            ui.add(
                ProgressBar::new(fraction)
                    .desired_width(70.0)
                    .fill(StudioTheme::ACCENT_DIM),
            );
        }
    });
    changed
}

/// Reserve a fixed-width, single-row layout slot so dynamic text never shifts neighbors.
pub fn fixed_slot(
    ui: &mut Ui,
    width: f32,
    height: f32,
    layout: Layout,
    add_contents: impl FnOnce(&mut Ui),
) {
    ui.allocate_ui_with_layout(vec2(width, height), layout, |ui| {
        ui.set_min_width(width);
        ui.set_max_width(width);
        add_contents(ui);
    });
}

/// Format a `0.0..=1.0` ratio as a fixed 4-character percentage (`"  0%"`..`"100%"`).
#[must_use]
pub fn format_percent(fraction: f32) -> String {
    let clamped = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped [0.0, 1.0] * 100 fits in 0..=100 u8"
    )]
    let percent = ((clamped * 100.0).round() as u8).min(100);
    format_percent_u8(percent)
}

/// Format a `0..=100` percentage as a fixed 4-character string (`"  0%"`..`"100%"`).
#[must_use]
pub fn format_percent_u8(percent: u8) -> String {
    format!("{:>3}%", percent.min(100))
}

/// Format a dBFS reading with fixed character width (`"Peak -96.0 dBFS"`).
#[must_use]
pub fn format_dbfs(label: &str, dbfs: f32) -> String {
    format!("{label:<4} {dbfs:5.1} dBFS")
}

/// Format a Silero VAD readout as a fixed 8-character string (`"VAD  98%"` / `"VAD  --%"`).
#[must_use]
pub fn format_vad_probability(vad_probability: Option<f32>) -> String {
    vad_probability.map_or_else(
        || "VAD  --%".to_owned(),
        |probability| format!("VAD {}", format_percent(probability)),
    )
}

/// Format a compact VAD state + percentage with constant 11-character width.
#[must_use]
pub fn format_vad_compact(speech_active: bool, vad_probability: Option<f32>) -> String {
    let pct = vad_probability.map_or_else(|| " --%".to_owned(), format_percent);
    if speech_active {
        format!("Speech {pct}")
    } else {
        format!("Quiet  {pct}")
    }
}

/// Format a count with clean singular/plural grammar instead of `(s)`.
#[must_use]
pub fn format_count(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("{count} {singular}")
    } else {
        format!("{count} {plural}")
    }
}

/// Small colored status label.
pub fn pill(
    ui: &mut Ui,
    text: impl Into<String>,
    color: eframe::egui::Color32,
) -> eframe::egui::Response {
    let text = text.into();
    ui.label(RichText::new(text).small().strong().color(color))
}

/// Left-to-right vertically centered slot layout helper.
#[must_use]
pub fn slot_ltr() -> Layout {
    Layout::left_to_right(Align::Center)
}

/// Right-to-left vertically centered slot layout helper.
#[must_use]
pub fn slot_rtl() -> Layout {
    Layout::right_to_left(Align::Center)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_has_a_matching_view_state() {
        for page in PageKind::ALL {
            let view = TabView::for_page(page);
            let matches = matches!(
                (page, &view),
                (PageKind::Live, TabView::Live(_))
                    | (PageKind::Timeline, TabView::Timeline(_))
                    | (PageKind::Waveforms, TabView::Waveforms(_))
                    | (PageKind::EventLog, TabView::EventLog(_))
                    | (PageKind::Recordings, TabView::Recordings(_))
                    | (PageKind::Diagnostics, TabView::Diagnostics(_))
            );
            assert!(matches, "{page:?}");
        }
    }

    #[test]
    fn fixed_width_formatters_keep_constant_character_counts() {
        for pct in [0_u8, 1, 9, 10, 98, 100] {
            assert_eq!(format_percent_u8(pct).len(), 4, "pct={pct}");
        }
        assert_eq!(format_percent(0.01).len(), 4);
        assert_eq!(format_percent(0.98).len(), 4);
        assert_eq!(format_percent(1.0).len(), 4);

        let samples = [None, Some(0.0), Some(0.01), Some(0.98), Some(1.0)];
        for sample in samples {
            assert_eq!(format_vad_probability(sample).len(), 8);
            assert_eq!(format_vad_compact(false, sample).len(), 11);
            assert_eq!(format_vad_compact(true, sample).len(), 11);
        }

        assert_eq!(format_dbfs("Peak", -96.0).len(), 15);
        assert_eq!(format_dbfs("Peak", -5.0).len(), 15);
        assert_eq!(format_dbfs("RMS", 0.0).len(), 15);
        assert_eq!(format_count(1, "line", "lines"), "1 line");
        assert_eq!(format_count(2, "line", "lines"), "2 lines");
    }

    #[test]
    fn dynamic_labels_fit_inside_fixed_slots_and_percentages_have_identical_widths() {
        use crate::ui_egui::control_bar::VAD_SLOT_WIDTH;
        use crate::ui_egui::theme::StudioTheme;
        use crate::ui_egui::views::live::LIVE_STATUS_SLOT_WIDTH;
        use crate::ui_egui::views::live::LIVE_VAD_SLOT_WIDTH;
        use eframe::egui::Color32;
        use eframe::egui::Context;
        use eframe::egui::FontFamily;
        use eframe::egui::FontId;

        let ctx = Context::default();
        StudioTheme::apply(&ctx);

        let mut output = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
            let mono_small = FontId::new(11.5, FontFamily::Monospace);
            let prop_small = FontId::new(11.5, FontFamily::Proportional);

            let pct_widths: Vec<f32> = [0_u8, 1, 9, 10, 98, 100]
                .into_iter()
                .map(|pct| {
                    ui.fonts_mut(|fonts| {
                        fonts
                            .layout_no_wrap(
                                format_percent_u8(pct),
                                mono_small.clone(),
                                Color32::WHITE,
                            )
                            .size()
                            .x
                    })
                })
                .collect();
            let first_pct_w = pct_widths[0];
            for width in &pct_widths {
                assert!(
                    (width - first_pct_w).abs() < 0.5,
                    "monospace percentage widths must match: {pct_widths:?}"
                );
            }

            let vad_readouts = [
                format_vad_probability(None),
                format_vad_probability(Some(0.01)),
                format_vad_probability(Some(0.98)),
                format_vad_probability(Some(1.0)),
            ];
            let vad_widths: Vec<f32> = vad_readouts
                .iter()
                .map(|text| {
                    ui.fonts_mut(|fonts| {
                        fonts
                            .layout_no_wrap(text.clone(), mono_small.clone(), Color32::WHITE)
                            .size()
                            .x
                    })
                })
                .collect();
            for width in &vad_widths {
                assert!(
                    (width - vad_widths[0]).abs() < 0.5,
                    "VAD percentage widths must stay constant: {vad_widths:?}"
                );
                assert!(
                    *width <= LIVE_VAD_SLOT_WIDTH,
                    "VAD readout width {width} exceeds LIVE_VAD_SLOT_WIDTH {LIVE_VAD_SLOT_WIDTH}"
                );
            }

            for compact in [
                format_vad_compact(false, None),
                format_vad_compact(false, Some(0.01)),
                format_vad_compact(true, Some(0.98)),
                format_vad_compact(true, Some(1.0)),
            ] {
                let width = ui.fonts_mut(|fonts| {
                    fonts
                        .layout_no_wrap(compact.clone(), mono_small.clone(), Color32::WHITE)
                        .size()
                        .x
                });
                assert!(
                    width <= VAD_SLOT_WIDTH,
                    "compact VAD `{compact}` width {width} exceeds VAD_SLOT_WIDTH {VAD_SLOT_WIDTH}"
                );
            }

            for status in [
                "Idle",
                "Opening mic...",
                "Listening",
                "Speech detected",
                "Draining...",
            ] {
                let width = ui.fonts_mut(|fonts| {
                    fonts
                        .layout_no_wrap(status.to_owned(), prop_small.clone(), Color32::WHITE)
                        .size()
                        .x
                });
                assert!(
                    width <= LIVE_STATUS_SLOT_WIDTH,
                    "status `{status}` width {width} exceeds LIVE_STATUS_SLOT_WIDTH {LIVE_STATUS_SLOT_WIDTH}"
                );
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn copy_buttons_fit_all_label_states_without_horizontal_jitter() {
        use crate::ui_egui::theme::StudioTheme;
        use crate::ui_egui::views::live::COPY_BUTTON_WIDTH;
        use crate::ui_egui::views::timeline::TIMELINE_COPY_BUTTON_WIDTH;
        use eframe::egui::Color32;
        use eframe::egui::Context;
        use eframe::egui::FontFamily;
        use eframe::egui::FontId;

        let ctx = Context::default();
        StudioTheme::apply(&ctx);
        let mut output = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
            let button_font = FontId::new(13.0, FontFamily::Proportional);
            let icon_and_padding = 12.0 + 5.0 + 18.0;
            for label in ["Copy all", "Copied"] {
                let text_w = ui.fonts_mut(|fonts| {
                    fonts
                        .layout_no_wrap(label.to_owned(), button_font.clone(), Color32::WHITE)
                        .size()
                        .x
                });
                assert!(
                    text_w + icon_and_padding <= COPY_BUTTON_WIDTH,
                    "live copy label `{label}` needs {} > COPY_BUTTON_WIDTH {COPY_BUTTON_WIDTH}",
                    text_w + icon_and_padding,
                );
            }
            for label in ["Copy all", "Copy all matching", "Copied"] {
                let text_w = ui.fonts_mut(|fonts| {
                    fonts
                        .layout_no_wrap(label.to_owned(), button_font.clone(), Color32::WHITE)
                        .size()
                        .x
                });
                assert!(
                    text_w + icon_and_padding <= TIMELINE_COPY_BUTTON_WIDTH,
                    "timeline copy label `{label}` needs {} > TIMELINE_COPY_BUTTON_WIDTH {TIMELINE_COPY_BUTTON_WIDTH}",
                    text_w + icon_and_padding,
                );
            }
        });
        output.textures_delta.clear();
    }
}
