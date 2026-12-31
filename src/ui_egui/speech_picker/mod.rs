//! Explicit word-model selection. Views never resolve assets or change the active session.
mod action;
#[cfg(all(test, feature = "tinyasr-cpu"))]
mod synthetic_picker;

use self::action::Action;
use super::session::DiagnosticsInfo;
use super::session::SessionController;
use super::theme::StudioTheme;
use crate::speech;
use crate::speech::Inventory;
use crate::speech::PackageStatus;
use crate::speech::SpeechEngine;
use eframe::egui::ComboBox;
use eframe::egui::Context;
use eframe::egui::Label;
use eframe::egui::RichText;
use eframe::egui::TextEdit;
use eframe::egui::Ui;
use std::path::PathBuf;
use std::thread::JoinHandle;
use std::time::Duration;

type Report = Result<Inventory, String>;

#[derive(Debug, Default)]
pub(super) struct SpeechPicker {
    selected: Option<Inventory>,
    engine: SpeechEngine,
    dir: String,
    device: String,
    checked: Option<PackageStatus>,
    error: Option<String>,
    saved: bool,
    expanded: bool,
    worker: Option<(Action, JoinHandle<Report>)>,
    browser: Option<JoinHandle<Option<PathBuf>>>,
}

impl SpeechPicker {
    /// Synthetic, display-only model selector. No discovery or file pickers.
    pub(super) fn fixture() -> Self {
        let mut state = Self {
            expanded: true,
            ..Self::default()
        };
        let engine = if SpeechEngine::Tinyasr.compiled() {
            SpeechEngine::Tinyasr
        } else {
            SpeechEngine::Whisper
        };
        let package = PackageStatus {
            engine,
            package: if engine == SpeechEngine::Tinyasr {
                "TinyASR · en-ru-uk INT4"
            } else {
                "Whisper small · 80 mels"
            }
            .into(),
            revision: Some("synthetic revision".into()),
            source_revision: None,
            directory: "Synthetic / Word packages / English".into(),
            language: "en".into(),
            device: if engine == SpeechEngine::Tinyasr {
                "cpu"
            } else {
                "cuda:0"
            }
            .into(),
            requested_device: if engine == SpeechEngine::Tinyasr {
                "cpu"
            } else {
                "auto"
            }
            .into(),
            built_in: true,
            available: true,
            vad_present: true,
            error: None,
        };
        state.accept(
            Action::Refresh,
            Ok(Inventory {
                schema_version: 1,
                selected: engine,
                saved: false,
                packages: vec![package],
            }),
        );
        state
    }

    pub(super) fn preview(&mut self, ui: &mut Ui) {
        let _ = self.draw(ui, false);
    }

    fn choose(&mut self, engine: SpeechEngine) {
        self.engine = engine;
        self.checked = self.selected.as_ref().and_then(|inventory| {
            inventory
                .packages
                .iter()
                .find(|item| item.engine == engine)
                .cloned()
        });
        self.dir = self
            .checked
            .as_ref()
            .map_or_else(String::new, |s| s.directory.clone());
        self.device = self
            .checked
            .as_ref()
            .map_or_else(String::new, |s| s.requested_device.clone());
        self.error = None;
        self.saved = false;
    }

    fn accept(&mut self, action: Action, result: Report) -> Option<PackageStatus> {
        match result {
            Ok(report) if action == Action::Check => {
                self.checked = report
                    .packages
                    .into_iter()
                    .find(|s| s.engine == self.engine);
                self.error = None;
            }
            Ok(report) => {
                let selected = report.selected;
                self.selected = Some(report);
                self.choose(selected);
                self.saved = action == Action::Save;
                return self.checked.clone();
            }
            Err(message) => {
                self.error = Some(message);
                self.checked = None;
            }
        }
        None
    }

