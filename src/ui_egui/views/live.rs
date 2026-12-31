//! Calm default landing view: live waveform and copyable transcript.

use super::fixed_slot;
use super::format_count;
use super::live_view_action::LiveViewAction;
use super::slot_ltr;
use super::slot_rtl;
use super::waveforms::WaveformCanvasOptions;
use super::waveforms::paint_waveform_canvas;
use crate::composition::TimedSpeechSegment;
use crate::composition::compose_interwoven_with_timestamps;
use crate::live_microphone::write_plain_utterance;
use crate::transcript::TranscriptTextMode;
use crate::ui_egui::dot_delivery_cursor::DotDeliveryCursor;
use crate::ui_egui::icons::Icon;
use crate::ui_egui::icons::icon_label_button;
use crate::ui_egui::icons::icon_menu_button;
use crate::ui_egui::session::DiagnosticsInfo;
use crate::ui_egui::session::LevelSample;
use crate::ui_egui::session::ModelStatus;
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
use eframe::egui::Align;
use eframe::egui::Button;
use eframe::egui::ComboBox;
use eframe::egui::CornerRadius;
use eframe::egui::CursorIcon;
use eframe::egui::Frame;
use eframe::egui::Label;
use eframe::egui::Layout;
use eframe::egui::Margin;
use eframe::egui::RichText;
use eframe::egui::ScrollArea;
use eframe::egui::Sense;
use eframe::egui::Stroke;
use eframe::egui::TextEdit;
use eframe::egui::TextStyle;
use eframe::egui::Ui;
use eframe::egui::scroll_area::ScrollSource;
use eframe::egui::style::ScrollAnimation;
use eframe::egui::vec2;
use std::fmt::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

/// Fixed slot widths keep dynamic counts, document selector, and buttons from shifting neighbors.
pub const LIVE_COUNT_SLOT_WIDTH: f32 = 76.0;
pub const COPY_BUTTON_WIDTH: f32 = 96.0;
const DOCUMENT_PICKER_WIDTH: f32 = 132.0;
const NEW_DOCUMENT_BUTTON_WIDTH: f32 = 124.0;
const TOOLBAR_ROW_HEIGHT: f32 = 20.0;
const PATH_TAG_SLOT_WIDTH: f32 = 58.0;
const PATH_COPIED_SLOT_WIDTH: f32 = 50.0;
const PATH_ROW_HEIGHT: f32 = 18.0;
const COPY_FEEDBACK_DURATION: Duration = Duration::from_millis(1_500);
const DRAG_SCROLL_EDGE_ZONE_PX: f32 = 24.0;

/// Display options for the live transcript text area.
#[derive(Debug)]
pub struct TranscriptDisplayOptions {
    pub text_mode: TranscriptTextMode,
    pub show_timestamps: bool,
    pub auto_scroll: bool,
}

impl Default for TranscriptDisplayOptions {
    fn default() -> Self {
        Self {
            text_mode: TranscriptTextMode::WordsAndIpa,
            show_timestamps: false,
            auto_scroll: true,
        }
    }
}

/// State owned by the Live landing view.
#[derive(Debug)]
pub struct LiveViewState {
    pub show_vad: bool,
    pub transcript: TranscriptDisplayOptions,
    copied_at: Option<Instant>,
    copied_plain_path_at: Option<Instant>,
    copied_detailed_path_at: Option<Instant>,
    pending_delete: Option<TranscriptDocumentId>,
    pub(crate) appendix: super::appendix::Editor,
}

