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
use crate::ui_egui::icons::icon_menu_button;
use crate::ui_egui::session::DeviceInfo;
use crate::ui_egui::session::DiagnosticsInfo;
use crate::ui_egui::session::LevelSample;
use crate::ui_egui::session::ModelStatus;
use crate::ui_egui::session::OverallModelLoadProgress;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::session::StudioData;
use crate::ui_egui::session::StudioMode;
use crate::ui_egui::session::StudioSource;
use crate::ui_egui::session::TranscriptDocument;
use crate::ui_egui::session::TranscriptDocumentId;
use crate::ui_egui::session::TranscriptUtterance;
use crate::ui_egui::session::WaveformBin;
use crate::ui_egui::theme::StudioTheme;
use chrono::Local;
use eframe::egui::Button;
use eframe::egui::Color32;
use eframe::egui::ComboBox;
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
use eframe::egui::scroll_area::ScrollSource;
use eframe::egui::style::ScrollAnimation;
use eframe::egui::vec2;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

/// Fixed slot widths keep dynamic VAD, status, document selector, and buttons from shifting neighbors.
pub const LIVE_STATUS_SLOT_WIDTH: f32 = 120.0;
pub const LIVE_VAD_SLOT_WIDTH: f32 = 76.0;
pub const LIVE_COUNT_SLOT_WIDTH: f32 = 76.0;
pub const COPY_BUTTON_WIDTH: f32 = 96.0;
const DOCUMENT_PICKER_WIDTH: f32 = 132.0;
const NEW_DOCUMENT_BUTTON_WIDTH: f32 = 124.0;
const LOADING_PCT_SLOT_WIDTH: f32 = 40.0;
const TOOLBAR_ROW_HEIGHT: f32 = 20.0;
const DRAG_SCROLL_EDGE_ZONE_PX: f32 = 24.0;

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
    pending_delete: Option<TranscriptDocumentId>,
}

