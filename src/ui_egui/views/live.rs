//! Clean default landing view: live model progress, waveform, and copyable transcript.

use super::fixed_slot;
use super::format_count;
use super::format_percent_u8;
use super::format_vad_probability;
use super::slot_ltr;
use super::slot_rtl;
use super::waveforms::paint_waveform_canvas;
use crate::ui_egui::icons::Icon;
use crate::ui_egui::icons::icon_label_button;
use crate::ui_egui::session::DeviceInfo;
use crate::ui_egui::session::DiagnosticsInfo;
use crate::ui_egui::session::LevelSample;
use crate::ui_egui::session::ModelStatus;
use crate::ui_egui::session::OverallModelLoadProgress;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::session::StudioData;
use crate::ui_egui::session::StudioMode;
use crate::ui_egui::session::StudioSource;
use crate::ui_egui::session::TranscriptUtterance;
use crate::ui_egui::theme::StudioTheme;
use chrono::Local;
use eframe::egui::Color32;
use eframe::egui::CornerRadius;
use eframe::egui::Frame;
use eframe::egui::Margin;
use eframe::egui::ProgressBar;
use eframe::egui::RichText;
use eframe::egui::ScrollArea;
use eframe::egui::Stroke;
use eframe::egui::TextEdit;
use eframe::egui::TextStyle;
use eframe::egui::Ui;
use eframe::egui::vec2;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

/// Fixed slot widths keep dynamic VAD, status, and line counts from shifting neighbors.
pub const LIVE_STATUS_SLOT_WIDTH: f32 = 120.0;
pub const LIVE_VAD_SLOT_WIDTH: f32 = 76.0;
pub const LIVE_COUNT_SLOT_WIDTH: f32 = 76.0;
const LOADING_PCT_SLOT_WIDTH: f32 = 40.0;
const COPY_BUTTON_WIDTH: f32 = 86.0;
const TOOLBAR_ROW_HEIGHT: f32 = 20.0;

/// Display options for the live transcript text area.
#[derive(Debug)]
pub struct TranscriptDisplayOptions {
    pub show_phonemes: bool,
    pub show_timestamps: bool,
    pub auto_scroll: bool,
}

impl Default for TranscriptDisplayOptions {
    fn default() -> Self {
        Self {
            show_phonemes: false,
            show_timestamps: false,
            auto_scroll: true,
        }
    }
}

/// State owned by one Live landing tab.
#[derive(Debug)]
pub struct LiveTabState {
    pub show_vad: bool,
    pub transcript: TranscriptDisplayOptions,
    copied_at: Option<Instant>,
}

impl Default for LiveTabState {
    fn default() -> Self {
        Self {
            show_vad: true,
            transcript: TranscriptDisplayOptions::default(),
            copied_at: None,
        }
    }
}

struct LiveSnapshot {
    session: SessionStatus,
    device: Option<DeviceInfo>,
    whisper: ModelStatus,
    phone: ModelStatus,
    vad: ModelStatus,
    loading: Option<OverallModelLoadProgress>,
    queued_windows: usize,
    levels: Vec<LevelSample>,
    speech_active: bool,
    vad_probability: Option<f32>,
    utterances: Vec<TranscriptUtterance>,
}

/// Render the clean Live landing view.
///
/// # Panics
///
/// Panics only if a previous holder panicked while mutating studio state.
pub fn show(
    ui: &mut Ui,
    state: &mut LiveTabState,
    studio: &Arc<Mutex<StudioData>>,
    diagnostics: &DiagnosticsInfo,
    mode: StudioMode,
) {
    let mut clear_requested = false;
    let snapshot = {
        let data = studio.lock().expect("studio data lock poisoned");
        LiveSnapshot {
            session: data.session,
            device: data.device.clone(),
            whisper: data.whisper.clone(),
            phone: data.phone.clone(),
            vad: data.vad.clone(),
            loading: data.overall_loading_progress(),
            queued_windows: data.queue.queued_windows,
            levels: data.levels.iter().cloned().collect(),
            speech_active: data.speech_active,
            vad_probability: data.vad_probability,
            utterances: data.utterances.clone(),
        }
    };

    Frame::new()
        .inner_margin(Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            if let Some(loading) = &snapshot.loading {
                show_loading_strip(ui, loading, snapshot.session, snapshot.queued_windows);
                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);
            }
            let issues = collect_model_issues(&snapshot, diagnostics, mode);
            if !issues.is_empty() {
                for (summary, detail) in issues {
                    ui.colored_label(StudioTheme::DANGER, summary)
                        .on_hover_text(detail);
                }
                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);
            }
            show_waveform_section(ui, &snapshot, state);
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);
            show_transcript_section(ui, &snapshot, state, &mut clear_requested);
        });

    if clear_requested && let Ok(mut data) = studio.lock() {
        data.clear_transcript();
    }
}

