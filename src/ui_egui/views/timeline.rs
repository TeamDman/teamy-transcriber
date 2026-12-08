//! Unified, filterable, virtualized studio timeline.

use super::fixed_slot;
use super::pill;
use super::playback_controls;
use super::slot_ltr;
use crate::ui_egui::audio_player::AudioPlayer;
use crate::ui_egui::session::AudioWindowStatus;
use crate::ui_egui::session::StudioData;
use crate::ui_egui::session::TimelineEntry;
use crate::ui_egui::session::TimelineKind;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Align;
use eframe::egui::Color32;
use eframe::egui::ComboBox;
use eframe::egui::Layout;
use eframe::egui::RichText;
use eframe::egui::Ui;
use egui_extras::Column;
use egui_extras::TableBuilder;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::Mutex;
use teamy_tracing::capture::LogLevel;

/// Named filter presets offered above the timeline.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TimelinePreset {
    #[default]
    All,
    Speech,
    MyMic,
    ComputerAudio,
    AudioWindows,
    Logs,
    WarnError,
}

impl TimelinePreset {
    /// Every preset in menu order.
    pub const ALL: [Self; 7] = [
        Self::All,
        Self::Speech,
        Self::MyMic,
        Self::ComputerAudio,
        Self::AudioWindows,
        Self::Logs,
        Self::WarnError,
    ];

    /// Menu label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Speech => "Speech",
            Self::MyMic => "My Mic",
            Self::ComputerAudio => "Computer Audio",
            Self::AudioWindows => "Audio Windows",
            Self::Logs => "Logs",
            Self::WarnError => "Warn/Error",
        }
    }
}

/// One independently toggleable timeline category.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum TimelineCategory {
    MicWords,
    MicPhonemes,
    SystemAudio,
    AudioWindows,
    Info,
    WarnError,
    Debug,
}

impl TimelineCategory {
    /// Every category with its chip label.
    pub const ALL: [(Self, &'static str); 7] = [
        (Self::MicWords, "Mic Words"),
        (Self::MicPhonemes, "Mic Phonemes"),
        (Self::SystemAudio, "System Audio"),
        (Self::AudioWindows, "Audio Windows"),
        (Self::Info, "Info"),
        (Self::WarnError, "Warn/Error"),
        (Self::Debug, "Debug"),
    ];
}

/// Independent category toggles for one timeline tab.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TimelineFilter {
    enabled: BTreeSet<TimelineCategory>,
}

impl TimelineFilter {
    /// All non-debug categories enabled (speech, audio windows, Info, Warn/Error).
    #[must_use]
    pub fn all() -> Self {
        Self {
            enabled: [
                TimelineCategory::MicWords,
                TimelineCategory::MicPhonemes,
                TimelineCategory::SystemAudio,
                TimelineCategory::AudioWindows,
                TimelineCategory::Info,
                TimelineCategory::WarnError,
            ]
            .into_iter()
            .collect(),
        }
    }

    /// Filter for a named preset.
    #[must_use]
    pub fn preset(preset: TimelinePreset) -> Self {
        let categories: &[TimelineCategory] = match preset {
            TimelinePreset::All => return Self::all(),
            TimelinePreset::Speech => &[
                TimelineCategory::MicWords,
                TimelineCategory::MicPhonemes,
                TimelineCategory::SystemAudio,
            ],
            TimelinePreset::MyMic => &[TimelineCategory::MicWords, TimelineCategory::MicPhonemes],
            TimelinePreset::ComputerAudio => &[TimelineCategory::SystemAudio],
            TimelinePreset::AudioWindows => &[TimelineCategory::AudioWindows],
            TimelinePreset::Logs => &[
                TimelineCategory::Info,
                TimelineCategory::WarnError,
                TimelineCategory::Debug,
            ],
            TimelinePreset::WarnError => &[TimelineCategory::WarnError],
        };
        Self {
            enabled: categories.iter().copied().collect(),
        }
    }

    /// Whether a category is enabled.
    #[must_use]
    pub fn contains(&self, category: TimelineCategory) -> bool {
        self.enabled.contains(&category)
    }

    /// Enable or disable a category.
    pub fn set(&mut self, category: TimelineCategory, enabled: bool) {
        if enabled {
            self.enabled.insert(category);
        } else {
            self.enabled.remove(&category);
        }
    }

