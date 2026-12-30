//! Local browser. Directory work and selected-file reads run off the paint thread.
//! Tabs retain identifiers only. Reopening a resource reselects its existing tab.
use super::super::control_bar_state::ControlBarState;
use super::super::theme::StudioTheme as Theme;
use crate::history::Entry;
use crate::history::Preview;
use crate::history::TranscriptFolder;
use eframe::egui::Context;
use eframe::egui::RichText;
use eframe::egui::ScrollArea;
use eframe::egui::Ui;
use eframe::egui::vec2;
use eframe::egui::{self};
use std::path::Path;
use std::thread::JoinHandle;
use std::thread::{self};
use std::time::Duration;

type Loader<T> = JoinHandle<Result<T, String>>;

#[derive(Debug, Default)]
pub(crate) struct HistoryView {
    folder: Option<TranscriptFolder>,
    entries: Vec<Entry>,
    list: Option<Loader<Vec<Entry>>>,
    read: Option<Loader<Preview>>,
    reading: Option<String>,
    refresh_on_enter: bool,
    tabs: Vec<String>,
    selected: Option<String>,
    preview: Option<Preview>,
    section: usize,
    search: String,
    notice: String,
    error: String,
}

fn load<T: Send + 'static>(
    ctx: &Context,
    job: impl FnOnce() -> eyre::Result<T> + Send + 'static,
) -> Result<Loader<T>, String> {
    let ctx = ctx.clone();
    thread::Builder::new()
        .name("studio-history".into())
        .spawn(move || {
            let result = job().map_err(|e| e.to_string());
            ctx.request_repaint();
            result
        })
        .map_err(|e| e.to_string())
}

fn poll<T>(slot: &mut Option<Loader<T>>) -> Option<Result<T, String>> {
    if !slot.as_ref()?.is_finished() {
        return None;
    }
    Some(
        slot.take()?
            .join()
            .unwrap_or_else(|_| Err("History worker stopped".into())),
    )
}

impl HistoryView {
    /// No filesystem or platform calls when the virtual renderer provides its own data.
    pub(crate) fn fixture(entries: Vec<Entry>, preview: Preview) -> Self {
        let id = preview.entry.id.clone();
        let mut tabs = vec![id.clone()];
        if let Some(entry) = entries.iter().find(|row| row.id != id) {
            tabs.push(entry.id.clone());
        }
        Self {
            folder: Some(TranscriptFolder::fixture("Synthetic / Transcripts".into())),
            entries,
            tabs,
            selected: Some(id),
            preview: Some(preview),
            ..Self::default()
        }
    }

    pub(crate) fn set_folder(&mut self, folder: Option<TranscriptFolder>) {
        if self.folder != folder {
            *self = Self {
                folder,
                ..Self::default()
            };
        }
    }

    pub(crate) fn leave(&mut self) {
        self.refresh_on_enter = true;
    }

    fn refresh(&mut self, ctx: &Context) {
        let Some(root) = self.folder.clone() else {
            return;
        };
        if self.list.is_some() {
            return;
        }
        self.error.clear();
        self.notice.clear();
        match load(ctx, move || root.list()) {
            Ok(job) => self.list = Some(job),
            Err(e) => self.error = e,
        }
    }

    pub(crate) fn select(&mut self, ctx: &Context, id: String) {
        let Some(root) = self.folder.clone() else {
            return;
        };
        self.error.clear();
        self.notice.clear();
        self.preview = None;
        self.section = 0;
        if !self.tabs.contains(&id) {
            self.tabs.push(id.clone());
        }
        self.selected = Some(id.clone());
        if self.entries.is_empty() && self.list.is_none() {
            self.refresh(ctx);
        }
        // Only one active reader. If the selection changes before it returns,
        // poll discards its result and starts the newest selection.
        if self.read.is_none() {
            self.reading = Some(id.clone());
            match load(ctx, move || root.select(&id)) {
                Ok(job) => self.read = Some(job),
                Err(e) => self.error = e,
            }
        }
    }