impl Default for LiveTabState {
    fn default() -> Self {
        Self {
            show_vad: true,
            transcript: TranscriptDisplayOptions::default(),
            copied_at: None,
            pending_delete: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DocumentAction {
    None,
    NewDocument,
    Select(TranscriptDocumentId),
    ReturnToLive,
    Delete(TranscriptDocumentId),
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
    waveform_bins: Vec<WaveformBin>,
    speech_active: bool,
    vad_probability: Option<f32>,
    documents: Vec<TranscriptDocument>,
    active_document_id: TranscriptDocumentId,
    viewing_document_id: TranscriptDocumentId,
}

impl LiveSnapshot {
    fn active_document(&self) -> &TranscriptDocument {
        self.documents
            .iter()
            .find(|doc| doc.id == self.active_document_id)
            .or_else(|| self.documents.last())
            .expect("live snapshot always carries at least one document")
    }

    fn viewing_document(&self) -> &TranscriptDocument {
        self.documents
            .iter()
            .find(|doc| doc.id == self.viewing_document_id)
            .unwrap_or_else(|| self.active_document())
    }

    fn is_viewing_active(&self) -> bool {
        self.viewing_document_id == self.active_document_id
    }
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
    let mut action = DocumentAction::None;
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
            waveform_bins: data.waveform_bins.iter().copied().collect(),
            speech_active: data.speech_active,
            vad_probability: data.vad_probability,
            documents: data.documents.clone(),
            active_document_id: data.active_document_id,
            viewing_document_id: data.viewing_document_id,
        }
    };
    if state
        .pending_delete
        .is_some_and(|pending| pending != snapshot.viewing_document_id)
    {
        state.pending_delete = None;
    }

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
            show_transcript_section(ui, &snapshot, state, &mut action);
        });

    if action != DocumentAction::None
        && let Ok(mut data) = studio.lock()
    {
        match action {
            DocumentAction::None => {}
            DocumentAction::NewDocument => {
                data.new_document();
            }
            DocumentAction::Select(id) => {
                data.select_document(id);
            }
            DocumentAction::ReturnToLive => {
                data.return_to_live_document();
            }
            DocumentAction::Delete(id) => {
                data.delete_document(id);
            }
        }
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
    let waveform_height = (ui.available_height() * 0.28).clamp(64.0, 148.0);
    paint_waveform_canvas(
        ui,
        &snapshot.waveform_bins,
        &snapshot.levels,
        snapshot.session == SessionStatus::Live,
        state.show_vad,
        waveform_height,
    );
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
    action: &mut DocumentAction,
) {
    let viewing_doc = snapshot.viewing_document();
    let transcript = format_transcript(
        &viewing_doc.utterances,
        state.transcript.show_phonemes,
        state.transcript.show_timestamps,
    );

    show_transcript_toolbar(ui, snapshot, state, &transcript, action);
    show_document_banner(ui, snapshot, state, action);
    ui.add_space(6.0);
    show_transcript_body(
        ui,
        viewing_doc.id,
        snapshot.is_viewing_active(),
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
    action: &mut DocumentAction,
) {
    let viewing_doc = snapshot.viewing_document();
    let just_copied = state
        .copied_at
        .is_some_and(|at| at.elapsed() < Duration::from_millis(1_500));

    ui.horizontal_wrapped(|ui| {
        ui.strong("Transcript");
        show_document_controls(ui, snapshot, state, action);
        fixed_slot(
            ui,
            LIVE_COUNT_SLOT_WIDTH,
            TOOLBAR_ROW_HEIGHT,
            slot_ltr(),
            |ui| {
                if !viewing_doc.is_empty() {
                    ui.label(
                        RichText::new(format_utterance_count(viewing_doc.line_count()))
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
            let copy_label = if just_copied { "Copied" } else { "Copy all" };
            let copy_fg = if just_copied {
                StudioTheme::SUCCESS
            } else {
                StudioTheme::TEXT
            };
            let copy_tooltip = if transcript.is_empty() {
                "Nothing to copy yet".to_owned()
            } else {
                format!(
                    "Copy all {} from this document, including text scrolled off screen",
                    format_count(viewing_doc.line_count(), "line", "lines")
                )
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
            .on_hover_text(copy_tooltip)
            .clicked()
            {
                ui.ctx().copy_text(transcript.to_owned());
                state.copied_at = Some(Instant::now());
            }
        });
    });
}

fn show_document_controls(
    ui: &mut Ui,
    snapshot: &LiveSnapshot,
    state: &mut LiveTabState,
    action: &mut DocumentAction,
) {
    let viewing_doc = snapshot.viewing_document();
    let active_doc = snapshot.active_document();
    let is_viewing_active = snapshot.is_viewing_active();
    let picker = ComboBox::from_id_salt("live-document-picker")
        .width(DOCUMENT_PICKER_WIDTH)
        .selected_text(viewing_doc.selector_label(is_viewing_active))
        .show_ui(ui, |ui| {
            for doc in snapshot.documents.iter().rev() {
                let doc_is_live = doc.id == snapshot.active_document_id;
                let selected = doc.id == viewing_doc.id;
                if ui
                    .selectable_label(selected, doc.history_label(doc_is_live))
                    .clicked()
                {
                    *action = DocumentAction::Select(doc.id);
                    state.pending_delete = None;
                }
            }
        });
    picker.response.on_hover_text(format!(
        "Switch between live dictation and earlier documents ({} in session)",
        format_count(snapshot.documents.len(), "document", "documents")
    ));

    let can_start_new = !active_doc.is_empty() || !is_viewing_active;
    if icon_label_button(
        ui,
        Icon::Plus,
        "New document",
        StudioTheme::TEXT,
        Some(StudioTheme::PANEL_ALT),
        vec2(NEW_DOCUMENT_BUTTON_WIDTH, 22.0),
        can_start_new,
    )
    .on_hover_text("Start a fresh document. The current transcript stays saved in history.")
    .clicked()
    {
        *action = DocumentAction::NewDocument;
        state.pending_delete = None;
    }

    let can_delete = !viewing_doc.is_empty() || snapshot.documents.len() > 1;
    icon_menu_button(
        ui,
        Icon::MoreHorizontal,
        22.0,
        13.0,
        StudioTheme::MUTED,
        "Document actions",
        |ui| {
            if ui
                .add_enabled(can_delete, Button::new("Delete document..."))
                .clicked()
            {
                state.pending_delete = Some(viewing_doc.id);
                ui.close();
            }
        },
    );
}

fn show_document_banner(
    ui: &mut Ui,
    snapshot: &LiveSnapshot,
    state: &mut LiveTabState,
    action: &mut DocumentAction,
) {
    let viewing_doc = snapshot.viewing_document();
    let is_viewing_active = snapshot.is_viewing_active();
    let confirming_delete = state.pending_delete == Some(viewing_doc.id);

    if confirming_delete {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "Delete Doc {} ({}) permanently?",
                    viewing_doc.sequence,
                    format_count(viewing_doc.line_count(), "line", "lines")
                ))
                .small()
                .strong()
                .color(StudioTheme::WARNING),
            );
            if ui
                .add(
                    Button::new(
                        RichText::new("Confirm delete")
                            .small()
                            .color(StudioTheme::BG),
                    )
                    .fill(StudioTheme::DANGER),
                )
                .clicked()
            {
                *action = DocumentAction::Delete(viewing_doc.id);
                state.pending_delete = None;
            }
            if ui
                .add(Button::new(RichText::new("Cancel").small()))
                .clicked()
            {
                state.pending_delete = None;
            }
        });
    } else if !is_viewing_active {
        let active_doc = snapshot.active_document();
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "Viewing saved Doc {} · live dictation continues in Doc {}",
                    viewing_doc.sequence, active_doc.sequence
                ))
                .small()
                .color(StudioTheme::MUTED),
            );
            if ui
                .add(Button::new(RichText::new("Back to live").small()))
                .clicked()
            {
                *action = DocumentAction::ReturnToLive;
            }
            ui.with_layout(slot_rtl(), |ui| {
                if ui
                    .add(Button::new(
                        RichText::new("Delete...")
                            .small()
                            .color(StudioTheme::DANGER),
                    ))
                    .clicked()
                {
                    state.pending_delete = Some(viewing_doc.id);
                }
            });
        });
    }
}