    /// Flip a category.
    pub fn toggle(&mut self, category: TimelineCategory) {
        let enabled = !self.contains(category);
        self.set(category, enabled);
    }

    /// Whether a timeline entry passes the category toggles.
    #[must_use]
    pub fn matches(&self, kind: &TimelineKind) -> bool {
        self.contains(category_of(kind))
    }
}

fn category_of(kind: &TimelineKind) -> TimelineCategory {
    match kind {
        TimelineKind::MicWords { .. } => TimelineCategory::MicWords,
        TimelineKind::MicPhonemes { .. } => TimelineCategory::MicPhonemes,
        TimelineKind::SystemAudio { .. } => TimelineCategory::SystemAudio,
        TimelineKind::AudioWindow(_) => TimelineCategory::AudioWindows,
        TimelineKind::Log { level, .. } => match level {
            LogLevel::Info => TimelineCategory::Info,
            LogLevel::Warn | LogLevel::Error => TimelineCategory::WarnError,
            LogLevel::Debug | LogLevel::Trace => TimelineCategory::Debug,
        },
    }
}

/// State owned by one timeline tab.
#[derive(Debug)]
pub struct TimelineTabState {
    pub preset: TimelinePreset,
    pub filter: TimelineFilter,
    pub search: String,
    pub follow_tail: bool,
}

impl Default for TimelineTabState {
    fn default() -> Self {
        Self::new(TimelinePreset::All)
    }
}

impl TimelineTabState {
    /// Timeline tab with a preset filter.
    #[must_use]
    pub fn new(preset: TimelinePreset) -> Self {
        Self {
            preset,
            filter: TimelineFilter::preset(preset),
            search: String::new(),
            follow_tail: true,
        }
    }

    /// Whether an entry passes both category and text filters.
    #[must_use]
    pub fn accepts(&self, entry: &TimelineEntry) -> bool {
        self.filter.matches(&entry.kind) && self.matches_search(entry)
    }

    fn matches_search(&self, entry: &TimelineEntry) -> bool {
        let search = self.search.trim().to_lowercase();
        search.is_empty() || entry.kind.text().to_lowercase().contains(&search)
    }
}

/// Render one timeline tab.
///
/// # Panics
///
/// Panics only if a previous holder panicked while mutating studio state.
pub fn show(
    ui: &mut Ui,
    state: &mut TimelineTabState,
    studio: &Arc<Mutex<StudioData>>,
    player: &mut AudioPlayer,
) {
    let mut copy_requested = false;
    let mut clear_requested = false;
    show_filter_bar(ui, state, &mut copy_requested, &mut clear_requested);
    ui.separator();

    let mut data = studio.lock().expect("studio data lock poisoned");
    if clear_requested {
        data.clear_timeline();
    }
    let visible = data
        .timeline
        .iter()
        .enumerate()
        .filter(|(_, entry)| state.accepts(entry))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if copy_requested {
        ui.ctx().copy_text(visible_text(&data, &visible));
    }
    if visible.is_empty() {
        ui.add_space(12.0);
        ui.label(
            RichText::new("No timeline entries match this filter yet.").color(StudioTheme::MUTED),
        );
        return;
    }
    show_entries_table(ui, state, &data, &visible, player);
}

fn show_filter_bar(
    ui: &mut Ui,
    state: &mut TimelineTabState,
    copy_requested: &mut bool,
    clear_requested: &mut bool,
) {
    ui.horizontal_wrapped(|ui| {
        ComboBox::from_id_salt("timeline-preset")
            .selected_text(state.preset.label())
            .show_ui(ui, |ui| {
                for preset in TimelinePreset::ALL {
                    if ui
                        .selectable_value(&mut state.preset, preset, preset.label())
                        .clicked()
                    {
                        state.filter = TimelineFilter::preset(preset);
                    }
                }
            });
        ui.separator();
        for (category, label) in TimelineCategory::ALL {
            let mut enabled = state.filter.contains(category);
            if ui
                .toggle_value(&mut enabled, RichText::new(label).small())
                .clicked()
            {
                state.filter.set(category, enabled);
            }
        }
        ui.separator();
        ui.add(
            eframe::egui::TextEdit::singleline(&mut state.search)
                .hint_text("Search timeline")
                .desired_width(180.0),
        );
        ui.checkbox(&mut state.follow_tail, "Follow tail");
        if ui.button("Copy visible").clicked() {
            *copy_requested = true;
        }
        if ui.button("Clear").clicked() {
            *clear_requested = true;
        }
    });
}

