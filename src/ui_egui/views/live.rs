//! Clean default landing view: model readiness, live waveform, and copyable transcript.

use super::waveforms::paint_waveform_canvas;
use crate::ui_egui::icons::Icon;
use crate::ui_egui::icons::icon_label_button;
use crate::ui_egui::session::DeviceInfo;
use crate::ui_egui::session::DiagnosticsInfo;
use crate::ui_egui::session::LevelSample;
use crate::ui_egui::session::ModelStatus;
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
use eframe::egui::RichText;
use eframe::egui::ScrollArea;
use eframe::egui::Sense;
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
    levels: Vec<LevelSample>,
    speech_active: bool,
    vad_probability: f32,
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
            levels: data.levels.iter().cloned().collect(),
            speech_active: data.speech_active,
            vad_probability: data.vad_probability,
            utterances: data.utterances.clone(),
        }
    };

    show_model_status_bar(ui, &snapshot, diagnostics, mode);
    ui.add_space(6.0);
    show_waveform_card(ui, &snapshot, state);
    ui.add_space(6.0);
    show_transcript_card(ui, &snapshot, state, &mut clear_requested);

    if clear_requested && let Ok(mut data) = studio.lock() {
        data.clear_transcript();
    }
}

fn show_model_status_bar(
    ui: &mut Ui,
    snapshot: &LiveSnapshot,
    diagnostics: &DiagnosticsInfo,
    mode: StudioMode,
) {
    Frame::new()
        .fill(StudioTheme::PANEL_ALT)
        .stroke(Stroke::new(1.0, StudioTheme::BORDER))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("MODELS")
                        .small()
                        .strong()
                        .color(StudioTheme::MUTED),
                );
                let whisper_enabled =
                    matches!(mode, StudioMode::Words | StudioMode::WordsAndPhonemes);
                let phone_enabled =
                    matches!(mode, StudioMode::Phonemes | StudioMode::WordsAndPhonemes);
                model_badge(
                    ui,
                    "Whisper CUDA",
                    &snapshot.whisper,
                    diagnostics.whisper_model.is_ok(),
                    whisper_enabled,
                    snapshot.session,
                    match &diagnostics.whisper_model {
                        Ok(path) => format!("Model path: {}", path.display()),
                        Err(error) => error.clone(),
                    },
                );
                ui.separator();
                model_badge(
                    ui,
                    "PhoneticXeus",
                    &snapshot.phone,
                    diagnostics.phone_model.is_ok(),
                    phone_enabled,
                    snapshot.session,
                    match &diagnostics.phone_model {
                        Ok(path) => format!("Phone model path: {}", path.display()),
                        Err(error) => error.clone(),
                    },
                );
                ui.separator();
                model_badge(
                    ui,
                    "Silero VAD",
                    &snapshot.vad,
                    diagnostics.vad_present,
                    true,
                    snapshot.session,
                    if diagnostics.vad_present {
                        "Silero 16 kHz voice-activity detector found in the Whisper model folder"
                            .to_owned()
                    } else {
                        "Silero VAD weights not found; fixed-duration windows will be used"
                            .to_owned()
                    },
                );
                ui.separator();
                if let Some(device) = &snapshot.device {
                    ui.label(
                        RichText::new(format!(
                            "{} · {} Hz · {} ch",
                            device.name, device.sample_rate_hz, device.channels
                        ))
                        .small()
                        .color(StudioTheme::MUTED),
                    );
                } else {
                    ui.label(
                        RichText::new(session_hint(snapshot.session))
                            .small()
                            .color(StudioTheme::MUTED),
                    );
                }
            });
        });
}

fn model_badge(
    ui: &mut Ui,
    name: &str,
    runtime: &ModelStatus,
    on_disk: bool,
    enabled_in_mode: bool,
    session: SessionStatus,
    tooltip: String,
) {
    let (label, color, detail) = resolve_model_display(runtime, on_disk, enabled_in_mode, session);
    let hover = if let Some(detail) = detail {
        format!("{detail}\n{tooltip}")
    } else {
        tooltip
    };
    let response = ui
        .horizontal(|ui| {
            let (dot_rect, _) = ui.allocate_exact_size(vec2(8.0, 12.0), Sense::hover());
            ui.painter().circle_filled(dot_rect.center(), 3.5, color);
            ui.label(
                RichText::new(name)
                    .small()
                    .strong()
                    .color(StudioTheme::TEXT),
            );
            ui.label(RichText::new(label).small().color(color));
        })
        .response;
    response.on_hover_text(hover);
}

fn resolve_model_display(
    runtime: &ModelStatus,
    on_disk: bool,
    enabled_in_mode: bool,
    session: SessionStatus,
) -> (String, Color32, Option<String>) {
    match runtime {
        ModelStatus::Loading => ("loading...".to_owned(), StudioTheme::ACCENT, None),
        ModelStatus::Transcribing => ("active".to_owned(), StudioTheme::ACCENT, None),
        ModelStatus::Ready { elapsed_ms } => {
            #[expect(
                clippy::cast_precision_loss,
                reason = "model load duration displayed with one decimal place"
            )]
            let secs = *elapsed_ms as f32 / 1000.0;
            (format!("ready ({secs:.1}s)"), StudioTheme::SUCCESS, None)
        }
        ModelStatus::Idle => ("ready".to_owned(), StudioTheme::SUCCESS, None),
        ModelStatus::Failed(error) => (
            "failed".to_owned(),
            StudioTheme::DANGER,
            Some(error.clone()),
        ),
        ModelStatus::Unknown => {
            if !enabled_in_mode {
                ("off".to_owned(), StudioTheme::MUTED, None)
            } else if !on_disk {
                ("missing".to_owned(), StudioTheme::DANGER, None)
            } else if session.is_active() {
                ("standby".to_owned(), StudioTheme::MUTED, None)
            } else {
                ("ready on disk".to_owned(), StudioTheme::SUCCESS, None)
            }
        }
    }
}

