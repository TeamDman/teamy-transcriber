//! One multi-block timestamped appendix editor for Live and the dictation child viewport.

use super::format_count;
use crate::composition::AppendixEntry;
use crate::composition::ComposerCommand;
use crate::ui_egui::session::StudioData;
use crate::ui_egui::theme::StudioTheme as Theme;
use chrono::DateTime;
use chrono::Local;
use chrono::Utc;
use eframe::egui::Align;
use eframe::egui::Context;
use eframe::egui::CornerRadius;
use eframe::egui::Frame;
use eframe::egui::Layout;
use eframe::egui::Margin;
use eframe::egui::RichText;
use eframe::egui::Stroke;
use eframe::egui::Ui;
use eframe::egui::text::CCursor;
use eframe::egui::text::CCursorRange;
use eframe::egui::{self};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use uuid::Uuid;

pub(super) fn report_storage(ui: &mut Ui, state: &str) {
    let colors = Theme::for_ui(ui);
    match state {
        "saved" => {
            ui.colored_label(colors.success, "Saved in History");
        }
        "saving" => {
            ui.weak("Saving…");
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        "partial" => {
            ui.colored_label(
                colors.warning,
                "Typed text saved. Some speech was not recorded.",
            );
        }
        "failed" => {
            ui.colored_label(colors.danger, "Appendix changes not saved");
        }
        _ => {}
    }
}

#[derive(Debug, Default)]
pub(crate) struct Editor {
    pub visible: bool,
    pub focus: bool,
    focus_draft: bool,
    draft_text: Option<String>,
    focus_entry: Option<Uuid>,
    error: Option<String>,
}

impl Editor {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        studio: &Arc<Mutex<StudioData>>,
        document: Uuid,
        height: f32,
    ) {
        let colors = Theme::for_ui(ui);
        let (entries, status) = {
            let Ok(mut data) = studio.lock() else { return };
            if data.active_document().appendix.id != document {
                return;
            }
            if !data.is_viewing_active_document() {
                if ui.button("Return to Live to edit the appendix").clicked() {
                    data.return_to_live_document();
                }
                return;
            }
            let status = match data.composer(ComposerCommand::Status) {
                Ok(s) => s,
                Err(e) => {
                    ui.weak(e);
                    return;
                }
            };
            (data.active_document().appendix.entries().to_vec(), status)
        };

        let mut revision = status.revision;
        let now = Utc::now();

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Appendix").strong().color(colors.accent));
            let subtitle = if entries.is_empty() {
                "Typed · interwoven by timestamp · autosaves locally".to_owned()
            } else {
                format!(
                    "{} · interwoven by timestamp · autosaves locally",
                    format_count(entries.len(), "block", "blocks")
                )
            };
            ui.weak(subtitle);
            report_storage(ui, &status.storage);
            if status.storage == "failed" && ui.small_button("Retry save").clicked() {
                if let Some(first) = entries.first() {
                    if self.edit_entry(studio, document, revision, first.id, first.text.clone()) {
                        revision += 1;
                    }
                } else {
                    self.replace_all(studio, document, revision, String::new());
                }
            }
            if !entries.is_empty()
                && self.draft_text.is_none()
                && ui
                    .small_button("+ Add / Paste block")
                    .on_hover_text(
                        "Add a new timestamped block at the current time so it interweaves at this spot",
                    )
                    .clicked()
            {
                self.draft_text = Some(String::new());
                self.focus_draft = true;
            }
        });

        if !entries.is_empty() && self.draft_text.is_none() && std::mem::take(&mut self.focus) {
            self.focus_entry = entries.last().map(|entry| entry.id);
        }

        egui::ScrollArea::vertical()
            .id_salt(("appendix-scroll", document))
            .max_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (index, entry) in entries.iter().enumerate() {
                    if index > 0 {
                        ui.add_space(4.0);
                    }
                    self.show_entry_block(ui, studio, document, &mut revision, entry, now);
                }

                if entries.is_empty() || self.draft_text.is_some() {
                    if !entries.is_empty() {
                        ui.add_space(6.0);
                    }
                    self.show_draft_block(ui, studio, document, &mut revision, !entries.is_empty());
                }
            });

        if let Some(msg) = &self.error {
            ui.colored_label(colors.danger, msg);
        }
    }

    fn show_entry_block(
        &mut self,
        ui: &mut Ui,
        studio: &Arc<Mutex<StudioData>>,
        document: Uuid,
        revision: &mut u64,
        entry: &AppendixEntry,
        now: DateTime<Utc>,
    ) {
        let colors = Theme::for_ui(ui);
        Frame::new()
            .fill(colors.panel_alt)
            .stroke(Stroke::new(1.0, colors.border))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let badge_text = format_entry_timestamp(entry, now);
                    let tooltip = if entry.updated_at > entry.created_at {
                        format!(
                            "Created: {}\nEdited: {} (original position preserved)",
                            entry.created_at.to_rfc3339(),
                            entry.updated_at.to_rfc3339(),
                        )
                    } else {
                        format!("Created: {}", entry.created_at.to_rfc3339())
                    };
                    ui.label(
                        RichText::new(badge_text)
                            .small()
                            .monospace()
                            .color(colors.muted),
                    )
                    .on_hover_text(tooltip);

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .small_button("Delete")
                            .on_hover_text("Remove this timestamped appendix block")
                            .clicked()
                            && self.remove_entry(studio, document, *revision, entry.id)
                        {
                            *revision += 1;
                            if self.focus_entry == Some(entry.id) {
                                self.focus_entry = None;
                            }
                            ui.ctx().request_repaint();
                        }
                    });
                });

                let mut text = entry.text.clone();
                let id = ui.make_persistent_id(("typed-appendix-entry", document, entry.id));
                let output = egui::TextEdit::multiline(&mut text)
                    .id(id)
                    .hint_text("Edit this note…")
                    .desired_width(f32::INFINITY)
                    .desired_rows(2)
                    .show(ui);

                if self.focus_entry == Some(entry.id) {
                    self.focus_entry = None;
                    output.response.request_focus();
                    let mut state = output.state;
                    let end = CCursor::new(text.chars().count());
                    state.cursor.set_char_range(Some(CCursorRange::one(end)));
                    state.store(ui.ctx(), id);
                }

                if output.response.changed()
                    && self.edit_entry(studio, document, *revision, entry.id, text)
                {
                    *revision += 1;
                    ui.ctx().request_repaint();
                }
            });
    }

    fn show_draft_block(
        &mut self,
        ui: &mut Ui,
        studio: &Arc<Mutex<StudioData>>,
        document: Uuid,
        revision: &mut u64,
        has_existing_entries: bool,
    ) {
        let colors = Theme::for_ui(ui);
        let mut cancel_clicked = false;
        if has_existing_entries {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("New block · timestamp recorded when you type or paste")
                        .small()
                        .color(colors.accent),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Cancel").clicked() {
                        cancel_clicked = true;
                    }
                });
            });
        }
        if cancel_clicked {
            self.draft_text = None;
            return;
        }
        let draft = self.draft_text.get_or_insert_with(String::new);
        let id = ui.make_persistent_id(("typed-appendix-draft", document));
        let editor = ui.add(
            egui::TextEdit::multiline(draft)
                .id(id)
                .hint_text("Paste a link, add context or type a note…")
                .desired_width(f32::INFINITY)
                .desired_rows(if has_existing_entries { 2 } else { 3 }),
        );
        if std::mem::take(&mut self.focus) || std::mem::take(&mut self.focus_draft) {
            editor.request_focus();
        }
        if editor.changed()
            && let Some(pending) = self
                .draft_text
                .as_deref()
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned)
            && let Some(created_id) = self.append_block(studio, document, *revision, pending)
        {
            *revision += 1;
            self.draft_text = None;
            self.focus_entry = Some(created_id);
            ui.ctx().request_repaint();
        }
    }

    fn append_block(
        &mut self,
        studio: &Arc<Mutex<StudioData>>,
        document: Uuid,
        revision: u64,
        text: String,
    ) -> Option<Uuid> {
        let Ok(mut data) = studio.lock() else {
            self.error = Some("Studio unavailable. Edit was not saved.".into());
            return None;
        };
        match data.composer(ComposerCommand::Append {
            document,
            revision,
            text,
        }) {
            Ok(_) => {
                self.error = None;
                data.active_document()
                    .appendix
                    .entries()
                    .last()
                    .map(|entry| entry.id)
            }
            Err(error) => {
                self.error = Some(error);
                None
            }
        }
    }

    fn edit_entry(
        &mut self,
        studio: &Arc<Mutex<StudioData>>,
        document: Uuid,
        revision: u64,
        entry_id: Uuid,
        text: String,
    ) -> bool {
        let Ok(mut data) = studio.lock() else {
            self.error = Some("Studio unavailable. Edit was not saved.".into());
            return false;
        };
        match data.composer(ComposerCommand::EditEntry {
            document,
            revision,
            entry_id,
            text,
        }) {
            Ok(_) => {
                self.error = None;
                true
            }
            Err(error) => {
                self.error = Some(error);
                false
            }
        }
    }

    fn remove_entry(
        &mut self,
        studio: &Arc<Mutex<StudioData>>,
        document: Uuid,
        revision: u64,
        entry_id: Uuid,
    ) -> bool {
        let Ok(mut data) = studio.lock() else {
            self.error = Some("Studio unavailable. Edit was not saved.".into());
            return false;
        };
        match data.composer(ComposerCommand::RemoveEntry {
            document,
            revision,
            entry_id,
        }) {
            Ok(_) => {
                self.error = None;
                true
            }
            Err(error) => {
                self.error = Some(error);
                false
            }
        }
    }

    fn replace_all(
        &mut self,
        studio: &Arc<Mutex<StudioData>>,
        document: Uuid,
        revision: u64,
        text: String,
    ) {
        self.error = match studio.lock() {
            Ok(mut data) => data
                .composer(ComposerCommand::Edit {
                    document,
                    revision,
                    text,
                })
                .err(),
            Err(_) => Some("Studio unavailable. Edit was not saved.".into()),
        };
    }

    /// The non-activating Win32 overlay cannot accept keyboard input. A separate
    /// egui viewport is requested only after the user clicks its Appendix control.
    pub fn popup(
        &mut self,
        ctx: &Context,
        studio: &Arc<Mutex<StudioData>>,
        generation: u64,
        document: Uuid,
    ) {
        let id = egui::ViewportId::from_hash_of(("dictation-appendix", generation, document));
        let builder = egui::ViewportBuilder::default()
            .with_title("Dictation · Appendix")
            .with_inner_size([510.0, 220.0])
            .with_min_inner_size([345.0, 190.0])
            .with_always_on_top()
            .with_active(true);
        ctx.show_viewport_immediate(id, builder, |ui, _class| {
            self.popup_body(ui, studio, document);
        });
    }

    pub(crate) fn popup_body(
        &mut self,
        ui: &mut Ui,
        studio: &Arc<Mutex<StudioData>>,
        document: Uuid,
    ) {
        egui::CentralPanel::default().show(ui, |ui| {
            let height = (ui.available_height() - 92.0).max(54.0);
            self.show(ui, studio, document, height);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Done").clicked() || ui.input(|i| i.viewport().close_requested()) {
                    self.visible = false;
                }
                ui.weak("Return to the target app before finishing dictation.");
            });
        });
    }
}

/// Format a local + relative timestamp badge for one appendix block.
#[must_use]
pub(crate) fn format_entry_timestamp(entry: &AppendixEntry, now: DateTime<Utc>) -> String {
    let local = entry.created_at.with_timezone(&Local).format("%H:%M:%S");
    let elapsed_secs = now.signed_duration_since(entry.created_at).num_seconds();
    let relative = if elapsed_secs < 0 {
        "scheduled".to_owned()
    } else if elapsed_secs < 10 {
        "just now".to_owned()
    } else if elapsed_secs < 60 {
        format!("{elapsed_secs}s ago")
    } else if elapsed_secs < 3_600 {
        format!("{}m ago", elapsed_secs / 60)
    } else if elapsed_secs < 86_400 {
        format!("{}h ago", elapsed_secs / 3_600)
    } else {
        format!("{}d ago", elapsed_secs / 86_400)
    };
    if entry.updated_at > entry.created_at {
        format!("{local} · {relative} · edited")
    } else {
        format!("{local} · {relative}")
    }
}