impl Default for LiveViewState {
    fn default() -> Self {
        Self {
            show_vad: true,
            transcript: TranscriptDisplayOptions::default(),
            copied_at: None,
            copied_plain_path_at: None,
            copied_detailed_path_at: None,
            pending_delete: None,
            appendix: super::appendix::Editor::default(),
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

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent session indicators are copied under one lock before rendering"
)]
struct LiveSnapshot {
    remote_finals: bool,
    word_previews: [String; 2],
    saving_text: Option<String>,
    engine: crate::speech::SpeechEngine,
    session: SessionStatus,
    whisper: ModelStatus,
    phone: ModelStatus,
    vad: ModelStatus,
    models_loading: bool,
    queued_windows: usize,
    levels: Vec<LevelSample>,
    waveform_bins: Vec<WaveformBin>,
    documents: Vec<TranscriptDocument>,
    active_document_id: TranscriptDocumentId,
    viewing_document_id: TranscriptDocumentId,
    active_plain_transcript: Option<PathBuf>,
    active_detailed_transcript: Option<PathBuf>,
    dot_cursor: DotDeliveryCursor,
    is_private: bool,
    appendix_storage: Option<&'static str>,
    listen_only_in_overlay: bool,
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

fn show_model_issues(
    ui: &mut Ui,
    snapshot: &LiveSnapshot,
    diagnostics: &DiagnosticsInfo,
    mode: StudioMode,
) {
    let colors = StudioTheme::for_ui(ui);
    let issues = collect_model_issues(snapshot, diagnostics, mode);
    if !issues.is_empty() {
        for (summary, detail) in issues {
            ui.colored_label(colors.danger, summary)
                .on_hover_text(detail);
        }
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);
    }
}

fn show_saving_text(ui: &mut Ui, snapshot: &LiveSnapshot) {
    if snapshot.is_viewing_active()
        && let Some(text) = &snapshot.saving_text
        && !text.is_empty()
    {
        ui.horizontal_wrapped(|ui| {
            ui.strong("Recognized · saving");
            ui.label(text);
        });
    }
}

/// Render the calm Live landing view and return any requested external or Dot replay action.
#[expect(
    clippy::too_many_arguments,
    reason = "Live view projects independent session, diagnostic, mode, and Dot readiness flags"
)]
pub fn show(
    ui: &mut Ui,
    state: &mut LiveViewState,
    studio: &Arc<Mutex<StudioData>>,
    diagnostics: &DiagnosticsInfo,
    mode: StudioMode,
    listen_only_in_overlay: bool,
    dot_ready: bool,
    dot_armed: bool,
) -> Option<LiveViewAction> {
    let colors = StudioTheme::for_ui(ui);
    let mut action = DocumentAction::None;
    let snapshot = {
        let Ok(data) = studio.lock() else {
            ui.colored_label(colors.danger, "Studio state is unavailable.");
            return None;
        };
        LiveSnapshot {
            session: data.session,
            remote_finals: data.remote_finals,
            word_previews: data.word_previews.clone(),
            saving_text: data.saving_text.as_ref().map(|(_, text)| text.clone()),
            engine: data.word_engine,
            whisper: data.whisper.clone(),
            phone: data.phone.clone(),
            vad: data.vad.clone(),
            models_loading: data.overall_loading_progress().is_some(),
            queued_windows: data.queue.queued_windows,
            levels: data.levels.iter().cloned().collect(),
            waveform_bins: data.waveform_bins.iter().copied().collect(),
            documents: data.documents.clone(),
            active_document_id: data.active_document_id,
            viewing_document_id: data.viewing_document_id,
            active_plain_transcript: data.active_transcript.clone(),
            active_detailed_transcript: data.active_detailed_transcript.clone(),
            dot_cursor: data.dot_delivery_cursor(),
            is_private: data.is_private(),
            appendix_storage: data.viewed_appendix_storage(),
            listen_only_in_overlay,
        }
    };
    if state
        .pending_delete
        .is_some_and(|pending| pending != snapshot.viewing_document_id)
    {
        state.pending_delete = None;
    }

    ui.set_min_size(ui.available_size());
    show_model_issues(ui, &snapshot, diagnostics, mode);
    show_waveform_section(ui, &snapshot, state.show_vad);
    show_saving_text(ui, &snapshot);
    if snapshot.is_viewing_active()
        && snapshot.session == SessionStatus::Live
        && !matches!(state.transcript.text_mode, TranscriptTextMode::IpaOnly)
    {
        if snapshot.remote_finals {
            ui.label("Using a separate local model host. Each phrase appears after the pause.");
        }
        for (source, draft) in ["Mic", "Playback"].into_iter().zip(&snapshot.word_previews) {
            if !draft.is_empty() {
                ui.add(
                    eframe::egui::Label::new(
                        RichText::new(format!("{source} draft   {draft}")).italics(),
                    )
                    .truncate(),
                )
                .on_hover_text("Local draft. Only finalized speech goes into the transcript.");
            }
        }
    }
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(6.0);
    let view_action = show_transcript_section(
        ui,
        &snapshot,
        state,
        dot_ready,
        dot_armed,
        &mut action,
        studio,
    );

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
    view_action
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
                issues.push((
                    format!("{} failed: {error}", snapshot.engine.label()),
                    error.clone(),
                ));
            }
            ModelStatus::Unknown if diagnostics.word_model.is_err() => {
                if let Err(error) = &diagnostics.word_model {
                    issues.push((
                        format!("{} model missing", diagnostics.word_engine.label()),
                        error.clone(),
                    ));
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

fn show_waveform_section(ui: &mut Ui, snapshot: &LiveSnapshot, show_vad: bool) {
    let waveform_height = (ui.available_height() * 0.18).clamp(52.0, 96.0);
    let empty_hint = match snapshot.session {
        SessionStatus::Starting => Some("Opening microphone..."),
        SessionStatus::Live => Some("Waiting for audio..."),
        SessionStatus::Idle | SessionStatus::Draining => None,
    };
    paint_waveform_canvas(
        ui,
        &snapshot.waveform_bins,
        &snapshot.levels,
        WaveformCanvasOptions {
            is_live: snapshot.session == SessionStatus::Live,
            show_vad,
            height: waveform_height,
            show_corner_labels: false,
            empty_hint,
        },
    );
}

fn show_transcript_section(
    ui: &mut Ui,
    snapshot: &LiveSnapshot,
    state: &mut LiveViewState,
    dot_ready: bool,
    dot_armed: bool,
    action: &mut DocumentAction,
    studio: &Arc<Mutex<StudioData>>,
) -> Option<LiveViewAction> {
    let mut view_action = None;
    let viewing_doc = snapshot.viewing_document();
    let segments = format_transcript_segments(
        &viewing_doc.utterances,
        state.transcript.text_mode,
        state.transcript.show_timestamps,
    );
    let speech_only =
        compose_interwoven_with_timestamps(&segments, &[], state.transcript.show_timestamps);
    let combined = compose_interwoven_with_timestamps(
        &segments,
        viewing_doc.appendix.entries(),
        state.transcript.show_timestamps,
    );
    show_transcript_toolbar(ui, snapshot, state, &combined, action);
    show_document_banner(ui, snapshot, state, action);
    show_active_transcript_paths(ui, snapshot, state, &mut view_action);
    show_dot_delivery_cursor(ui, snapshot, dot_ready, dot_armed, &mut view_action);
    let editable = snapshot.is_viewing_active() && snapshot.appendix_storage.is_some();
    let block_count = viewing_doc.appendix.non_empty_entry_count();
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("History")
            .on_hover_text("Browse saved sessions and messages (Ctrl+9)")
            .clicked()
        {
            view_action = Some(LiveViewAction::History);
        }
        let label = if state.appendix.visible && editable {
            "Hide appendix"
        } else if viewing_doc.appendix.is_empty() {
            "Add appendix"
        } else {
            "Edit appendix"
        };
        if ui
            .add_enabled(editable, Button::new(label))
            .on_hover_text(
                "Add timestamped typed notes or links to this document. Interwoven chronologically on copy/submit, never queued for Dot.",
            )
            .clicked()
        {
            state.appendix.visible = !state.appendix.visible;
            state.appendix.focus = state.appendix.visible;
        }
        if !state.appendix.visible || !editable {
            if block_count > 0 {
                ui.weak(format!(
                    "{} interwoven in Copy all",
                    format_count(block_count, "typed block", "typed blocks")
                ));
            }
            if let Some(storage) = snapshot.appendix_storage {
                super::appendix::report_storage(ui, storage);
            }
        }
    });
    let editing = state.appendix.visible && editable;
    if editing {
        let editor_height = if viewing_doc.appendix.entries().len() > 1 {
            156.0
        } else {
            98.0
        };
        state
            .appendix
            .show(ui, studio, viewing_doc.appendix.id, editor_height);
    }
    ui.add_space(6.0);
    let empty_placeholder = transcript_empty_placeholder(
        snapshot,
        !viewing_doc.utterances.is_empty(),
        state.transcript.text_mode,
    );
    show_transcript_body(
        ui,
        viewing_doc.id,
        snapshot.is_viewing_active(),
        empty_placeholder,
        if editing { &speech_only } else { &combined },
        state.transcript.auto_scroll,
    );
    view_action
}