fn session_hint(session: SessionStatus) -> &'static str {
    match session {
        SessionStatus::Idle => "Press Start to load models and begin live transcription",
        SessionStatus::Starting => "Loading models and opening microphone...",
        SessionStatus::Live => "Live session active",
        SessionStatus::Draining => "Stopping capture and draining queued audio...",
    }
}

fn show_waveform_card(ui: &mut Ui, snapshot: &LiveSnapshot, state: &mut LiveTabState) {
    Frame::new()
        .fill(StudioTheme::PANEL_ALT)
        .stroke(Stroke::new(1.0, StudioTheme::BORDER))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Microphone Waveform");
                ui.separator();
                ui.checkbox(&mut state.show_vad, "VAD overlay");
                ui.with_layout(
                    eframe::egui::Layout::right_to_left(eframe::egui::Align::Center),
                    |ui| {
                        let (status_text, status_color) = match snapshot.session {
                            SessionStatus::Idle => ("Idle", StudioTheme::MUTED),
                            SessionStatus::Starting => ("Loading models...", StudioTheme::ACCENT),
                            SessionStatus::Draining => ("Draining...", StudioTheme::WARNING),
                            SessionStatus::Live if snapshot.speech_active => {
                                ("Speech detected", StudioTheme::SPEECH)
                            }
                            SessionStatus::Live => ("Listening", StudioTheme::SUCCESS),
                        };
                        ui.label(
                            RichText::new(status_text)
                                .small()
                                .strong()
                                .color(status_color),
                        );
                        if snapshot.session == SessionStatus::Live {
                            ui.label(
                                RichText::new(format!(
                                    "VAD {:3.0}%",
                                    (snapshot.vad_probability * 100.0).clamp(0.0, 100.0)
                                ))
                                .monospace()
                                .small()
                                .color(StudioTheme::MUTED),
                            );
                        }
                    },
                );
            });
            ui.add_space(4.0);
            paint_waveform_canvas(ui, &snapshot.levels, state.show_vad, 148.0);
        });
}

fn show_transcript_card(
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

    Frame::new()
        .fill(StudioTheme::PANEL_ALT)
        .stroke(Stroke::new(1.0, StudioTheme::BORDER))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            show_transcript_toolbar(ui, snapshot, state, &transcript, clear_requested);
            ui.add_space(6.0);
            show_transcript_body(
                ui,
                snapshot.session,
                &transcript,
                state.transcript.auto_scroll,
            );
        });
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
        ui.strong("Live Transcript");
        ui.label(
            RichText::new(format!("{} utterance(s)", snapshot.utterances.len()))
                .small()
                .color(StudioTheme::MUTED),
        );
        ui.separator();
        ui.checkbox(&mut state.transcript.show_phonemes, "Show phonemes (IPA)");
        ui.checkbox(&mut state.transcript.show_timestamps, "Timestamps");
        ui.checkbox(&mut state.transcript.auto_scroll, "Auto-scroll");
        ui.with_layout(
            eframe::egui::Layout::right_to_left(eframe::egui::Align::Center),
            |ui| {
                if ui
                    .add_enabled(
                        !snapshot.utterances.is_empty(),
                        eframe::egui::Button::new("Clear"),
                    )
                    .clicked()
                {
                    *clear_requested = true;
                }
                let copy_label = if just_copied { "Copied!" } else { "Copy" };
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
                    Some(StudioTheme::PANEL),
                    vec2(74.0, 22.0),
                    !transcript.is_empty(),
                )
                .clicked()
                {
                    ui.ctx().copy_text(transcript.to_owned());
                    state.copied_at = Some(Instant::now());
                }
            },
        );
    });
}

fn show_transcript_body(ui: &mut Ui, session: SessionStatus, transcript: &str, auto_scroll: bool) {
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
                            SessionStatus::Idle => {
                                "Click Start above and speak into your microphone. Recognized text will appear here so you can select and copy it directly."
                            }
                            SessionStatus::Starting => {
                                "Loading models and preparing audio capture..."
                            }
                            SessionStatus::Live => {
                                "Listening... speak into your microphone to see live transcription here."
                            }
                            SessionStatus::Draining => "Draining remaining captured audio...",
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
    fn model_display_reports_disk_readiness_before_start() {
        let (label, color, _) =
            resolve_model_display(&ModelStatus::Unknown, true, true, SessionStatus::Idle);
        assert_eq!(label, "ready on disk");
        assert_eq!(color, StudioTheme::SUCCESS);

        let (label, color, _) =
            resolve_model_display(&ModelStatus::Loading, true, true, SessionStatus::Starting);
        assert_eq!(label, "loading...");
        assert_eq!(color, StudioTheme::ACCENT);

        let (label, color, _) =
            resolve_model_display(&ModelStatus::Unknown, false, true, SessionStatus::Idle);
        assert_eq!(label, "missing");
        assert_eq!(color, StudioTheme::DANGER);
    }
}
