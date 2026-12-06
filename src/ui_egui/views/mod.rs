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

/// Small colored status pill.
pub fn pill(
    ui: &mut Ui,
    text: impl Into<String>,
    color: eframe::egui::Color32,
) -> eframe::egui::Response {
    let text = text.into();
    ui.label(
        RichText::new(format!(" {text} "))
            .small()
            .strong()
            .color(color),
    )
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
}