fn show_loading_strip(
    ui: &mut Ui,
    loading: &OverallModelLoadProgress,
    session: SessionStatus,
    queued_windows: usize,
) {
    ui.horizontal_wrapped(|ui| {
        fixed_slot(
            ui,
            LOADING_PCT_SLOT_WIDTH,
            TOOLBAR_ROW_HEIGHT,
            slot_rtl(),
            |ui| {
                ui.label(
                    RichText::new(format_percent_u8(loading.percent()))
                        .monospace()
                        .small()
                        .strong()
                        .color(StudioTheme::ACCENT),
                );
            },
        );
        ui.add(
            ProgressBar::new(loading.fraction())
                .desired_width(180.0)
                .fill(StudioTheme::ACCENT),
        );
        ui.label(
            RichText::new(&loading.stage_label)
                .small()
                .color(StudioTheme::TEXT),
        );
        if queued_windows > 0 {
            ui.label(
                RichText::new(format!(
                    "· {} buffered",
                    format_count(queued_windows, "utterance", "utterances")
                ))
                .small()
                .color(StudioTheme::ACCENT),
            );
        } else if session == SessionStatus::Live {
            ui.label(
                RichText::new("· early speech is buffered")
                    .small()
                    .color(StudioTheme::MUTED),
            );
        }
    });
}

fn collect_model_issues(
    snapshot: &LiveSnapshot,
    diagnostics: &DiagnosticsInfo,
    mode: StudioMode,
) -> Vec<(String, String)> {
    let mut issues = Vec::new();
    let whisper_enabled = matches!(mode, StudioMode::Words | StudioMode::WordsAndPhonemes);
    let phone_enabled = matches!(mode, StudioMode::Phonemes | StudioMode::WordsAndPhonemes);

    if whisper_enabled {
        match &snapshot.whisper {
            ModelStatus::Failed(error) => {
                issues.push((format!("Whisper failed: {error}"), error.clone()));
            }
            ModelStatus::Unknown if diagnostics.whisper_model.is_err() => {
                if let Err(error) = &diagnostics.whisper_model {
                    issues.push(("Whisper model missing".to_owned(), error.clone()));
                }
            }
            _ => {}
        }
    }
    if phone_enabled {
        match &snapshot.phone {
            ModelStatus::Failed(error) => {
                issues.push((format!("PhoneticXeus failed: {error}"), error.clone()));
            }
            ModelStatus::Unknown if diagnostics.phone_model.is_err() => {
                if let Err(error) = &diagnostics.phone_model {
                    issues.push(("PhoneticXeus model missing".to_owned(), error.clone()));
                }
            }
            _ => {}
        }
    }
    if let ModelStatus::Failed(error) = &snapshot.vad {
        issues.push((format!("Silero VAD failed: {error}"), error.clone()));
    }
    issues
}

fn show_waveform_section(ui: &mut Ui, snapshot: &LiveSnapshot, state: &mut LiveTabState) {
    ui.horizontal(|ui| {
        ui.strong("Microphone");
        if let Some(device) = &snapshot.device {
            ui.label(
                RichText::new(format!(
                    "{} · {} Hz · {} ch",
                    device.name, device.sample_rate_hz, device.channels
                ))
                .small()
                .color(StudioTheme::MUTED),
            );
        }
        ui.separator();
        ui.checkbox(&mut state.show_vad, "VAD overlay");
        ui.with_layout(slot_rtl(), |ui| {
            let (status_text, status_color) =
                live_waveform_status(snapshot.session, snapshot.speech_active);
            fixed_slot(
                ui,
                LIVE_STATUS_SLOT_WIDTH,
                TOOLBAR_ROW_HEIGHT,
                slot_rtl(),
                |ui| {
                    ui.label(
                        RichText::new(status_text)
                            .small()
                            .strong()
                            .color(status_color),
                    );
                },
            );
            fixed_slot(
                ui,
                LIVE_VAD_SLOT_WIDTH,
                TOOLBAR_ROW_HEIGHT,
                slot_rtl(),
                |ui| {
                    if snapshot.session == SessionStatus::Live {
                        ui.label(
                            RichText::new(format_vad_probability(snapshot.vad_probability))
                                .monospace()
                                .small()
                                .color(StudioTheme::MUTED),
                        );
                    }
                },
            );
        });
    });
    ui.add_space(4.0);
    paint_waveform_canvas(ui, &snapshot.levels, state.show_vad, 148.0);
}