fn format_utterance_count(count: usize) -> String {
    if count == 1 {
        format!("{count:>3} line ")
    } else {
        format!("{count:>3} lines")
    }
}

/// Compute vertical scroll delta when drag-selecting near or beyond the scroll viewport edges.
///
/// Positive deltas scroll up toward earlier lines; negative deltas scroll down toward later lines.
fn drag_edge_scroll_delta(pointer_y: f32, viewport_top: f32, viewport_bottom: f32, dt: f32) -> f32 {
    if viewport_bottom <= viewport_top || dt <= 0.0 {
        return 0.0;
    }
    let top_trigger = viewport_top + DRAG_SCROLL_EDGE_ZONE_PX;
    let bottom_trigger = viewport_bottom - DRAG_SCROLL_EDGE_ZONE_PX;
    if pointer_y < top_trigger {
        let depth = (top_trigger - pointer_y).max(0.0);
        let speed = (140.0 + depth * 9.0).min(1_400.0);
        speed * dt
    } else if pointer_y > bottom_trigger {
        let depth = (pointer_y - bottom_trigger).max(0.0);
        let speed = (140.0 + depth * 9.0).min(1_400.0);
        -speed * dt
    } else {
        0.0
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "transcript body renders a read-only projection of live session and document state"
)]
fn show_transcript_body(
    ui: &mut Ui,
    document_id: TranscriptDocumentId,
    is_viewing_active: bool,
    session: SessionStatus,
    models_loading: bool,
    queued_windows: usize,
    transcript: &str,
    auto_scroll: bool,
) {
    let edit_id = ui.make_persistent_id(("live-transcript-text", document_id.get()));
    let dragging_text = ui.is_being_dragged(edit_id);
    let has_text_selection = TextEdit::load_state(ui.ctx(), edit_id)
        .and_then(|edit_state| edit_state.cursor.char_range())
        .is_some_and(|range| range.primary != range.secondary);
    let effective_stick_to_bottom =
        auto_scroll && is_viewing_active && !dragging_text && !has_text_selection;

    Frame::new()
        .fill(StudioTheme::BG)
        .stroke(Stroke::new(1.0, StudioTheme::BORDER))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            let available = ui.available_size();
            ScrollArea::vertical()
                .id_salt(("live-transcript-scroll", document_id.get()))
                .scroll_source(ScrollSource::SCROLL_BAR | ScrollSource::MOUSE_WHEEL)
                .stick_to_bottom(effective_stick_to_bottom)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if transcript.is_empty() {
                        ui.add_space(12.0);
                        let placeholder = if is_viewing_active {
                            match session {
                                SessionStatus::Idle => {
                                    "Press Start and speak into your microphone."
                                }
                                SessionStatus::Starting => "Opening microphone...",
                                SessionStatus::Live if models_loading && queued_windows > 0 => {
                                    "Speech captured. Transcribing as soon as models finish loading..."
                                }
                                SessionStatus::Live if models_loading => {
                                    "Listening. Early speech is buffered while models load."
                                }
                                SessionStatus::Live => "Listening...",
                                SessionStatus::Draining => "Finishing queued audio...",
                            }
                        } else {
                            "This saved document is empty."
                        };
                        ui.label(RichText::new(placeholder).color(StudioTheme::MUTED));
                    } else {
                        let mut read_only_text = transcript;
                        let min_size = vec2(
                            ui.available_width().max(120.0),
                            (available.y - 16.0).max(80.0),
                        );
                        let output = TextEdit::multiline(&mut read_only_text)
                            .id(edit_id)
                            .font(TextStyle::Body)
                            .frame(Frame::NONE)
                            .desired_width(f32::INFINITY)
                            .min_size(min_size)
                            .show(ui);
                        if ui.is_being_dragged(output.response.id)
                            && let Some(pointer_pos) = ui.ctx().input(|input| {
                                input
                                    .pointer
                                    .latest_pos()
                                    .or_else(|| input.pointer.interact_pos())
                            })
                        {
                            let viewport = ui.clip_rect();
                            let dt = ui.ctx().input(|input| input.stable_dt).clamp(0.001, 0.05);
                            let scroll_y = drag_edge_scroll_delta(
                                pointer_pos.y,
                                viewport.top(),
                                viewport.bottom(),
                                dt,
                            );
                            if scroll_y != 0.0 {
                                ui.scroll_with_delta_animation(
                                    vec2(0.0, scroll_y),
                                    ScrollAnimation::none(),
                                );
                                ui.ctx().request_repaint();
                            }
                        }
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
        let default_studio = StudioData::default();
        let snapshot = LiveSnapshot {
            session: SessionStatus::Live,
            device: None,
            whisper: ModelStatus::Ready { elapsed_ms: 1_000 },
            phone: ModelStatus::Ready { elapsed_ms: 1_200 },
            vad: ModelStatus::Ready { elapsed_ms: 20 },
            loading: None,
            queued_windows: 0,
            levels: Vec::new(),
            waveform_bins: Vec::new(),
            speech_active: false,
            vad_probability: Some(0.1),
            documents: default_studio.documents,
            active_document_id: default_studio.active_document_id,
            viewing_document_id: default_studio.viewing_document_id,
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

    #[test]
    fn drag_edge_scroll_scrolls_up_at_top_down_at_bottom_and_stays_still_in_middle() {
        let top = 100.0;
        let bottom = 500.0;
        assert_eq!(drag_edge_scroll_delta(300.0, top, bottom, 0.016), 0.0);
        let up_near = drag_edge_scroll_delta(110.0, top, bottom, 0.016);
        let up_outside = drag_edge_scroll_delta(60.0, top, bottom, 0.016);
        assert!(up_near > 0.0);
        assert!(up_outside > up_near);

        let down_near = drag_edge_scroll_delta(490.0, top, bottom, 0.016);
        let down_outside = drag_edge_scroll_delta(540.0, top, bottom, 0.016);
        assert!(down_near < 0.0);
        assert!(down_outside < down_near);
    }

    #[test]
    fn copy_all_formats_entire_long_document_including_offscreen_lines() {
        let items: Vec<TranscriptUtterance> = (1..=120)
            .map(|index| {
                utterance(
                    StudioSource::Microphone,
                    &format!("Line {index}"),
                    &format!("laɪn {index}"),
                )
            })
            .collect();
        let full_text = format_transcript(&items, false, true);
        let lines: Vec<&str> = full_text.lines().collect();
        assert_eq!(lines.len(), 120);
        assert!(lines[0].ends_with("Line 1"));
        assert!(lines[119].ends_with("Line 120"));
    }
}