fn visible_text(data: &StudioData, visible: &[usize]) -> String {
    visible
        .iter()
        .filter_map(|index| data.timeline.get(*index))
        .map(|entry| format!("{}  {}", entry.at.format("%H:%M:%S%.3f"), entry.kind.text()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn show_entries_table(
    ui: &mut Ui,
    state: &TimelineTabState,
    data: &StudioData,
    visible: &[usize],
    player: &mut AudioPlayer,
) {
    let mut table = TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::initial(108.0).at_least(76.0).clip(true))
        .column(Column::initial(64.0).at_least(48.0).clip(true))
        .column(Column::initial(72.0).at_least(52.0).clip(true))
        .column(Column::remainder().at_least(160.0).clip(true))
        .column(Column::initial(220.0).at_least(150.0).clip(true));
    if state.follow_tail {
        table = table.scroll_to_row(visible.len().saturating_sub(1), Some(Align::BOTTOM));
    }
    table
        .header(20.0, |mut header| {
            for label in ["Time", "Source", "Kind", "Text", "Audio"] {
                header.col(|ui| {
                    ui.strong(RichText::new(label).small());
                });
            }
        })
        .body(|body| {
            body.rows(24.0, visible.len(), |mut row| {
                let Some(entry) = visible
                    .get(row.index())
                    .and_then(|index| data.timeline.get(*index))
                else {
                    return;
                };
                row.col(|ui| {
                    ui.monospace(
                        RichText::new(entry.at.format("%H:%M:%S%.3f").to_string())
                            .small()
                            .color(StudioTheme::MUTED),
                    );
                });
                row.col(|ui| {
                    ui.label(RichText::new(source_label(&entry.kind)).small());
                });
                row.col(|ui| {
                    ui.label(
                        RichText::new(kind_label(&entry.kind))
                            .small()
                            .color(kind_color(&entry.kind)),
                    );
                });
                row.col(|ui| {
                    ui.label(RichText::new(entry.kind.text()).color(kind_color(&entry.kind)));
                });
                row.col(|ui| show_entry_audio(ui, entry, player));
            });
        });
}

fn show_entry_audio(ui: &mut Ui, entry: &TimelineEntry, player: &mut AudioPlayer) {
    match &entry.kind {
        TimelineKind::AudioWindow(window) => {
            fixed_slot(ui, 82.0, 20.0, slot_ltr(), |ui| {
                if matches!(window.status, AudioWindowStatus::Done) {
                    ui.label(RichText::new("Done").small().color(StudioTheme::MUTED));
                } else {
                    pill(ui, window.status.label(), status_color(&window.status));
                }
            });
            playback_controls(ui, player, window.wav_path.as_deref());
        }
        TimelineKind::MicWords { window, .. }
        | TimelineKind::MicPhonemes { window, .. }
        | TimelineKind::SystemAudio { window, .. } => {
            ui.monospace(
                RichText::new(window.to_string())
                    .small()
                    .color(StudioTheme::MUTED),
            );
        }
        TimelineKind::Log { .. } => {}
    }
}

fn source_label(kind: &TimelineKind) -> &'static str {
    match kind {
        TimelineKind::MicWords { .. } | TimelineKind::MicPhonemes { .. } => "Mic",
        TimelineKind::SystemAudio { .. } => "System",
        TimelineKind::AudioWindow(window) => window.source.label(),
        TimelineKind::Log { .. } => "Log",
    }
}

fn kind_label(kind: &TimelineKind) -> &'static str {
    match kind {
        TimelineKind::MicWords { .. } => "Words",
        TimelineKind::MicPhonemes { .. } => "IPA",
        TimelineKind::SystemAudio { .. } => "System",
        TimelineKind::AudioWindow(_) => "Window",
        TimelineKind::Log { level, .. } => match level {
            LogLevel::Trace => "Trace",
            LogLevel::Debug => "Debug",
            LogLevel::Info => "Info",
            LogLevel::Warn => "Warn",
            LogLevel::Error => "Error",
        },
    }
}