fn transcript_empty_placeholder(
    snapshot: &LiveSnapshot,
    has_utterances: bool,
    text_mode: TranscriptTextMode,
) -> &'static str {
    if has_utterances && matches!(text_mode, TranscriptTextMode::IpaOnly) {
        return "No IPA phonemes recorded in this document. Switch recognition mode to Words + Phonemes or Phonemes, or choose Words.";
    }
    if snapshot.is_viewing_active() {
        match snapshot.session {
            SessionStatus::Idle if snapshot.listen_only_in_overlay => {
                "Privacy mode: microphone opens only while the dictation overlay is active."
            }
            SessionStatus::Idle => "Press Start and speak into your microphone.",
            SessionStatus::Starting => "Opening microphone...",
            SessionStatus::Live if snapshot.models_loading && snapshot.queued_windows > 0 => {
                "Speech captured. Transcribing as soon as models finish loading..."
            }
            SessionStatus::Live if snapshot.models_loading => {
                "Listening. Early speech is buffered while models load."
            }
            SessionStatus::Live => "Listening...",
            SessionStatus::Draining => "Finishing queued audio...",
        }
    } else {
        "This saved document is empty."
    }
}

fn show_active_transcript_paths(
    ui: &mut Ui,
    snapshot: &LiveSnapshot,
    state: &mut LiveViewState,
    view_action: &mut Option<LiveViewAction>,
) {
    let colors = StudioTheme::for_ui(ui);
    if snapshot.active_plain_transcript.is_none() && snapshot.active_detailed_transcript.is_none() {
        return;
    }
    ui.add_space(4.0);
    Frame::new()
        .fill(colors.bg)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if let Some(plain) = &snapshot.active_plain_transcript {
                show_transcript_path_row(
                    ui,
                    "Plain",
                    plain,
                    &mut state.copied_plain_path_at,
                    view_action,
                );
            }
            if let Some(detailed) = &snapshot.active_detailed_transcript {
                show_transcript_path_row(
                    ui,
                    "Detailed",
                    detailed,
                    &mut state.copied_detailed_path_at,
                    view_action,
                );
            }
        });
}

fn show_transcript_path_row(
    ui: &mut Ui,
    role_label: &str,
    path: &Path,
    copied_at: &mut Option<Instant>,
    view_action: &mut Option<LiveViewAction>,
) {
    let colors = StudioTheme::for_ui(ui);
    let just_copied = copied_at.is_some_and(|at| at.elapsed() < COPY_FEEDBACK_DURATION);
    let path_text = path.display().to_string();
    let spacing = ui.spacing().item_spacing.x;
    let available = ui.available_width();
    let path_width =
        (available - PATH_TAG_SLOT_WIDTH - PATH_COPIED_SLOT_WIDTH - spacing * 2.0).max(80.0);

    ui.horizontal(|ui| {
        fixed_slot(ui, PATH_TAG_SLOT_WIDTH, PATH_ROW_HEIGHT, slot_ltr(), |ui| {
            ui.label(
                RichText::new(role_label)
                    .small()
                    .strong()
                    .color(colors.muted),
            );
        });
        ui.allocate_ui_with_layout(
            vec2(path_width, PATH_ROW_HEIGHT),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.set_min_width(path_width);
                ui.set_max_width(path_width);
                let response = ui
                    .add(
                        Label::new(
                            RichText::new(&path_text)
                                .monospace()
                                .small()
                                .color(colors.text),
                        )
                        .wrap()
                        .sense(Sense::click()),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text("Click to copy path · Right-click for actions");
                if response.clicked() {
                    ui.ctx().copy_text(path_text.clone());
                    *copied_at = Some(Instant::now());
                    ui.ctx().request_repaint_after(COPY_FEEDBACK_DURATION);
                }
                response.context_menu(|ui| {
                    if ui.button("Copy path").clicked() {
                        ui.ctx().copy_text(path_text.clone());
                        *copied_at = Some(Instant::now());
                        ui.ctx().request_repaint_after(COPY_FEEDBACK_DURATION);
                        ui.close();
                    }
                    if ui.button("Open in Explorer").clicked() {
                        *view_action = Some(LiveViewAction::OpenPathInExplorer(path.to_path_buf()));
                        ui.close();
                    }
                    if ui.button("Open in VS Code").clicked() {
                        *view_action = Some(LiveViewAction::OpenPathInVsCode(path.to_path_buf()));
                        ui.close();
                    }
                });
            },
        );
        fixed_slot(
            ui,
            PATH_COPIED_SLOT_WIDTH,
            PATH_ROW_HEIGHT,
            slot_rtl(),
            |ui| {
                if just_copied {
                    ui.label(
                        RichText::new("Copied")
                            .small()
                            .strong()
                            .color(colors.success),
                    );
                }
            },
        );
    });
}

