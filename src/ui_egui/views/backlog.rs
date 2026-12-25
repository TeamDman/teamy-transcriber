//! Resident daemon status, active microphone leases/sessions, and sortable transcription backlog.

use super::backlog_sort_column::BacklogSortColumn;
use super::backlog_view_state::BacklogViewState;
use super::format_count;
use super::pill;
use crate::daemon::BacklogEntry;
use crate::daemon::BacklogJobState;
use crate::daemon::DaemonStatusReport;
use crate::daemon::InferencePriority;
use crate::daemon::SessionId;
use crate::ui_egui::daemon_bridge::StudioDaemonBridge;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Button;
use eframe::egui::Color32;
use eframe::egui::Frame;
use eframe::egui::Margin;
use eframe::egui::RichText;
use eframe::egui::ScrollArea;
use eframe::egui::Stroke;
use eframe::egui::Ui;
use egui_extras::Column;
use egui_extras::TableBuilder;

/// Render the Backlog & Daemon Sessions view without blocking the render thread.
pub fn show(ui: &mut Ui, state: &mut BacklogViewState, daemon: &StudioDaemonBridge) {
    state.poll_attuned();
    let status = daemon.status_snapshot();
    let mut entries = daemon.backlog_snapshot();
    state.sort_entries(&mut entries);

    show_daemon_summary_card(ui, &status);
    ui.add_space(10.0);
    show_active_sessions_section(ui, state, &status, daemon);
    ui.add_space(10.0);
    show_backlog_table(ui, state, &entries);
}

fn show_daemon_summary_card(ui: &mut Ui, status: &DaemonStatusReport) {
    Frame::new()
        .fill(StudioTheme::PANEL_ALT)
        .stroke(Stroke::new(1.0, StudioTheme::BORDER))
        .corner_radius(6.0)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Resident Daemon").strong().size(15.0));
                if status.running {
                    pill(ui, "RUNNING", StudioTheme::SUCCESS);
                } else {
                    pill(ui, "STANDBY", StudioTheme::MUTED);
                }
                if let Some(pid) = status.pid {
                    ui.label(
                        RichText::new(format!("PID {pid}"))
                            .monospace()
                            .color(StudioTheme::MUTED),
                    );
                }
                ui.separator();
                ui.label(
                    RichText::new(format!(
                        "{} · {} · {} queued · {} running",
                        format_count(status.active_leases.len(), "mic lease", "mic leases"),
                        format_count(status.active_sessions.len(), "session", "sessions"),
                        status.backlog_queued,
                        status.backlog_running,
                    ))
                    .color(StudioTheme::TEXT),
                );
                ui.separator();
                let idle_label = if status.idle_timeout_minutes == 0 {
                    "Idle exit: disabled".to_owned()
                } else if let Some(remaining) = status.idle_remaining_secs {
                    format!("Idle exit in {remaining}s")
                } else {
                    format!("Idle timeout: {}m", status.idle_timeout_minutes)
                };
                ui.label(RichText::new(idle_label).small().color(StudioTheme::MUTED));
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Shared Models:").small().strong());
                model_badge(ui, "Whisper", status.models.whisper_loaded);
                model_badge(ui, "PhoneticXeus", status.models.phone_loaded);
                model_badge(ui, "Silero VAD", status.models.vad_loaded);
                if let Some(endpoint) = &status.endpoint {
                    ui.separator();
                    ui.label(
                        RichText::new(endpoint)
                            .small()
                            .monospace()
                            .color(StudioTheme::MUTED),
                    );
                }
            });

            if !status.active_leases.is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Mic Leases:").small().strong());
                    for lease in &status.active_leases {
                        let shared = if lease.active_sessions > 1 {
                            format!(
                                "{} ({} shared sessions)",
                                lease.device_key, lease.active_sessions
                            )
                        } else {
                            format!("{} (1 session)", lease.device_key)
                        };
                        pill(ui, shared, StudioTheme::ACCENT);
                    }
                });
            }
        });
}

fn model_badge(ui: &mut Ui, name: &str, loaded: bool) {
    let (state_text, color) = if loaded {
        ("loaded", StudioTheme::SUCCESS)
    } else {
        ("standby", StudioTheme::MUTED)
    };
    pill(ui, format!("{name}: {state_text}"), color);
}