    pub(super) fn poll(&mut self, diagnostics: &mut DiagnosticsInfo, running: bool, ctx: &Context) {
        if self
            .worker
            .as_ref()
            .is_some_and(|(_, job)| job.is_finished())
            && let Some((action, worker)) = self.worker.take()
        {
            let result = worker
                .join()
                .unwrap_or_else(|_| Err("Model check worker stopped".into()));
            if let Some(package) = self.accept(action, result)
                && !running
            {
                diagnostics.apply_package(&package);
            }
            ctx.request_repaint();
        }
        if self.browser.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(picker) = self.browser.take()
            && let Ok(Some(folder)) = picker.join()
        {
            self.dir = folder.display().to_string();
            self.edited();
        }
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    fn busy(&self) -> bool {
        self.worker.is_some() || self.browser.is_some()
    }

    fn edited(&mut self) {
        self.checked = None;
        self.saved = false;
        self.error = None;
    }

    pub(super) fn show(&mut self, ui: &mut Ui, session: &SessionController) {
        let action = if self.selected.is_none() && self.error.is_none() && !self.busy() {
            Some(Action::Refresh)
        } else {
            self.draw(ui, session.is_running())
        };
        if let Some(action) = action {
            self.request(action, session, ui.ctx().clone());
        }
    }

    fn request(&mut self, action: Action, session: &SessionController, ctx: Context) {
        if self.busy() || (action == Action::Save && (session.is_running() || !self.ready())) {
            return;
        }
        self.error = None;
        self.saved = false;
        let dir = self.dir.clone();
        let thread = std::thread::Builder::new().name("studio-model-picker".into());
        if action == Action::Browse {
            match thread.spawn(move || {
                let mut dialog =
                    rfd::FileDialog::new().set_title("Select a local word model package");
                if !dir.is_empty() {
                    dialog = dialog.set_directory(dir);
                }
                let picked = dialog.pick_folder();
                ctx.request_repaint();
                picked
            }) {
                Ok(worker) => self.browser = Some(worker),
                Err(error) => self.error = Some(error.to_string()),
            }
            return;
        }
        let (home, cache) = session.speech_homes();
        let engine = self.engine;
        let device = self.device.clone();
        // Revalidate the reviewed revision when Save follows Check.
        let revision = self.checked.as_ref().and_then(|p| p.revision.clone());
        match thread.spawn(move || {
            let outcome = if action == Action::Refresh {
                speech::inventory(&home, &cache)
            } else {
                speech::configure(
                    &home,
                    &cache,
                    engine,
                    Some(dir.trim()),
                    Some(match engine {
                        SpeechEngine::Tinyasr => "cpu",
                        SpeechEngine::Whisper if device.trim().is_empty() => "auto",
                        SpeechEngine::Whisper => device.trim(),
                    }),
                    if action == Action::Save {
                        revision.as_deref()
                    } else {
                        None
                    },
                    action == Action::Save,
                )
            };
            ctx.request_repaint();
            outcome.map_err(|error| format!("{error:#}"))
        }) {
            Ok(worker) => self.worker = Some((action, worker)),
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    fn ready(&self) -> bool {
        self.checked
            .as_ref()
            .is_some_and(|p| p.available && p.engine == self.engine)
    }

    fn edit_engine(&mut self, ui: &mut Ui) {
        let colors = StudioTheme::for_ui(ui);
        ui.horizontal_wrapped(|ui| {
            let mut engine = self.engine;
            ComboBox::from_id_salt("studio-word-engine")
                .width(164.0)
                .selected_text(engine.label())
                .show_ui(ui, |ui| {
                    for choice in [SpeechEngine::Whisper, SpeechEngine::Tinyasr] {
                        ui.selectable_value(&mut engine, choice, choice.label());
                    }
                });
            if engine != self.engine {
                self.choose(engine);
            }
            if self.engine == SpeechEngine::Whisper {
                ui.label("Device");
                let editor = TextEdit::singleline(&mut self.device)
                    .desired_width(84.0)
                    .hint_text("auto");
                let hint = "auto follows existing settings. Use cuda:0 or another CUDA device.";
                if ui.add(editor).on_hover_text(hint).changed() {
                    self.edited();
                }
            } else {
                ui.label("English · CPU");
            }
            ui.label(
                RichText::new("Phonemes always use PhoneticXeus on CUDA.")
                    .small()
                    .color(colors.muted),
            );
        });
    }

    fn edit_package(&mut self, ui: &mut Ui, running: bool) -> Option<Action> {
        let mut requested = None;
        ui.horizontal_wrapped(|ui| {
            ui.label("Package");
            let width = (ui.available_width() - 245.0).clamp(180.0, 650.0);
            let directory = TextEdit::singleline(&mut self.dir)
                .desired_width(width)
                .hint_text("Local model folder");
            if ui.add(directory).changed() {
                self.edited();
            }
            if ui.button("Browse…").clicked() {
                requested = Some(Action::Browse);
            }
            let valid = self.engine.compiled() && !self.dir.trim().is_empty();
            if ui
                .add_enabled(valid, eframe::egui::Button::new("Check"))
                .clicked()
            {
                requested = Some(Action::Check);
            }
            let save = eframe::egui::Button::new("Use for new sessions");
            if ui.add_enabled(!running && self.ready(), save).clicked() {
                requested = Some(Action::Save);
            }
        });
        requested
    }

    fn draw(&mut self, ui: &mut Ui, running: bool) -> Option<Action> {
        let colors = StudioTheme::for_ui(ui);
        let busy = self.busy();
        let mut requested = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Word model").small().color(colors.muted));
            if let Some(inventory) = &self.selected {
                ui.strong(inventory.selected.label());
                ui.label("English");
            }
            if ui
                .small_button(if self.expanded {
                    "Hide details"
                } else {
                    "Change model"
                })
                .clicked()
            {
                self.expanded = !self.expanded;
            }
            if ui
                .add_enabled(!busy, eframe::egui::Button::new("Refresh").small())
                .clicked()
            {
                requested = Some(Action::Refresh);
            }
            if busy {
                ui.spinner();
            }
            if self.saved {
                ui.colored_label(colors.success, "Saved for new sessions");
            }
        });
        if self.expanded {
            ui.add_enabled_ui(!busy, |ui| {
                self.edit_engine(ui);
                if let Some(action) = self.edit_package(ui, running) {
                    requested = Some(action);
                }
            });
            if !self.engine.compiled() {
                ui.colored_label(
                    colors.warning,
                    "This build lacks TinyASR. Include -TinyAsr when building.",
                );
            } else if let Some(package) = &self.checked {
                if let Some(problem) = &package.error {
                    ui.add(Label::new(RichText::new(problem).color(colors.warning)).truncate())
                        .on_hover_text(problem);
                } else {
                    let revision = package.revision.as_deref().unwrap_or("local package");
                    let short = if revision.len() == 40
                        && revision.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        &revision[..12]
                    } else {
                        revision
                    };
                    ui.add(
                        Label::new(
                            RichText::new(format!(
                                "Checked   {}  ·  {}  ·  {short}",
                                package.package, package.device
                            ))
                            .color(colors.success),
                        )
                        .truncate(),
                    )
                    .on_hover_text(revision);
                }
            } else if self.error.is_none() && !busy {
                ui.label("Check the package before saving. This does not start recording or load GPU weights.");
            }
            if running {
                ui.colored_label(
                    colors.warning,
                    "Stop and finish the current session before changing its default.",
                );
            }
        }
        if let Some(message) = &self.error {
            ui.add(Label::new(RichText::new(message).color(colors.danger)).truncate())
                .on_hover_text(message);
        }
        requested
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_candidate_must_be_checked_again_after_any_edit() {
        let mut picker = SpeechPicker::fixture();
        let original = picker.engine;
        assert!(picker.ready());
        picker.dir.push_str("-other");
        picker.edited();
        assert!(!picker.ready());
        picker.accept(Action::Check, Err("bad hash".into()));
        assert!(!picker.ready());
        assert!(!picker.saved);
        assert_eq!(picker.selected.unwrap().selected, original);
    }
}