fn show_dot_delivery_cursor(
    ui: &mut Ui,
    snapshot: &LiveSnapshot,
    dot_ready: bool,
    dot_armed: bool,
    view_action: &mut Option<LiveViewAction>,
) {
    let colors = StudioTheme::for_ui(ui);
    if !cfg!(feature = "dot") || snapshot.is_private || !snapshot.dot_cursor.is_visible(dot_armed) {
        return;
    }
    let cursor = &snapshot.dot_cursor;
    let color = if cursor.has_unsent() {
        colors.warning
    } else if cursor.in_flight_count > 0 || cursor.queued_count > 0 {
        colors.accent
    } else if cursor.delivered_count > 0 {
        colors.success
    } else {
        colors.muted
    };

    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(cursor.summary_text())
                .small()
                .strong()
                .color(color),
        )
        .on_hover_text(cursor.detail_tooltip());
        if cursor.has_unsent() {
            let replay = ui
                .add_enabled(
                    dot_ready,
                    Button::new(RichText::new("Replay unsent to Dot").small()),
                )
                .on_hover_text("Send unsent/missed microphone utterances to Dot in order")
                .on_disabled_hover_text(
                    "Connect and verify Dot in Settings to replay unsent utterances",
                );
            if replay.clicked() {
                *view_action = Some(LiveViewAction::ReplayUnsentToDot);
            }
        }
    });
}