fn show_active_sessions_section(
    ui: &mut Ui,
    state: &mut BacklogViewState,
    status: &DaemonStatusReport,
    daemon: &StudioDaemonBridge,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Active Sessions").strong().size(14.0));
        ui.label(
            RichText::new(format!("({})", status.active_sessions.len()))
                .small()
                .color(StudioTheme::MUTED),
        );
        if state.attuned_session_id.is_some() && ui.small_button("Detach attune").clicked() {
            state.detach_attune();
        }
    });

    if let Some(error) = &state.attune_error {
        ui.label(RichText::new(error).small().color(StudioTheme::DANGER));
    }

    if status.active_sessions.is_empty() {
        ui.label(
            RichText::new("No active microphone sessions leased through the daemon.")
                .small()
                .color(StudioTheme::MUTED),
        );
    } else {
        Frame::new()
            .fill(StudioTheme::PANEL_ALT)
            .stroke(Stroke::new(1.0, StudioTheme::BORDER))
            .corner_radius(6.0)
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                for session in &status.active_sessions {
                    ui.horizontal_wrapped(|ui| {
                        let short_id = &session.session_id[..session.session_id.len().min(8)];
                        ui.label(
                            RichText::new(short_id)
                                .monospace()
                                .color(StudioTheme::ACCENT),
                        );
                        pill(ui, format!("{:?}", session.kind), StudioTheme::TEXT);
                        ui.label(RichText::new(&session.label).strong());
                        ui.label(
                            RichText::new(format!("{} · {}", session.device_key, session.mode))
                                .small()
                                .color(StudioTheme::MUTED),
                        );
                        if let Ok(parsed_id) = SessionId::parse(&session.session_id) {
                            let is_attuned = state.attuned_session_id == Some(parsed_id);
                            let attune_label = if is_attuned { "Attuned" } else { "Attune" };
                            if ui.small_button(attune_label).clicked() {
                                if is_attuned {
                                    state.detach_attune();
                                } else {
                                    match daemon.attune_session(parsed_id) {
                                        Ok(rx) => state.attach_attune(parsed_id, rx),
                                        Err(error) => {
                                            state.attune_error = Some(format!("{error:#}"));
                                        }
                                    }
                                }
                            }
                            if ui.small_button("Stop").clicked() {
                                daemon.stop_session(parsed_id);
                            }
                        }
                    });
                }
            });
    }

    if let Some(attuned_id) = state.attuned_session_id {
        ui.add_space(6.0);
        Frame::new()
            .fill(StudioTheme::PANEL_ALT)
            .stroke(Stroke::new(1.0, StudioTheme::ACCENT_DIM))
            .corner_radius(6.0)
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(
                    RichText::new(format!("Attuned live stream · {attuned_id}"))
                        .small()
                        .strong()
                        .color(StudioTheme::ACCENT),
                );
                ScrollArea::vertical()
                    .id_salt("daemon_attuned_events")
                    .max_height(110.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if state.attuned_events.is_empty() {
                            ui.label(
                                RichText::new("Waiting for utterances on this session...")
                                    .small()
                                    .color(StudioTheme::MUTED),
                            );
                        } else {
                            for line in &state.attuned_events {
                                ui.label(RichText::new(line).small().monospace());
                            }
                        }
                    });
            });
    }
}

fn show_backlog_table(ui: &mut Ui, state: &mut BacklogViewState, entries: &[BacklogEntry]) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Transcription Backlog").strong().size(14.0));
        ui.label(
            RichText::new(format!("({})", entries.len()))
                .small()
                .color(StudioTheme::MUTED),
        );
        ui.label(
            RichText::new("Live utterances always preempt queued batch file jobs.")
                .small()
                .color(StudioTheme::MUTED),
        );
    });
    ui.add_space(4.0);

    if entries.is_empty() {
        ui.label(
            RichText::new(
                "Backlog is empty. Queued, running, and recent transcription jobs appear here.",
            )
            .small()
            .color(StudioTheme::MUTED),
        );
        return;
    }

    TableBuilder::new(ui)
        .id_salt("daemon_transcription_backlog")
        .striped(true)
        .resizable(true)
        .cell_layout(eframe::egui::Layout::left_to_right(
            eframe::egui::Align::Center,
        ))
        .column(Column::initial(92.0).at_least(76.0))
        .column(Column::initial(96.0).at_least(76.0))
        .column(Column::initial(130.0).at_least(96.0))
        .column(Column::remainder().at_least(160.0))
        .column(Column::initial(160.0).at_least(120.0))
        .column(Column::initial(160.0).at_least(120.0))
        .header(24.0, |mut header| {
            header.col(|ui| sortable_header(ui, state, BacklogSortColumn::Priority));
            header.col(|ui| sortable_header(ui, state, BacklogSortColumn::State));
            header.col(|ui| sortable_header(ui, state, BacklogSortColumn::Kind));
            header.col(|ui| sortable_header(ui, state, BacklogSortColumn::Source));
            header.col(|ui| sortable_header(ui, state, BacklogSortColumn::Submitted));
            header.col(|ui| {
                ui.label(RichText::new("Started").strong());
            });
        })
        .body(|body| {
            body.rows(24.0, entries.len(), |mut row| {
                let entry = &entries[row.index()];
                row.col(|ui| {
                    let (label, color) = priority_style(entry.priority);
                    pill(ui, label, color);
                });
                row.col(|ui| {
                    let (label, color) = state_style(entry.state);
                    pill(ui, label, color);
                });
                row.col(|ui| {
                    ui.label(entry.kind.label());
                });
                row.col(|ui| {
                    let text = if let Some(error) = &entry.error {
                        format!("{} ({error})", entry.source_label)
                    } else {
                        entry.source_label.clone()
                    };
                    ui.label(text);
                });
                row.col(|ui| {
                    ui.label(
                        RichText::new(compact_timestamp(&entry.submitted_at))
                            .small()
                            .monospace()
                            .color(StudioTheme::MUTED),
                    );
                });
                row.col(|ui| {
                    let started = entry.started_at.as_deref().map_or("-", compact_timestamp);
                    ui.label(
                        RichText::new(started)
                            .small()
                            .monospace()
                            .color(StudioTheme::MUTED),
                    );
                });
            });
        });
}