fn live_waveform_status(session: SessionStatus, speech_active: bool) -> (&'static str, Color32) {
    match session {
        SessionStatus::Idle => ("Idle", StudioTheme::MUTED),
        SessionStatus::Starting => ("Opening mic...", StudioTheme::ACCENT),
        SessionStatus::Draining => ("Draining...", StudioTheme::WARNING),
        SessionStatus::Live if speech_active => ("Speech detected", StudioTheme::SPEECH),
        SessionStatus::Live => ("Listening", StudioTheme::SUCCESS),
    }
}

fn show_transcript_section(
    ui: &mut Ui,
    snapshot: &LiveSnapshot,
    state: &mut LiveTabState,
    clear_requested: &mut bool,
) {
    let transcript = format_transcript(
        &snapshot.utterances,
        state.transcript.show_phonemes,
        state.transcript.show_timestamps,
    );

    show_transcript_toolbar(ui, snapshot, state, &transcript, clear_requested);
    ui.add_space(6.0);
    show_transcript_body(
        ui,
        snapshot.session,
        snapshot.loading.is_some(),
        snapshot.queued_windows,
        &transcript,
        state.transcript.auto_scroll,
    );
}

fn show_transcript_toolbar(
    ui: &mut Ui,
    snapshot: &LiveSnapshot,
    state: &mut LiveTabState,
    transcript: &str,
    clear_requested: &mut bool,
) {
    let just_copied = state
        .copied_at
        .is_some_and(|at| at.elapsed() < Duration::from_millis(1_500));
    ui.horizontal_wrapped(|ui| {
        ui.strong("Transcript");
        fixed_slot(
            ui,
            LIVE_COUNT_SLOT_WIDTH,
            TOOLBAR_ROW_HEIGHT,
            slot_ltr(),
            |ui| {
                if !snapshot.utterances.is_empty() {
                    ui.label(
                        RichText::new(format_utterance_count(snapshot.utterances.len()))
                            .monospace()
                            .small()
                            .color(StudioTheme::MUTED),
                    );
                }
            },
        );
        ui.separator();
        ui.checkbox(&mut state.transcript.show_phonemes, "Show IPA");
        ui.checkbox(&mut state.transcript.show_timestamps, "Timestamps");
        ui.checkbox(&mut state.transcript.auto_scroll, "Auto-scroll");
        ui.with_layout(slot_rtl(), |ui| {
            if ui
                .add_enabled(
                    !snapshot.utterances.is_empty(),
                    eframe::egui::Button::new("Clear"),
                )
                .clicked()
            {
                *clear_requested = true;
            }
            let copy_label = if just_copied { "Copied" } else { "Copy" };
            let copy_fg = if just_copied {
                StudioTheme::SUCCESS
            } else {
                StudioTheme::TEXT
            };
            if icon_label_button(
                ui,
                Icon::Copy,
                copy_label,
                copy_fg,
                Some(StudioTheme::PANEL_ALT),
                vec2(COPY_BUTTON_WIDTH, 22.0),
                !transcript.is_empty(),
            )
            .clicked()
            {
                ui.ctx().copy_text(transcript.to_owned());
                state.copied_at = Some(Instant::now());
            }
        });
    });
}

fn format_utterance_count(count: usize) -> String {
    if count == 1 {
        format!("{count:>3} line ")
    } else {
        format!("{count:>3} lines")
    }
}

fn show_transcript_body(
    ui: &mut Ui,
    session: SessionStatus,
    models_loading: bool,
    queued_windows: usize,
    transcript: &str,
    auto_scroll: bool,
) {
    Frame::new()
        .fill(StudioTheme::BG)
        .stroke(Stroke::new(1.0, StudioTheme::BORDER))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            let available = ui.available_size();
            ScrollArea::vertical()
                .id_salt("live-transcript-scroll")
                .stick_to_bottom(auto_scroll)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if transcript.is_empty() {
                        ui.add_space(12.0);
                        let placeholder = match session {
                            SessionStatus::Idle => "Press Start and speak into your microphone.",
                            SessionStatus::Starting => "Opening microphone...",
                            SessionStatus::Live if models_loading && queued_windows > 0 => {
                                "Speech captured. Transcribing as soon as models finish loading..."
                            }
                            SessionStatus::Live if models_loading => {
                                "Listening. Early speech is buffered while models load."
                            }
                            SessionStatus::Live => "Listening...",
                            SessionStatus::Draining => "Finishing queued audio...",
                        };
                        ui.label(RichText::new(placeholder).color(StudioTheme::MUTED));
                    } else {
                        let mut read_only_text = transcript;
                        ui.add_sized(
                            vec2(
                                ui.available_width().max(120.0),
                                (available.y - 16.0).max(140.0),
                            ),
                            TextEdit::multiline(&mut read_only_text)
                                .font(TextStyle::Body)
                                .frame(Frame::NONE)
                                .desired_width(f32::INFINITY),
                        );
                    }
                });
        });
}