fn kind_color(kind: &TimelineKind) -> Color32 {
    match kind {
        TimelineKind::MicWords { .. } => StudioTheme::TEXT,
        TimelineKind::MicPhonemes { .. } => StudioTheme::SPEECH,
        TimelineKind::SystemAudio { .. } => StudioTheme::ACCENT,
        TimelineKind::AudioWindow(_) => StudioTheme::WAVE,
        TimelineKind::Log { level, .. } => match level {
            LogLevel::Trace | LogLevel::Debug => StudioTheme::MUTED,
            LogLevel::Info => StudioTheme::TEXT,
            LogLevel::Warn => StudioTheme::WARNING,
            LogLevel::Error => StudioTheme::DANGER,
        },
    }
}

fn status_color(status: &AudioWindowStatus) -> Color32 {
    match status {
        AudioWindowStatus::Queued => StudioTheme::WARNING,
        AudioWindowStatus::Transcribing => StudioTheme::ACCENT,
        AudioWindowStatus::Done => StudioTheme::SUCCESS,
        AudioWindowStatus::Failed(_) => StudioTheme::DANGER,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::RecordingId;
    use crate::ui_egui::session::AudioWindowEntry;
    use crate::ui_egui::session::StudioSource;
    use chrono::Utc;

    fn entry(kind: TimelineKind) -> TimelineEntry {
        TimelineEntry {
            at: Utc::now(),
            kind,
        }
    }

    fn log(level: LogLevel) -> TimelineEntry {
        entry(TimelineKind::Log {
            level,
            target: "studio".to_owned(),
            message: "message".to_owned(),
        })
    }

    fn words() -> TimelineEntry {
        entry(TimelineKind::MicWords {
            window: RecordingId::new(),
            text: "hello".to_owned(),
            finalized: true,
        })
    }

    #[test]
    fn two_timeline_tabs_filter_the_same_stream_independently() {
        let stream = [words(), log(LogLevel::Info), log(LogLevel::Error)];
        let mic = TimelineTabState::new(TimelinePreset::MyMic);
        let logs = TimelineTabState::new(TimelinePreset::Logs);
        let mic_visible = stream.iter().filter(|entry| mic.accepts(entry)).count();
        let log_visible = stream.iter().filter(|entry| logs.accepts(entry)).count();
        assert_eq!(mic_visible, 1);
        assert_eq!(log_visible, 2);

        let mut warn = TimelineTabState::new(TimelinePreset::WarnError);
        assert_eq!(stream.iter().filter(|entry| warn.accepts(entry)).count(), 1);
        warn.filter.set(TimelineCategory::Info, true);
        assert_eq!(stream.iter().filter(|entry| warn.accepts(entry)).count(), 2);
    }

    #[test]
    fn toggling_a_category_only_changes_that_tab() {
        let mut mic = TimelineTabState::new(TimelinePreset::MyMic);
        let all = TimelineTabState::new(TimelinePreset::All);
        let info = log(LogLevel::Info);
        assert!(!mic.accepts(&info));
        assert!(all.accepts(&info));
        mic.filter.toggle(TimelineCategory::Info);
        assert!(mic.accepts(&info));
    }

    #[test]
    fn search_matches_rendered_text() {
        let mut state = TimelineTabState::new(TimelinePreset::All);
        state.search = "HELLO".to_owned();
        assert!(state.accepts(&words()));
        assert!(!state.accepts(&log(LogLevel::Info)));
    }

    #[test]
    fn all_preset_hides_noisy_debug_logs_until_explicitly_enabled() {
        let mut all = TimelineTabState::new(TimelinePreset::All);
        let debug = log(LogLevel::Debug);
        assert!(!all.accepts(&debug));
        assert!(all.accepts(&words()));
        assert!(all.accepts(&log(LogLevel::Info)));
        all.filter.toggle(TimelineCategory::Debug);
        assert!(all.accepts(&debug));
    }

    #[test]
    fn window_filter_only_shows_audio_windows() {
        let state = TimelineTabState::new(TimelinePreset::AudioWindows);
        let window = entry(TimelineKind::AudioWindow(AudioWindowEntry {
            window: RecordingId::new(),
            source: StudioSource::Microphone,
            wav_path: None,
            duration_secs: 1.0,
            peak_dbfs: -10.0,
            rms_dbfs: None,
            status: AudioWindowStatus::Queued,
            snippet: String::new(),
        }));
        assert!(state.accepts(&window));
        assert!(!state.accepts(&words()));
    }
}