fn sortable_header(ui: &mut Ui, state: &mut BacklogViewState, column: BacklogSortColumn) {
    let indicator = if state.sort_column == column {
        if state.sort_descending { " v" } else { " ^" }
    } else {
        ""
    };
    let label = format!("{}{indicator}", column.label());
    let text = if state.sort_column == column {
        RichText::new(label).strong().color(StudioTheme::ACCENT)
    } else {
        RichText::new(label).strong()
    };
    if ui.add(Button::new(text).frame(false)).clicked() {
        state.toggle_sort(column);
    }
}

const fn priority_style(priority: InferencePriority) -> (&'static str, Color32) {
    match priority {
        InferencePriority::Live => ("LIVE", StudioTheme::SUCCESS),
        InferencePriority::Batch => ("BATCH", StudioTheme::MUTED),
    }
}

const fn state_style(state: BacklogJobState) -> (&'static str, Color32) {
    match state {
        BacklogJobState::Running => ("Running", StudioTheme::ACCENT),
        BacklogJobState::Queued => ("Queued", StudioTheme::WARNING),
        BacklogJobState::Completed => ("Completed", StudioTheme::SUCCESS),
        BacklogJobState::Failed => ("Failed", StudioTheme::DANGER),
        BacklogJobState::Cancelled => ("Cancelled", StudioTheme::MUTED),
    }
}

fn compact_timestamp(rfc3339: &str) -> &str {
    rfc3339.split_once('T').map_or(rfc3339, |(_, time)| time)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::BacklogJobKind;
    use crate::daemon::ModelResidencySummary;
    use eframe::egui::Context;

    #[test]
    fn backlog_view_renders_summary_and_priority_table_without_panicking() {
        let ctx = Context::default();
        StudioTheme::apply(&ctx);
        let mut state = BacklogViewState::default();
        let status = DaemonStatusReport {
            running: true,
            pid: Some(4242),
            endpoint: Some(r"\\.\pipe\teamy-transcriber-test".into()),
            started_at: Some("2026-12-24T12:00:00.000Z".into()),
            idle_timeout_minutes: 15,
            studio_windows: 1,
            models: ModelResidencySummary {
                whisper_loaded: true,
                whisper_model_dir: None,
                phone_loaded: false,
                phone_model_dir: None,
                vad_loaded: true,
            },
            active_leases: Vec::new(),
            active_sessions: Vec::new(),
            backlog_queued: 1,
            backlog_running: 1,
            idle_remaining_secs: None,
        };
        let mut entries = vec![
            BacklogEntry {
                id: 1,
                priority: InferencePriority::Batch,
                kind: BacklogJobKind::FileTranscription,
                source_label: "interview.wav".into(),
                state: BacklogJobState::Queued,
                submitted_at: "2026-12-24T12:00:00.000Z".into(),
                started_at: None,
                completed_at: None,
                error: None,
            },
            BacklogEntry {
                id: 2,
                priority: InferencePriority::Live,
                kind: BacklogJobKind::LiveUtterance,
                source_label: "Studio mic".into(),
                state: BacklogJobState::Running,
                submitted_at: "2026-12-24T12:00:01.000Z".into(),
                started_at: Some("2026-12-24T12:00:01.050Z".into()),
                completed_at: None,
                error: None,
            },
        ];
        state.sort_entries(&mut entries);
        let mut output = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
            show_daemon_summary_card(ui, &status);
            show_backlog_table(ui, &mut state, &entries);
        });
        output.textures_delta.clear();
    }
}
