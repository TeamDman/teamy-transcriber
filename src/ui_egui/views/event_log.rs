//! Dedicated tracing event log powered by `teamy_tracing`'s live buffer.

use crate::ui_egui::theme::StudioTheme;
use eframe::egui::CollapsingHeader;
use eframe::egui::Color32;
use eframe::egui::ComboBox;
use eframe::egui::Frame;
use eframe::egui::Label;
use eframe::egui::RichText;
use eframe::egui::ScrollArea;
use eframe::egui::Ui;
use teamy_tracing::capture::LogBuffer;
use teamy_tracing::capture::LogLevel;
use teamy_tracing::capture::LogRecord;
use teamy_tracing::capture::LogValue;
use teamy_tracing::gui::DiagnosticReportView;
use teamy_tracing::gui::LogView;
use teamy_tracing::gui::escape_display;

/// State owned by the event-log view.
#[derive(Debug)]
pub struct EventLogViewState {
    pub view: LogView,
}

impl Default for EventLogViewState {
    fn default() -> Self {
        let view = LogView {
            minimum_level: LogLevel::Info,
            ..LogView::default()
        };
        Self { view }
    }
}

/// Render the event-log view.
pub fn show(ui: &mut Ui, state: &mut EventLogViewState, buffer: &LogBuffer) {
    ui.horizontal(|ui| {
        if ui.button("Copy diagnostics").clicked() {
            ui.ctx().copy_text(diagnostic_text(buffer));
        }
        if ui.button("Clear").clicked() {
            let mut cursor = 0;
            let _ = buffer.records_since(&mut cursor);
            buffer.acknowledge_through(cursor);
        }
    });
    ui.separator();
    // The shared LogView handles filtering but its renderer fixes severity
    // colors and diagnostic backgrounds. Use its model with Studio's palette.
    let filter = &mut state.view;
    ui.horizontal_wrapped(|ui| {
        ui.label("Filter");
        ui.text_edit_singleline(&mut filter.filter);
        ComboBox::from_id_salt("minimum_log_level")
            .selected_text(format!("{:?}", filter.minimum_level))
            .show_ui(ui, |ui| {
                for level in [
                    LogLevel::Trace,
                    LogLevel::Debug,
                    LogLevel::Info,
                    LogLevel::Warn,
                    LogLevel::Error,
                ] {
                    ui.selectable_value(&mut filter.minimum_level, level, format!("{level:?}"));
                }
            });
        ui.checkbox(&mut filter.follow_tail, "Follow latest");
    });

    let mut cursor = 0;
    let events = buffer.records_since(&mut cursor);
    let first = cursor.saturating_sub(events.len());
    let rows: Vec<_> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| filter.matches(event))
        .collect();
    ui.horizontal_wrapped(|ui| {
        ui.weak(format!("{} shown · {} retained", rows.len(), events.len()));
        if first != 0 {
            ui.weak(format!("{first} earlier records are no longer retained"));
        }
    });
    let colors = StudioTheme::for_ui(ui);
    ScrollArea::vertical()
        .stick_to_bottom(filter.follow_tail)
        .show(ui, |ui| {
            for (offset, event) in rows {
                let label = format!("{:?} · {}", event.level, escape_display(&event.message));
                let title = RichText::new(label).color(colors.log_color(event.level));
                CollapsingHeader::new(title)
                    .id_salt(("live_log", first + offset))
                    .show(ui, |ui| show_details(ui, event));
            }
        });
}

fn show_details(ui: &mut Ui, event: &LogRecord) {
    ui.monospace(escape_display(&event.target));
    ui.label(format!("Captured: {:?}", event.timestamp));
    if let Some(file) = &event.file {
        let path = escape_display(file);
        ui.monospace(match event.line {
            Some(line) => format!("{path}:{line}"),
            None => path,
        });
    }
    show_fields(ui, &event.fields);
    for (key, span) in event.spans.iter().enumerate() {
        CollapsingHeader::new(format!("in {}", escape_display(&span.name)))
            .id_salt(("span", key))
            .show(ui, |ui| show_fields(ui, &span.fields));
    }
}

fn show_fields(ui: &mut Ui, fields: &[(String, LogValue)]) {
    let colors = StudioTheme::for_ui(ui);
    for (name, value) in fields {
        let name = escape_display(name);
        match value {
            LogValue::Text(text) => {
                ui.monospace(format!("{name}: {}", escape_display(text)));
            }
            LogValue::Report(report) => {
                CollapsingHeader::new(format!("{name}: error details"))
                    .id_salt(name)
                    .show(ui, |ui| {
                        if ui.button("Copy error").clicked() {
                            ui.ctx().copy_text(report.to_string());
                        }
                        let mut job = DiagnosticReportView::new(report).layout_job();
                        for section in &mut job.sections {
                            let format = &mut section.format;
                            format.background = if format.background == Color32::TRANSPARENT {
                                colors.bg
                            } else {
                                colors.selection
                            };
                            format.color = colors.readable_ink(format.color, format.background);
                        }
                        Frame::new()
                            .fill(colors.bg)
                            .inner_margin(10.0)
                            .show(ui, |ui| {
                                ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                                    ui.add(Label::new(job).selectable(true).wrap());
                                });
                            });
                    });
            }
        }
    }
}

/// Format every retained record as plain text.
#[must_use]
pub fn diagnostic_text(buffer: &LogBuffer) -> String {
    let mut cursor = 0;
    buffer.formatted_records_since(&mut cursor).join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_buffer_formats_as_empty_text() {
        assert_eq!(diagnostic_text(&LogBuffer::new()), "");
    }

    #[test]
    fn event_log_defaults_to_info_level() {
        let state = EventLogViewState::default();
        assert_eq!(state.view.minimum_level, LogLevel::Info);
    }
}
