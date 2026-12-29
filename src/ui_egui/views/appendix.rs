//! One editor for Live and the explicitly opened dictation child viewport.
use crate::composition::ComposerCommand;
use crate::ui_egui::session::StudioData;
use crate::ui_egui::theme::StudioTheme as Theme;
use eframe::egui::Context;
use eframe::egui::RichText;
use eframe::egui::Ui;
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
        let (mut text, status) = {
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
            (data.active_document().appendix.text.clone(), status)
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Appendix").strong().color(colors.accent));
            ui.weak("Typed · autosaves locally · copy and paste only");
            report_storage(ui, &status.storage);
            if status.storage == "failed" && ui.small_button("Retry save").clicked() {
                self.save(studio, document, status.revision, text.clone());
            }
        });
        let id = ui.make_persistent_id(("typed-appendix", document));
        let editor = egui::ScrollArea::vertical()
            .id_salt(("appendix-scroll", document))
            .max_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut text)
                        .id(id)
                        .hint_text("Paste a link, add context or type a note…")
                        .desired_width(f32::INFINITY)
                        .desired_rows(3),
                )
            })
            .inner;
        if std::mem::take(&mut self.focus) {
            editor.request_focus();
        }
        if editor.changed() {
            self.save(studio, document, status.revision, text);
            ui.ctx().request_repaint();
        }
        if let Some(msg) = &self.error {
            ui.colored_label(colors.danger, msg);
        }
    }

    fn save(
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