    fn poll(&mut self, ctx: &Context) {
        if let Some(result) = poll(&mut self.list) {
            match result {
                Ok(rows) => {
                    self.entries = rows;
                    if self.entries.is_empty() {
                        self.notice = "No saved transcripts in this folder.".into();
                    }
                }
                Err(e) => self.error = e,
            }
        }
        if let Some(result) = poll(&mut self.read) {
            if self.reading.take() == self.selected {
                match result {
                    Ok(p) => {
                        self.section = p.initial_section();
                        self.preview = Some(p);
                    }
                    Err(e) => self.error = e,
                }
            } else if let Some(id) = self.selected.clone() {
                self.select(ctx, id);
            }
        }
        if self.list.is_some() || self.read.is_some() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        actions: &mut ControlBarState,
        active: Option<&Path>,
    ) {
        let colors = Theme::for_ui(ui);
        let Some(root) = self.folder.clone() else {
            ui.heading("History");
            ui.label("Regular History is unavailable. In Private mode use the Private library in Recordings.");
            return;
        };
        if std::mem::take(&mut self.refresh_on_enter) {
            self.refresh(ui.ctx());
            if self.read.is_none()
                && let Some(id) = self.selected.clone()
            {
                self.select(ui.ctx(), id);
            }
        } else if self.entries.is_empty()
            && self.list.is_none()
            && self.error.is_empty()
            && self.notice.is_empty()
        {
            self.refresh(ui.ctx());
        }
        self.poll(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            ui.heading("History");
            ui.weak(format!("{} entries", self.entries.len()));
            if ui
                .add_enabled(self.list.is_none(), egui::Button::new("Refresh"))
                .clicked()
            {
                self.refresh(ui.ctx());
                if let Some(id) = self.selected.clone() {
                    self.select(ui.ctx(), id);
                }
            }
            if self.list.is_some() || self.read.is_some() {
                ui.spinner();
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width(205.0)
                    .hint_text("Filter by date, ID or state"),
            );
        });
        ui.add(
            egui::Label::new(
                RichText::new(root.path.display().to_string())
                    .small()
                    .color(colors.muted),
            )
            .truncate(),
        )
        .on_hover_text(root.path.display().to_string());
        if !self.error.is_empty() {
            ui.colored_label(colors.danger, &self.error);
        }
        if !self.notice.is_empty() {
            ui.colored_label(colors.success, &self.notice);
        }
        ui.separator();
        let space = ui.available_size();
        if space.x >= 685.0 {
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    vec2((space.x * 0.31).clamp(255.0, 340.0), space.y),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| self.inventory(ui, active),
                );
                ui.separator();
                ui.vertical(|ui| self.detail(ui, actions));
            });
        } else {
            ui.allocate_ui(vec2(space.x, (space.y * 0.25).clamp(86.0, 155.0)), |ui| {
                self.inventory(ui, active);
            });
            ui.separator();
            self.detail(ui, actions);
        }
    }

    fn inventory(&mut self, ui: &mut Ui, active: Option<&Path>) {
        let colors = Theme::for_ui(ui);
        let query = self.search.to_lowercase();
        let matches: Vec<_> = self
            .entries
            .iter()
            .filter(|e| {
                query.is_empty()
                    || e.id.to_lowercase().contains(&query)
                    || e.state.to_lowercase().contains(&query)
                    || e.modified.contains(&query)
            })
            .collect();
        let mut requested = None;
        let width = ui.available_width();
        ui.set_width(width);
        if matches.is_empty() && !self.entries.is_empty() {
            ui.weak("No matches");
        }
        ScrollArea::vertical()
            .id_salt("history-list")
            .auto_shrink([false, false])
            .show_rows(ui, 52.0, matches.len(), |ui, range| {
                for entry in &matches[range] {
                    let current = active.is_some() && entry.plain.as_deref() == active;
                    let stamp = entry
                        .modified
                        .get(..16)
                        .unwrap_or(&entry.modified)
                        .replace('T', " ");
                    let label = if current { "Recording" } else { &entry.state };
                    let title = short_id(&entry.id);
                    let selected = self.selected.as_ref() == Some(&entry.id);
                    let (rect, response) = ui.allocate_exact_size(
                        vec2(ui.available_width(), 52.0),
                        egui::Sense::click(),
                    );
                    let painter = ui.painter_at(rect);
                    painter.rect_filled(
                        rect,
                        5.0,
                        if selected {
                            colors.selection
                        } else if response.hovered() {
                            colors.hover
                        } else {
                            colors.panel_alt
                        },
                    );
                    let fg = if selected { colors.text } else { colors.muted };
                    let state_color = if selected {
                        colors.text
                    } else {
                        match label {
                            "Unconfirmed" | "Incomplete" | "Unavailable" => colors.warning,
                            "Closed" | "Recording" => colors.success,
                            "Appendix" => colors.accent,
                            _ => colors.muted,
                        }
                    };
                    painter.text(
                        rect.left_top() + vec2(10.0, 7.0),
                        egui::Align2::LEFT_TOP,
                        &title,
                        egui::FontId::proportional(14.0),
                        colors.text,
                    );
                    painter.text(
                        rect.left_bottom() + vec2(10.0, -6.0),
                        egui::Align2::LEFT_BOTTOM,
                        format!("{stamp} UTC"),
                        egui::FontId::proportional(11.0),
                        fg,
                    );
                    painter.text(
                        rect.right_bottom() + vec2(-9.0, -6.0),
                        egui::Align2::RIGHT_BOTTOM,
                        label,
                        egui::FontId::proportional(11.0),
                        state_color,
                    );
                    response.widget_info(|| {
                        egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, &title)
                    });
                    if response.on_hover_text(&entry.id).clicked() {
                        requested = Some(entry.id.clone());
                    }
                }
            });
        if let Some(id) = requested {
            self.select(ui.ctx(), id);
        }
    }

    fn show_tabs(&mut self, ui: &mut Ui) {
        let mut go = None;
        let mut close = None;
        ScrollArea::horizontal()
            .id_salt("history-tabs")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for id in &self.tabs {
                        ui.push_id(id, |ui| {
                            if ui
                                .selectable_label(self.selected.as_ref() == Some(id), short_id(id))
                                .on_hover_text(id)
                                .clicked()
                            {
                                go = Some(id.clone());
                            }
                            if ui.small_button("×").on_hover_text("Close tab").clicked() {
                                close = Some(id.clone());
                            }
                        });
                    }
                });
            });
        if let Some(id) = close {
            self.tabs.retain(|t| t != &id);
            if self.selected.as_ref() == Some(&id) {
                self.selected = None;
                self.preview = None;
                go = self.tabs.last().cloned();
            }
        }
        if let Some(id) = go {
            self.select(ui.ctx(), id);
        }
    }

    fn detail(&mut self, ui: &mut Ui, actions: &mut ControlBarState) {
        let colors = Theme::for_ui(ui);
        self.show_tabs(ui);
        let Some(p) = &self.preview else {
            ui.add_space(18.0);
            if self.read.is_some() {
                ui.label("Loading selection…");
            } else {
                ui.strong("Choose a saved session or appendix");
                ui.label("Each session groups plain text and its detailed journal. An appendix shows only the speech linked to that Live document.");
                ui.add_space(8.0);
                ui.weak("Unconfirmed sessions may still be open, interrupted or from an older version. Missing files do not prevent recovery of the rest.");
            }
            return;
        };
        ui.separator();
        let entry = &p.entry;
        ui.horizontal_wrapped(|ui| {
            ui.strong(&entry.state);
            ui.weak(format!("{} bytes", entry.bytes));
            if ui.small_button("Copy ID").clicked() {
                ui.ctx().copy_text(entry.id.clone());
                self.notice = "Copied ID".into();
            }
        });
        if entry.state == "Incomplete" || entry.state == "Unconfirmed" {
            let warning = if p.recovered.is_empty() {
                "Check recovered text before copying. This session may be open, interrupted or from an older version."
            } else {
                "Check Journal text for speech saved before the last plain file update. The two versions may differ."
            };
            ui.colored_label(colors.warning, warning);
        }
        for note in &p.warnings {
            ui.colored_label(colors.warning, note);
        }
        for (name, path) in [
            ("Plain", &entry.plain),
            ("Detailed", &entry.detailed),
            ("Appendix", &entry.message),
        ] {
            if let Some(path) = path
                && let Some(folder) = &self.folder
            {
                ui.push_id(name, |ui| {
                    file_actions(ui, name, folder, path, actions, &mut self.notice);
                });
            }
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            let primary = if entry.message.is_some() {
                "Message"
            } else {
                "Text"
            };
            for (idx, (label, body)) in [
                (primary, &p.text),
                ("Timeline", &p.timeline),
                ("NDJSON", &p.journal),
                ("Typed only", &p.typed),
                ("Journal text", &p.recovered),
            ]
            .into_iter()
            .enumerate()
            {
                if !body.is_empty() {
                    ui.selectable_value(&mut self.section, idx, label);
                }
            }
        });
        Self::preview_text(ui, p, self.section, &mut self.notice);
    }

    fn preview_text(ui: &mut Ui, p: &Preview, section: usize, notice: &mut String) {
        let colors = Theme::for_ui(ui);
        let entry = &p.entry;
        let body = [&p.text, &p.timeline, &p.journal, &p.typed, &p.recovered][section];
        if body.is_empty() {
            ui.weak("No readable text in this file.");
            return;
        }
        let copy_label = if !p.warnings.is_empty() {
            "Copy preview"
        } else if entry.message.is_some() && section == 0 {
            "Copy message"
        } else {
            "Copy text"
        };
        ui.horizontal_wrapped(|ui| {
            if ui.button(copy_label).clicked() {
                ui.ctx().copy_text(body.clone());
                *notice = "Copied selected text".into();
            }
            if body.len() > 64 * 1024 {
                ui.weak("Long preview. Copy includes all loaded text.");
            }
        });
        ui.add_space(5.0);
        egui::Frame::new()
            .fill(colors.bg)
            .inner_margin(12.0)
            .corner_radius(5.0)
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt(("history-body", &entry.id, section))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let end = body.floor_char_boundary(64 * 1024);
                        if section == 0
                            && entry.message.is_some()
                            && body.contains("Appendix (typed)\n")
                        {
                            render_interwoven_message_preview(ui, &body[..end], colors);
                        } else {
                            ui.add(egui::Label::new(&body[..end]).selectable(true).wrap());
                        }
                    });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    #[test]
    fn obsolete_read_error_cannot_replace_latest_selection_or_escape_folder_switch()
    -> eyre::Result<()> {
        let temp = tempfile::tempdir()?;
        fs::write(temp.path().join("latest.plain.txt"), "selected")?;
        let ctx = Context::default();
        let mut view = HistoryView::default();
        view.set_folder(Some(TranscriptFolder::fixture(temp.path().to_owned())));
        view.select(&ctx, "missing".into());
        view.select(&ctx, "latest".into());
        view.select(&ctx, "latest".into());
        let deadline = Instant::now() + Duration::from_secs(8);
        while view.read.is_some() || view.list.is_some() {
            view.poll(&ctx);
            assert!(Instant::now() < deadline, "history read stalled");
            std::thread::yield_now();
        }
        assert_eq!(view.error, "");
        assert_eq!(view.tabs, ["missing", "latest"]);
        assert_eq!(view.preview.as_ref().unwrap().text, "selected");
        view.set_folder(None);
        assert!(view.entries.is_empty() && view.tabs.is_empty() && view.preview.is_none());
        assert!(view.selected.is_none() && view.read.is_none());
        Ok(())
    }
}

