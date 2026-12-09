//! Dedicated tracing event log powered by `teamy_tracing`'s live buffer.

use eframe::egui::Ui;
use teamy_tracing::capture::LogBuffer;
use teamy_tracing::capture::LogLevel;
use teamy_tracing::gui::LogView;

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
    state.view.show(ui, buffer);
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