fn show_transcript_toolbar(
    ui: &mut Ui,
    snapshot: &LiveSnapshot,
    state: &mut LiveViewState,
    transcript: &str,
    action: &mut DocumentAction,
) {
    let colors = StudioTheme::for_ui(ui);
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
                        RichText::new(if viewing_doc.utterances.is_empty() {
                            "Typed".to_owned()
                        } else {
                            format_utterance_count(viewing_doc.line_count())
                        })
                        .monospace()
                        .small()
                        .color(colors.muted),
                    );
                }
            },
        );
        ui.separator();
        // Reserve the full segment before choosing a row. A nested horizontal
        // otherwise starts in the remaining space and overflows at 150% DPI.
        fixed_slot(ui, 222.0, TOOLBAR_ROW_HEIGHT, slot_ltr(), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for mode in TranscriptTextMode::ALL {
                let tooltip = match mode {
                    TranscriptTextMode::Words => "Show and copy spoken English words only",
                    TranscriptTextMode::WordsAndIpa => {
                        "Show and copy English words with IPA phonemes"
                    }
                    TranscriptTextMode::IpaOnly => {
                        "Show and copy IPA phonemes only (omits English words)"
                    }
                };
                ui.selectable_value(&mut state.transcript.text_mode, mode, mode.studio_label())
                    .on_hover_text(tooltip);
            }
        });
        ui.checkbox(&mut state.transcript.show_timestamps, "Timestamps");
        ui.checkbox(&mut state.transcript.auto_scroll, "Auto-scroll");
        ui.checkbox(&mut state.show_vad, "VAD overlay")
            .on_hover_text("Show speech activity curve on the waveform");
        let copy_width = ui.available_width().max(COPY_BUTTON_WIDTH);
        fixed_slot(ui, copy_width, TOOLBAR_ROW_HEIGHT, slot_rtl(), |ui| {
            let copy_label = if just_copied { "Copied" } else { "Copy all" };
            let copy_fg = if just_copied {
                colors.success
            } else {
                colors.text
            };
            let copy_tooltip = if transcript.is_empty() {
                "Nothing to copy yet".to_owned()
            } else if !viewing_doc.appendix.is_empty() {
                "Copy the entire document with timestamped appendix blocks interwoven chronologically"
                    .to_owned()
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
                Some(colors.panel_alt),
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
    state: &mut LiveViewState,
    action: &mut DocumentAction,
) {
    let colors = StudioTheme::for_ui(ui);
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
        colors.text,
        Some(colors.panel_alt),
        vec2(NEW_DOCUMENT_BUTTON_WIDTH, 22.0),
        can_start_new,
    )
    .on_hover_text("Start a fresh document. The current document stays in this session. Saved files are in History.")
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
        colors.muted,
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
    state: &mut LiveViewState,
    action: &mut DocumentAction,
) {
    let colors = StudioTheme::for_ui(ui);
    let viewing_doc = snapshot.viewing_document();
    let is_viewing_active = snapshot.is_viewing_active();
    let confirming_delete = state.pending_delete == Some(viewing_doc.id);

    if confirming_delete {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "Remove Doc {} ({}) from Live? Saved files remain in History.",
                    viewing_doc.sequence,
                    format_count(viewing_doc.line_count(), "line", "lines")
                ))
                .small()
                .strong()
                .color(colors.warning),
            );
            if ui
                .add(
                    Button::new(RichText::new("Confirm delete").small().color(colors.bg))
                        .fill(colors.danger),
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
                .color(colors.muted),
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
                        RichText::new("Delete...").small().color(colors.danger),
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

fn show_transcript_body(
    ui: &mut Ui,
    document_id: TranscriptDocumentId,
    is_viewing_active: bool,
    empty_placeholder: &str,
    transcript: &str,
    auto_scroll: bool,
) {
    let colors = StudioTheme::for_ui(ui);
    let edit_id = ui.make_persistent_id(("live-transcript-text", document_id.get()));
    let dragging_text = ui.is_being_dragged(edit_id);
    let has_text_selection = TextEdit::load_state(ui.ctx(), edit_id)
        .and_then(|edit_state| edit_state.cursor.char_range())
        .is_some_and(|range| range.primary != range.secondary);
    let effective_stick_to_bottom =
        auto_scroll && is_viewing_active && !dragging_text && !has_text_selection;

    Frame::new()
        .fill(colors.bg)
        .stroke(Stroke::new(1.0, colors.border))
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
                        ui.label(RichText::new(empty_placeholder).color(colors.muted));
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

fn write_utterance_prefix(
    text: &mut String,
    utterance: &TranscriptUtterance,
    has_multiple_sources: bool,
    show_timestamps: bool,
) {
    if show_timestamps {
        let local_time = utterance.at.with_timezone(&Local).format("%H:%M:%S");
        let _ = write!(text, "[{local_time}] ");
    }
    if let Some(label) = &utterance.speaker {
        let _ = write!(text, "{label}: ");
    } else if has_multiple_sources {
        let _ = write!(text, "{}: ", utterance.source.label());
    }
}

/// Format live utterances into timestamped segments for chronological interweaving.
#[must_use]
pub(crate) fn format_transcript_segments(
    utterances: &[TranscriptUtterance],
    text_mode: TranscriptTextMode,
    show_timestamps: bool,
) -> Vec<TimedSpeechSegment> {
    let has_multiple_sources = utterances
        .iter()
        .any(|item| item.source == StudioSource::Playback)
        && utterances
            .iter()
            .any(|item| item.source == StudioSource::Microphone);

    let mut segments = Vec::with_capacity(utterances.len());
    for utterance in utterances {
        let words = utterance.words.trim();
        let phonemes = utterance.phonemes.trim();
        let mut text = String::new();
        match text_mode {
            TranscriptTextMode::Words | TranscriptTextMode::WordsAndIpa => {
                let primary = if !words.is_empty() {
                    words
                } else if !phonemes.is_empty() {
                    // In Phonemes-only recognition mode, show phonemes even when Words is selected.
                    phonemes
                } else {
                    continue;
                };
                write_utterance_prefix(&mut text, utterance, has_multiple_sources, show_timestamps);
                text.push_str(primary);
                if text_mode.includes_ipa() && !words.is_empty() && !phonemes.is_empty() {
                    let _ = write!(text, "\n  /{phonemes}/");
                }
            }
            TranscriptTextMode::IpaOnly => {
                if phonemes.is_empty() {
                    continue;
                }
                write_utterance_prefix(&mut text, utterance, has_multiple_sources, show_timestamps);
                let _ = write!(text, "/{phonemes}/");
            }
        }
        segments.push(TimedSpeechSegment::new(Some(utterance.at), text));
    }
    segments
}

/// Format live utterances into selectable, copy-ready plain text.
#[must_use]
pub fn format_transcript(
    utterances: &[TranscriptUtterance],
    text_mode: TranscriptTextMode,
    show_timestamps: bool,
) -> String {
    let segments = format_transcript_segments(utterances, text_mode, show_timestamps);
    compose_interwoven_with_timestamps(&segments, &[], show_timestamps)
}

/// Format live utterances into `.plain.txt`-indented timestamped segments for interweaving.
#[must_use]
pub(crate) fn format_plain_segments(utterances: &[TranscriptUtterance]) -> Vec<TimedSpeechSegment> {
    let mut segments = Vec::with_capacity(utterances.len());
    for utterance in utterances {
        let words: Vec<String> = utterance
            .words
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        let phonemes: Vec<String> = utterance
            .phonemes
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        let mut text = String::new();
        let _ = write_plain_utterance(
            &mut text,
            utterance.source == StudioSource::Playback,
            &words,
            &phonemes,
        );
        if !text.is_empty() {
            segments.push(TimedSpeechSegment::new(Some(utterance.at), text));
        }
    }
    segments
}

/// Format live utterances using the exact `.plain.txt` indentation layout
/// (0/2 spaces for microphone, 8/10 spaces for computer audio, no prefixes or timestamps).
#[must_use]
pub fn format_plain_transcript(utterances: &[TranscriptUtterance]) -> String {
    let segments = format_plain_segments(utterances);
    crate::composition::compose_interwoven(&segments, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_egui::utterance_dot_state::UtteranceDotState;
    use chrono::Utc;

    fn utterance(source: StudioSource, words: &str, phonemes: &str) -> TranscriptUtterance {
        TranscriptUtterance {
            utterance_seq: 1,
            speaker: None,
            at: Utc::now(),
            source,
            words: words.to_owned(),
            phonemes: phonemes.to_owned(),
            dot_state: UtteranceDotState::NotTargeted,
            detailed_transcript_path: None,
        }
    }

    #[test]
    fn text_mode_defaults_to_words_and_ipa_on_startup() {
        assert_eq!(
            TranscriptDisplayOptions::default().text_mode,
            TranscriptTextMode::WordsAndIpa
        );
        assert_eq!(
            LiveViewState::default().transcript.text_mode,
            TranscriptTextMode::WordsAndIpa
        );
    }

    #[test]
    fn format_transcript_renders_words_words_and_ipa_and_ipa_only() {
        let items = vec![
            utterance(StudioSource::Microphone, "Hello world.", "həˈloʊ wɜːld"),
            utterance(StudioSource::Microphone, "Second line.", "ˈsɛkənd laɪn"),
        ];
        assert_eq!(
            format_transcript(&items, TranscriptTextMode::Words, false),
            "Hello world.\nSecond line."
        );
        assert_eq!(
            format_transcript(&items, TranscriptTextMode::WordsAndIpa, false),
            "Hello world.\n  /həˈloʊ wɜːld/\nSecond line.\n  /ˈsɛkənd laɪn/"
        );
        assert_eq!(
            format_transcript(&items, TranscriptTextMode::IpaOnly, false),
            "/həˈloʊ wɜːld/\n/ˈsɛkənd laɪn/"
        );
    }

    #[test]
    fn format_transcript_ipa_only_omits_words_when_phonemes_are_empty_and_preserves_prefixes() {
        let mut with_speaker = utterance(StudioSource::Microphone, "Hello", "həˈloʊ");
        with_speaker.speaker = Some("Guest".into());
        let without_phonemes = utterance(StudioSource::Microphone, "Hidden English", "");
        let playback = utterance(StudioSource::Playback, "World", "wɜːld");

        assert_eq!(
            format_transcript(
                std::slice::from_ref(&without_phonemes),
                TranscriptTextMode::IpaOnly,
                false
            ),
            ""
        );
        assert_eq!(
            format_transcript(
                &[with_speaker, without_phonemes, playback],
                TranscriptTextMode::IpaOnly,
                false
            ),
            "Guest: /həˈloʊ/\nSystem: /wɜːld/"
        );

        let timed = format_transcript(
            &[utterance(StudioSource::Microphone, "English", "ˈɪŋɡlɪʃ")],
            TranscriptTextMode::IpaOnly,
            true,
        );
        assert!(timed.starts_with('['));
        assert!(timed.ends_with("] /ˈɪŋɡlɪʃ/"));
        assert!(!timed.contains("English"));
    }

    #[test]
    fn format_transcript_falls_back_to_phonemes_in_phoneme_only_mode() {
        let items = vec![utterance(StudioSource::Microphone, "", "həˈloʊ")];
        assert_eq!(
            format_transcript(&items, TranscriptTextMode::Words, false),
            "həˈloʊ"
        );
        assert_eq!(
            format_transcript(&items, TranscriptTextMode::IpaOnly, false),
            "/həˈloʊ/"
        );
    }

    #[test]
    fn custom_label_is_used_even_before_second_speaker_talks() {
        let mut line = utterance(StudioSource::Playback, "Hello", "");
        line.speaker = Some("Guest".into());
        assert_eq!(
            format_transcript(&[line], TranscriptTextMode::Words, false).trim(),
            "Guest: Hello"
        );
    }

    #[test]
    fn format_transcript_prefixes_speakers_when_both_sources_present() {
        let items = vec![
            utterance(StudioSource::Microphone, "Hi there", ""),
            utterance(StudioSource::Playback, "Hello back", ""),
        ];
        assert_eq!(
            format_transcript(&items, TranscriptTextMode::Words, false),
            "Mic: Hi there\nSystem: Hello back"
        );
    }

    #[test]
    fn format_plain_transcript_uses_indentation_only_without_speaker_prefixes() {
        let items = vec![
            utterance(
                StudioSource::Microphone,
                "thinking about the",
                "θɪ̃ŋkɪ̃ŋəbaʊtðiz",
            ),
            utterance(StudioSource::Playback, "hello from computer audio", "həloʊ"),
        ];
        assert_eq!(
            format_plain_transcript(&items),
            concat!(
                "thinking about the\n",
                "  /θɪ̃ŋkɪ̃ŋəbaʊtðiz/\n",
                "        hello from computer audio\n",
                "          /həloʊ/\n",
            )
        );
    }

    #[test]
    fn model_issues_stay_quiet_when_models_are_healthy_and_report_failures() {
        let healthy_diag = DiagnosticsInfo {
            word_engine: crate::speech::SpeechEngine::Whisper,
            word_model: Ok(PathBuf::from("whisper")),
            phone_model: Ok(PathBuf::from("phone")),
            vad_present: true,
            cuda_label: "CUDA".to_owned(),
        };
        let default_studio = StudioData::default();
        let snapshot = LiveSnapshot {
            session: SessionStatus::Live,
            remote_finals: false,
            word_previews: Default::default(),
            saving_text: None,
            engine: crate::speech::SpeechEngine::Whisper,
            whisper: ModelStatus::Ready { elapsed_ms: 1_000 },
            phone: ModelStatus::Ready { elapsed_ms: 1_200 },
            vad: ModelStatus::Ready { elapsed_ms: 20 },
            models_loading: false,
            queued_windows: 0,
            levels: Vec::new(),
            waveform_bins: Vec::new(),
            documents: default_studio.documents,
            active_document_id: default_studio.active_document_id,
            viewing_document_id: default_studio.viewing_document_id,
            active_plain_transcript: None,
            active_detailed_transcript: None,
            dot_cursor: DotDeliveryCursor::default(),
            is_private: false,
            appendix_storage: None,
            listen_only_in_overlay: false,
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
        assert!(issues[0].0.contains("Whisper") && issues[0].0.contains("failed"));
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
        let full_text = format_transcript(&items, TranscriptTextMode::Words, true);
        let lines: Vec<&str> = full_text.lines().collect();
        assert_eq!(lines.len(), 120);
        assert!(lines[0].ends_with("Line 1"));
        assert!(lines[119].ends_with("Line 120"));
    }

    struct LiveTestFrame {
        texts: Vec<(String, eframe::egui::Rect)>,
        commands: Vec<eframe::egui::OutputCommand>,
        action: Option<LiveViewAction>,
    }

    impl LiveTestFrame {
        fn find_rect(&self, label: &str) -> eframe::egui::Rect {
            self.texts
                .iter()
                .find(|(text, _)| text == label)
                .unwrap_or_else(|| panic!("expected visible text {label:?}"))
                .1
        }
    }

    fn run_live_test_frame(
        ctx: &eframe::egui::Context,
        studio: &Arc<Mutex<StudioData>>,
        state: &mut LiveViewState,
        dot_ready: bool,
        events: Vec<eframe::egui::Event>,
    ) -> LiveTestFrame {
        run_live_test_frame_at_width(ctx, studio, state, dot_ready, events, 1100.0)
    }

    fn run_live_test_frame_at_width(
        ctx: &eframe::egui::Context,
        studio: &Arc<Mutex<StudioData>>,
        state: &mut LiveViewState,
        dot_ready: bool,
        events: Vec<eframe::egui::Event>,
        width: f32,
    ) -> LiveTestFrame {
        use eframe::egui::Pos2;
        use eframe::egui::RawInput;
        use eframe::egui::Rect;
        use eframe::egui::Shape;

        let diagnostics = DiagnosticsInfo {
            word_engine: crate::speech::SpeechEngine::Whisper,
            word_model: Ok(PathBuf::default()),
            phone_model: Ok(PathBuf::default()),
            vad_present: true,
            cuda_label: String::new(),
        };
        let mut action = None;
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 680.0))),
                events,
                ..Default::default()
            },
            |ui| {
                action = show(
                    ui,
                    state,
                    studio,
                    &diagnostics,
                    StudioMode::WordsAndPhonemes,
                    false,
                    dot_ready,
                    false,
                );
            },
        );
        output.textures_delta.clear();
        let texts = output
            .shapes
            .iter()
            .filter_map(|item| {
                let Shape::Text(text) = &item.shape else {
                    return None;
                };
                Some((
                    text.galley.text().to_owned(),
                    Rect::from_min_size(text.pos, text.galley.size()),
                ))
            })
            .collect();
        LiveTestFrame {
            texts,
            commands: output.platform_output.commands,
            action,
        }
    }

    fn pointer_click_live(
        ctx: &eframe::egui::Context,
        studio: &Arc<Mutex<StudioData>>,
        state: &mut LiveViewState,
        dot_ready: bool,
        pos: eframe::egui::Pos2,
        button: eframe::egui::PointerButton,
    ) -> LiveTestFrame {
        use eframe::egui::Event;
        use eframe::egui::Modifiers;

        let _ = run_live_test_frame(
            ctx,
            studio,
            state,
            dot_ready,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        run_live_test_frame(
            ctx,
            studio,
            state,
            dot_ready,
            vec![Event::PointerButton {
                pos,
                button,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
        )
    }

    #[test]
    fn active_transcript_paths_render_visibly_copy_without_shift_and_expose_context_menu() {
        use crate::live_microphone::LiveTelemetryEvent;
        use eframe::egui::Context;
        use eframe::egui::OutputCommand;
        use eframe::egui::PointerButton;

        let ctx = Context::default();
        StudioTheme::apply_visuals(&ctx);

        let plain_path = PathBuf::from(r"C:\Transcripts\20261223T120000Z.plain.txt");
        let detailed_path = PathBuf::from(r"C:\Transcripts\20261223T120000Z.detailed.ndjson");
        let mut data = StudioData::default();
        data.apply(LiveTelemetryEvent::StudioTranscriptOpened {
            plain_path: plain_path.clone(),
            detailed_path: detailed_path.clone(),
        });
        let studio = Arc::new(Mutex::new(data));
        let mut state = LiveViewState::default();

        // Initial render with zero hover events must display both exact paths.
        let initial = run_live_test_frame(&ctx, &studio, &mut state, false, vec![]);
        let plain_str = plain_path.display().to_string();
        let detailed_str = detailed_path.display().to_string();
        let plain_rect_before = initial.find_rect(&plain_str);
        let detailed_rect_before = initial.find_rect(&detailed_str);

        // Left-clicking the plain path copies it and shows "Copied" without shifting layout.
        let clicked = pointer_click_live(
            &ctx,
            &studio,
            &mut state,
            false,
            plain_rect_before.center(),
            PointerButton::Primary,
        );
        assert!(clicked.commands.iter().any(|cmd| matches!(
            cmd,
            OutputCommand::CopyText(copied) if copied == &plain_str
        )));
        let after_copy = run_live_test_frame(&ctx, &studio, &mut state, false, vec![]);
        assert!(after_copy.texts.iter().any(|(text, _)| text == "Copied"));
        let plain_rect_after = after_copy.find_rect(&plain_str);
        let detailed_rect_after = after_copy.find_rect(&detailed_str);
        assert!((plain_rect_after.min.x - plain_rect_before.min.x).abs() < 0.5);
        assert!((plain_rect_after.min.y - plain_rect_before.min.y).abs() < 0.5);
        assert!((detailed_rect_after.min.y - detailed_rect_before.min.y).abs() < 0.5);

        // Right-clicking the detailed path opens the context menu with all 3 actions.
        let _ = pointer_click_live(
            &ctx,
            &studio,
            &mut state,
            false,
            detailed_rect_after.center(),
            PointerButton::Secondary,
        );
        let menu = run_live_test_frame(&ctx, &studio, &mut state, false, vec![]);
        assert!(menu.texts.iter().any(|(text, _)| text == "Copy path"));
        assert!(menu.texts.iter().any(|(text, _)| text == "Open in VS Code"));
        let explorer_rect = menu.find_rect("Open in Explorer");

        let chosen = pointer_click_live(
            &ctx,
            &studio,
            &mut state,
            false,
            explorer_rect.center(),
            PointerButton::Primary,
        );
        assert_eq!(
            chosen.action,
            Some(LiveViewAction::OpenPathInExplorer(detailed_path))
        );
    }

    #[test]
    #[cfg(feature = "dot")]
    fn dot_cursor_strip_shows_unsent_summary_and_triggers_replay_when_ready() {
        use eframe::egui::Context;
        use eframe::egui::PointerButton;

        let ctx = Context::default();
        StudioTheme::apply_visuals(&ctx);

        let mut data = StudioData::default();
        let active = data.documents.last_mut().expect("active doc");
        for (seq, words, dot_state) in [
            (1, "Delivered sentence", UtteranceDotState::Delivered),
            (2, "Missed sentence one", UtteranceDotState::Unsent),
            (3, "Missed sentence two", UtteranceDotState::Unsent),
        ] {
            active.utterances.push(TranscriptUtterance {
                utterance_seq: seq,
                speaker: None,
                at: Utc::now(),
                source: StudioSource::Microphone,
                words: words.into(),
                phonemes: String::new(),
                dot_state,
                detailed_transcript_path: None,
            });
        }
        let studio = Arc::new(Mutex::new(data));
        let mut state = LiveViewState::default();

        let frame = run_live_test_frame(&ctx, &studio, &mut state, true, vec![]);
        assert!(
            frame
                .texts
                .iter()
                .any(|(text, _)| text.contains("Dot delivered through #1 · 2 unsent (#2–#3)"))
        );
        let replay_rect = frame.find_rect("Replay unsent to Dot");
        let clicked = pointer_click_live(
            &ctx,
            &studio,
            &mut state,
            true,
            replay_rect.center(),
            PointerButton::Primary,
        );
        assert_eq!(clicked.action, Some(LiveViewAction::ReplayUnsentToDot));
    }

    #[test]
    fn narrow_live_toolbar_keeps_the_whole_mode_switch_and_copy_label_visible() {
        for width in [590.0, 634.0, 690.0, 805.0, 1100.0] {
            let ctx = eframe::egui::Context::default();
            StudioTheme::apply_visuals(&ctx);
            let studio = Arc::new(Mutex::new(StudioData::default()));
            let mut state = LiveViewState::default();
            let frame =
                run_live_test_frame_at_width(&ctx, &studio, &mut state, false, vec![], width);
            for name in ["Words", "Words + IPA", "IPA only", "Copy all"] {
                let rect = frame.find_rect(name);
                assert!(
                    rect.left() >= 0.0 && rect.right() <= width,
                    "{name} {rect:?} at {width}"
                );
            }
        }
    }

    #[test]
    fn live_toolbar_segmented_control_switches_between_words_words_and_ipa_and_ipa_only() {
        use eframe::egui::Context;
        use eframe::egui::OutputCommand;
        use eframe::egui::PointerButton;

        let ctx = Context::default();
        StudioTheme::apply_visuals(&ctx);

        let mut data = StudioData::default();
        data.documents
            .last_mut()
            .expect("active doc")
            .utterances
            .push(utterance(
                StudioSource::Microphone,
                "Hello world",
                "həˈloʊ wɜːld",
            ));
        let studio = Arc::new(Mutex::new(data));
        let mut state = LiveViewState::default();
        assert_eq!(state.transcript.text_mode, TranscriptTextMode::WordsAndIpa);

        let initial = run_live_test_frame(&ctx, &studio, &mut state, false, vec![]);
        let ipa_only_rect = initial.find_rect("IPA only");
        let _ = pointer_click_live(
            &ctx,
            &studio,
            &mut state,
            false,
            ipa_only_rect.center(),
            PointerButton::Primary,
        );
        assert_eq!(state.transcript.text_mode, TranscriptTextMode::IpaOnly);

        let after_ipa_only = run_live_test_frame(&ctx, &studio, &mut state, false, vec![]);
        let copy_rect = after_ipa_only.find_rect("Copy all");
        let copied = pointer_click_live(
            &ctx,
            &studio,
            &mut state,
            false,
            copy_rect.center(),
            PointerButton::Primary,
        );
        assert!(copied.commands.iter().any(|cmd| matches!(
            cmd,
            OutputCommand::CopyText(text) if text == "/həˈloʊ wɜːld/"
        )));

        let words_rect = after_ipa_only.find_rect("Words");
        let _ = pointer_click_live(
            &ctx,
            &studio,
            &mut state,
            false,
            words_rect.center(),
            PointerButton::Primary,
        );
        assert_eq!(state.transcript.text_mode, TranscriptTextMode::Words);
    }
}