fn render_interwoven_message_preview(ui: &mut Ui, body: &str, colors: &Theme) {
    let mut blocks = Vec::new();
    let mut current_is_appendix = false;
    let mut current = String::new();
    for line in body.lines() {
        if line == "Appendix (typed)" {
            if !current.trim().is_empty() {
                blocks.push((current_is_appendix, current.trim().to_owned()));
            }
            current.clear();
            current_is_appendix = true;
            continue;
        }
        if current_is_appendix && line.is_empty() {
            if !current.trim().is_empty() {
                blocks.push((true, current.trim().to_owned()));
            }
            current.clear();
            current_is_appendix = false;
            continue;
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(line);
    }
    if !current.trim().is_empty() {
        blocks.push((current_is_appendix, current.trim().to_owned()));
    }

    for (index, (is_appendix, content)) in blocks.into_iter().enumerate() {
        if index > 0 {
            ui.add_space(7.0);
            ui.separator();
            ui.add_space(5.0);
        }
        if is_appendix {
            ui.colored_label(colors.accent, "Appendix (typed)");
            ui.add(
                egui::Label::new(RichText::new(content).size(15.0))
                    .selectable(true)
                    .wrap(),
            );
        } else {
            ui.colored_label(colors.muted, "Dictation");
            ui.add(
                egui::Label::new(RichText::new(content).size(16.0))
                    .selectable(true)
                    .wrap(),
            );
        }
    }
}

fn short_id(id: &str) -> String {
    if let Some(s) = id.strip_prefix("message:") {
        return format!("Appendix · {}", &s[..s.floor_char_boundary(8)]);
    }
    let s = id.strip_prefix("file:").unwrap_or(id);
    if s.len() > 28 {
        format!("{}…", &s[..s.floor_char_boundary(27)])
    } else {
        s.to_owned()
    }
}

fn file_actions(
    ui: &mut Ui,
    label: &str,
    folder: &TranscriptFolder,
    path: &Path,
    actions: &mut ControlBarState,
    notice: &mut String,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(label).on_hover_text(path.display().to_string());
        if ui
            .small_button("Open")
            .on_hover_text("Open in VS Code")
            .clicked()
        {
            actions.open_history_file(folder.clone(), path.to_owned(), false, ui.ctx().clone());
        }
        if ui.small_button("Reveal").clicked() {
            actions.open_history_file(folder.clone(), path.to_owned(), true, ui.ctx().clone());
        }
        if ui.small_button("Copy path").clicked() {
            ui.ctx().copy_text(path.display().to_string());
            *notice = format!("Copied {label} path");
        }
    });
}