/// Format live utterances into selectable, copy-ready plain text.
#[must_use]
pub fn format_transcript(
    utterances: &[TranscriptUtterance],
    show_phonemes: bool,
    show_timestamps: bool,
) -> String {
    let has_multiple_sources = utterances
        .iter()
        .any(|item| item.source == StudioSource::Playback)
        && utterances
            .iter()
            .any(|item| item.source == StudioSource::Microphone);

    let mut out = String::new();
    for utterance in utterances {
        let words = utterance.words.trim();
        let phonemes = utterance.phonemes.trim();
        let primary = if !words.is_empty() {
            words
        } else if !phonemes.is_empty() {
            // In Phonemes-only mode, show phonemes even if the side-by-side toggle is off.
            phonemes
        } else {
            continue;
        };

        if !out.is_empty() {
            out.push('\n');
        }
        if show_timestamps {
            let local_time = utterance.at.with_timezone(&Local).format("%H:%M:%S");
            let _ = write!(out, "[{local_time}] ");
        }
        if has_multiple_sources {
            let _ = write!(out, "{}: ", utterance.source.label());
        }
        out.push_str(primary);

        if show_phonemes && !words.is_empty() && !phonemes.is_empty() {
            let _ = write!(out, "\n  /{phonemes}/");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use std::path::PathBuf;

    fn utterance(source: StudioSource, words: &str, phonemes: &str) -> TranscriptUtterance {
        TranscriptUtterance {
            at: Utc::now(),
            source,
            words: words.to_owned(),
            phonemes: phonemes.to_owned(),
        }
    }

    #[test]
    fn format_transcript_renders_clean_words_and_optional_phonemes() {
        let items = vec![
            utterance(StudioSource::Microphone, "Hello world.", "həˈloʊ wɜːld"),
            utterance(StudioSource::Microphone, "Second line.", "ˈsɛkənd laɪn"),
        ];
        assert_eq!(
            format_transcript(&items, false, false),
            "Hello world.\nSecond line."
        );
        assert_eq!(
            format_transcript(&items, true, false),
            "Hello world.\n  /həˈloʊ wɜːld/\nSecond line.\n  /ˈsɛkənd laɪn/"
        );
    }

    #[test]
    fn format_transcript_falls_back_to_phonemes_in_phoneme_only_mode() {
        let items = vec![utterance(StudioSource::Microphone, "", "həˈloʊ")];
        assert_eq!(format_transcript(&items, false, false), "həˈloʊ");
    }

    #[test]
    fn format_transcript_prefixes_speakers_when_both_sources_present() {
        let items = vec![
            utterance(StudioSource::Microphone, "Hi there", ""),
            utterance(StudioSource::Playback, "Hello back", ""),
        ];
        assert_eq!(
            format_transcript(&items, false, false),
            "Mic: Hi there\nSystem: Hello back"
        );
    }

    #[test]
    fn model_issues_stay_quiet_when_models_are_healthy_and_report_failures() {
        let healthy_diag = DiagnosticsInfo {
            whisper_model: Ok(PathBuf::from("whisper")),
            phone_model: Ok(PathBuf::from("phone")),
            vad_present: true,
            cuda_label: "CUDA".to_owned(),
        };
        let snapshot = LiveSnapshot {
            session: SessionStatus::Live,
            device: None,
            whisper: ModelStatus::Ready { elapsed_ms: 1_000 },
            phone: ModelStatus::Ready { elapsed_ms: 1_200 },
            vad: ModelStatus::Ready { elapsed_ms: 20 },
            loading: None,
            queued_windows: 0,
            levels: Vec::new(),
            speech_active: false,
            vad_probability: Some(0.1),
            utterances: Vec::new(),
        };
        assert_eq!(
            collect_model_issues(&snapshot, &healthy_diag, StudioMode::WordsAndPhonemes),
            Vec::<(String, String)>::new()
        );

        let failed = LiveSnapshot {
            whisper: ModelStatus::Failed("out of VRAM".to_owned()),
            ..snapshot
        };
        let issues = collect_model_issues(&failed, &healthy_diag, StudioMode::WordsAndPhonemes);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].0.contains("Whisper failed"));
    }

    #[test]
    fn utterance_count_label_keeps_constant_width_across_singular_and_plural() {
        assert_eq!(
            format_utterance_count(1).len(),
            format_utterance_count(2).len()
        );
        assert_eq!(
            format_utterance_count(1).len(),
            format_utterance_count(99).len()
        );
        assert_eq!(
            format_utterance_count(1).len(),
            format_utterance_count(100).len()
        );
    }
}
