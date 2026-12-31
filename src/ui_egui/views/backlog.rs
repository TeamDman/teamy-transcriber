//! Resident daemon status, active microphone leases/sessions, and sortable transcription backlog.

use super::backlog_sort_column::BacklogSortColumn;
use super::backlog_view_state::BacklogViewState;
use super::format_count;
use crate::daemon::BacklogEntry;
use crate::daemon::BacklogJobState;
use crate::daemon::DaemonStatusReport;
use crate::daemon::InferencePriority;
use crate::daemon::SessionId;
use crate::ui_egui::daemon_bridge::StudioDaemonBridge;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Align;
use eframe::egui::Button;
use eframe::egui::Color32;
use eframe::egui::CornerRadius;
use eframe::egui::FontId;
use eframe::egui::Frame;
use eframe::egui::Label;
use eframe::egui::Layout;
use eframe::egui::Margin;
use eframe::egui::RichText;
use eframe::egui::ScrollArea;
use eframe::egui::Sense;
use eframe::egui::Stroke;
use eframe::egui::StrokeKind;
use eframe::egui::TextFormat;
use eframe::egui::Ui;
use eframe::egui::text::LayoutJob;
use eframe::egui::vec2;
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
    show_active_sessions_section(ui, state, &status, Some(daemon));
    ui.add_space(10.0);
    show_backlog_table(ui, state, &entries);
}

fn section_card(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    let colors = StudioTheme::for_ui(ui);
    Frame::new()
        .fill(colors.panel_alt)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(6.0)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            contents(ui);
        });
}

fn badge(ui: &mut Ui, text: impl Into<String>, color: Color32) {
    let text = text.into();
    let font = FontId::proportional(11.5);
    let galley = ui.painter().layout_no_wrap(text, font, color);
    let pad = vec2(7.0, 2.5);
    let size = galley.size() + pad * 2.0;
    let (rect, _response) = ui.allocate_exact_size(size, Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(4), color.gamma_multiply(0.08));
        painter.rect_stroke(
            rect,
            CornerRadius::same(4),
            Stroke::new(1.0, color.gamma_multiply(0.45)),
            StrokeKind::Inside,
        );
        painter.galley(rect.center() - galley.size() * 0.5, galley, color);
    }
}

fn subtle_divider(ui: &mut Ui) {
    let colors = StudioTheme::for_ui(ui);
    ui.label(RichText::new("|").small().color(colors.border));
}

fn centered_wrap_row(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), 22.0),
        Layout::left_to_right(Align::Center).with_main_wrap(true),
        |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
            contents(ui);
        },
    );
}

fn show_daemon_summary_card(ui: &mut Ui, status: &DaemonStatusReport) {
    let colors = StudioTheme::for_ui(ui);
    section_card(ui, |ui| {
        centered_wrap_row(ui, |ui| {
            ui.label(RichText::new("Resident Daemon").strong().size(15.0));
            if status.running {
                badge(ui, "RUNNING", colors.success);
            } else {
                badge(ui, "STANDBY", colors.muted);
            }
            if let Some(pid) = status.pid {
                ui.label(
                    RichText::new(format!("PID {pid}"))
                        .small()
                        .monospace()
                        .color(colors.muted),
                );
            }
            subtle_divider(ui);
            ui.label(
                RichText::new(format!(
                    "{} · {} · {} queued · {} running",
                    format_count(status.active_leases.len(), "mic lease", "mic leases"),
                    format_count(status.active_sessions.len(), "session", "sessions"),
                    status.backlog_queued,
                    status.backlog_running,
                ))
                .color(colors.text),
            );
            subtle_divider(ui);
            let idle_label = if status.idle_timeout_minutes == 0 {
                "Idle exit: disabled".to_owned()
            } else if let Some(remaining) = status.idle_remaining_secs {
                format!("Idle exit in {remaining}s")
            } else {
                format!("Idle timeout: {}m", status.idle_timeout_minutes)
            };
            ui.label(RichText::new(idle_label).small().color(colors.muted));
        });

        ui.add_space(8.0);
        centered_wrap_row(ui, |ui| {
            ui.label(
                RichText::new("Shared Models")
                    .small()
                    .strong()
                    .color(colors.muted),
            );
            model_badge(ui, status.models.word_label(), status.models.has_words());
            model_badge(ui, "PhoneticXeus", status.models.phone_loaded);
            model_badge(ui, "Silero VAD", status.models.vad_loaded);
            if let Some(endpoint) = &status.endpoint {
                subtle_divider(ui);
                ui.add(
                    Label::new(
                        RichText::new(endpoint)
                            .small()
                            .monospace()
                            .color(colors.muted),
                    )
                    .truncate(),
                )
                .on_hover_text(endpoint);
            }
        });

        if !status.active_leases.is_empty() {
            ui.add_space(8.0);
            centered_wrap_row(ui, |ui| {
                ui.label(
                    RichText::new("Mic Leases")
                        .small()
                        .strong()
                        .color(colors.muted),
                );
                for lease in &status.active_leases {
                    let shared = if lease.active_sessions > 1 {
                        format!(
                            "{} ({} shared sessions)",
                            lease.device_key, lease.active_sessions
                        )
                    } else {
                        format!("{} (1 session)", lease.device_key)
                    };
                    badge(ui, shared, colors.accent);
                }
            });
        }
    });
}

fn model_badge(ui: &mut Ui, name: &str, loaded: bool) {
    let colors = StudioTheme::for_ui(ui);
    let (state_text, color) = if loaded {
        ("loaded", colors.success)
    } else {
        ("standby", colors.muted)
    };
    badge(ui, format!("{name}: {state_text}"), color);
}

fn show_active_sessions_section(
    ui: &mut Ui,
    state: &mut BacklogViewState,
    status: &DaemonStatusReport,
    daemon: Option<&StudioDaemonBridge>,
) {
    let colors = StudioTheme::for_ui(ui);
    section_card(ui, |ui| {
        centered_wrap_row(ui, |ui| {
            ui.label(RichText::new("Active Sessions").strong().size(14.0));
            ui.label(
                RichText::new(format!("({})", status.active_sessions.len()))
                    .small()
                    .color(colors.muted),
            );
            if state.attuned_session_id.is_some() && ui.small_button("Detach attune").clicked() {
                state.detach_attune();
            }
        });

        if let Some(error) = &state.attune_error {
            ui.add_space(4.0);
            ui.label(RichText::new(error).small().color(colors.danger));
        }

        ui.add_space(6.0);
        if status.active_sessions.is_empty() {
            ui.label(
                RichText::new("No active microphone sessions leased through the daemon.")
                    .small()
                    .color(colors.muted),
            );
        } else {
            for (index, session) in status.active_sessions.iter().enumerate() {
                if index > 0 {
                    ui.add_space(4.0);
                }
                centered_wrap_row(ui, |ui| {
                    let short_id = &session.session_id[..session.session_id.len().min(8)];
                    ui.label(
                        RichText::new(short_id)
                            .small()
                            .monospace()
                            .color(colors.accent),
                    );
                    badge(ui, session.kind.label(), colors.accent);
                    ui.label(RichText::new(&session.label).strong());
                    ui.label(
                        RichText::new(format!("{} · {}", session.device_key, session.mode))
                            .small()
                            .color(colors.muted),
                    );
                    if let Ok(parsed_id) = SessionId::parse(&session.session_id) {
                        let is_attuned = state.attuned_session_id == Some(parsed_id);
                        let attune_label = if is_attuned { "Attuned" } else { "Attune" };
                        if ui.small_button(attune_label).clicked()
                            && let Some(daemon) = daemon
                        {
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
                        if ui.small_button("Stop").clicked()
                            && let Some(daemon) = daemon
                        {
                            daemon.stop_session(parsed_id);
                        }
                    }
                });
            }
        }

        if let Some(attuned_id) = state.attuned_session_id {
            show_attuned_panel(ui, state, attuned_id);
        }
    });
}

fn show_attuned_panel(ui: &mut Ui, state: &BacklogViewState, attuned_id: SessionId) {
    let colors = StudioTheme::for_ui(ui);
    ui.add_space(8.0);
    Frame::new()
        .fill(colors.bg)
        .stroke(Stroke::new(1.0, colors.selection))
        .corner_radius(4.0)
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(format!("Attuned live stream · {attuned_id}"))
                    .small()
                    .strong()
                    .color(colors.accent),
            );
            ui.add_space(2.0);
            ScrollArea::vertical()
                .id_salt("daemon_attuned_events")
                .max_height(110.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    if state.attuned_events.is_empty() {
                        ui.label(
                            RichText::new("Waiting for utterances on this session...")
                                .small()
                                .color(colors.muted),
                        );
                    } else {
                        for line in &state.attuned_events {
                            ui.label(RichText::new(line).small().monospace());
                        }
                    }
                });
        });
}

fn show_backlog_heading(ui: &mut Ui, count: usize) {
    let colors = StudioTheme::for_ui(ui);
    centered_wrap_row(ui, |ui| {
        ui.label(RichText::new("Transcription Backlog").strong().size(14.0));
        ui.label(
            RichText::new(format!("({count})"))
                .small()
                .color(colors.muted),
        );
        subtle_divider(ui);
        ui.label(
            RichText::new("Live utterances always preempt queued batch file jobs.")
                .small()
                .color(colors.muted),
        );
    });
}

fn show_backlog_table(ui: &mut Ui, state: &mut BacklogViewState, entries: &[BacklogEntry]) {
    let colors = StudioTheme::for_ui(ui);
    section_card(ui, |ui| {
        show_backlog_heading(ui, entries.len());
        ui.add_space(6.0);

        if entries.is_empty() {
            ui.label(
                RichText::new(
                    "Backlog is empty. Queued, running, and recent transcription jobs appear here.",
                )
                .small()
                .color(colors.muted),
            );
            return;
        }

        TableBuilder::new(ui)
            .id_salt("daemon_transcription_backlog")
            .striped(true)
            .resizable(true)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::initial(80.0).at_least(72.0))
            .column(Column::initial(98.0).at_least(86.0))
            .column(Column::initial(128.0).at_least(100.0))
            .column(Column::remainder().at_least(200.0).clip(true))
            .column(Column::initial(114.0).at_least(96.0))
            .column(Column::initial(114.0).at_least(96.0))
            .header(26.0, |mut header| {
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
                body.rows(28.0, entries.len(), |mut row| {
                    let entry = &entries[row.index()];
                    row.col(|ui| {
                        let (label, color) = priority_style(colors, entry.priority);
                        badge(ui, label, color);
                    });
                    row.col(|ui| {
                        let (label, color) = state_style(colors, entry.state);
                        badge(ui, label, color);
                    });
                    row.col(|ui| {
                        ui.add(Label::new(entry.kind.label()).truncate());
                    });
                    row.col(|ui| {
                        let mut job = LayoutJob::default();
                        job.append(
                            &entry.source_label,
                            0.0,
                            TextFormat::simple(FontId::proportional(13.0), colors.text),
                        );
                        let hover_text = if let Some(error) = &entry.error {
                            job.append(
                                &format!("  - {error}"),
                                0.0,
                                TextFormat::simple(FontId::proportional(12.0), colors.danger),
                            );
                            format!("{}\n{}", entry.source_label, error)
                        } else {
                            entry.source_label.clone()
                        };
                        ui.add(Label::new(job).truncate()).on_hover_text(hover_text);
                    });
                    row.col(|ui| {
                        ui.label(
                            RichText::new(compact_timestamp(&entry.submitted_at))
                                .small()
                                .monospace()
                                .color(colors.muted),
                        );
                    });
                    row.col(|ui| {
                        let started = entry.started_at.as_deref().map_or("-", compact_timestamp);
                        ui.label(
                            RichText::new(started)
                                .small()
                                .monospace()
                                .color(colors.muted),
                        );
                    });
                });
            });
    });
}

fn sortable_header(ui: &mut Ui, state: &mut BacklogViewState, column: BacklogSortColumn) {
    let colors = StudioTheme::for_ui(ui);
    let indicator = if state.sort_column == column {
        if state.sort_descending { " v" } else { " ^" }
    } else {
        ""
    };
    let label = format!("{}{indicator}", column.label());
    let text = if state.sort_column == column {
        RichText::new(label).strong().color(colors.accent)
    } else {
        RichText::new(label).strong()
    };
    if ui.add(Button::new(text).frame(false)).clicked() {
        state.toggle_sort(column);
    }
}

const fn priority_style(
    colors: &StudioTheme,
    priority: InferencePriority,
) -> (&'static str, Color32) {
    match priority {
        InferencePriority::Live => ("LIVE", colors.success),
        InferencePriority::Batch => ("BATCH", colors.muted),
    }
}

const fn state_style(colors: &StudioTheme, state: BacklogJobState) -> (&'static str, Color32) {
    match state {
        BacklogJobState::Running => ("Running", colors.accent),
        BacklogJobState::Queued => ("Queued", colors.warning),
        BacklogJobState::Completed => ("Completed", colors.success),
        BacklogJobState::Failed => ("Failed", colors.danger),
        BacklogJobState::Cancelled => ("Cancelled", colors.muted),
    }
}

fn compact_timestamp(rfc3339: &str) -> &str {
    rfc3339.split_once('T').map_or(rfc3339, |(_, time)| time)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::BacklogJobKind;
    use crate::daemon::MicLeaseInfo;
    use crate::daemon::MicSessionKind;
    use crate::daemon::ModelResidencySummary;
    use crate::daemon::SessionInfo;
    use crate::daemon::StudioWindowReply;
    use crate::ui_egui::nav::NavRailState;
    use crate::ui_egui::nav::PageKind;
    use crate::ui_egui::nav::nav_rail;
    use crate::ui_egui::window_capture::WindowCapture;
    use eframe::egui::CentralPanel;
    use eframe::egui::Context;
    use eframe::egui::RawInput;
    use eframe::egui::ViewportCommand;
    use std::sync::Arc;
    use std::sync::Mutex;
    use tokio::sync::oneshot;

    fn sample_status() -> DaemonStatusReport {
        let studio_session = "11111111-2222-3333-4444-555555555555";
        let cli_session = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        DaemonStatusReport {
            running: true,
            pid: Some(4242),
            endpoint: Some(r"\\.\pipe\teamy-transcriber-daemon-showcase".into()),
            started_at: Some("2026-12-25T06:40:00.000Z".into()),
            idle_timeout_minutes: 15,
            studio_windows: 1,
            window_streams: 0,
            models: ModelResidencySummary {
                tinyasr_loaded: false,
                tinyasr_model_dir: None,
                whisper_loaded: true,
                whisper_model_dir: None,
                phone_loaded: true,
                phone_device_bytes: None,
                phone_model_dir: None,
                vad_loaded: false,
            },
            active_leases: vec![MicLeaseInfo {
                device_key: "Shure MV7 (USB)".into(),
                active_sessions: 2,
                started_at: "2026-12-25T06:41:00.000Z".into(),
            }],
            active_sessions: vec![
                SessionInfo {
                    session_id: studio_session.into(),
                    device_key: "Shure MV7 (USB)".into(),
                    kind: MicSessionKind::Studio,
                    label: "Studio live transcript".into(),
                    mode: "words-and-phonemes".into(),
                    started_at: "2026-12-25T06:41:00.000Z".into(),
                    attuned_subscribers: 1,
                    plain_transcript_path: None,
                    detailed_transcript_path: None,
                },
                SessionInfo {
                    session_id: cli_session.into(),
                    device_key: "Shure MV7 (USB)".into(),
                    kind: MicSessionKind::CtmpListen,
                    label: "ctmp listen --save=false".into(),
                    mode: "words".into(),
                    started_at: "2026-12-25T06:42:15.000Z".into(),
                    attuned_subscribers: 0,
                    plain_transcript_path: None,
                    detailed_transcript_path: None,
                },
            ],
            backlog_queued: 2,
            backlog_running: 1,
            idle_remaining_secs: None,
        }
    }

    fn sample_entries() -> Vec<BacklogEntry> {
        vec![
            BacklogEntry {
                id: 101,
                priority: InferencePriority::Live,
                kind: BacklogJobKind::LiveUtterance,
                source_label: "Shure MV7 (USB) utterance #48".into(),
                state: BacklogJobState::Running,
                submitted_at: "2026-12-25T06:45:12.400Z".into(),
                started_at: Some("2026-12-25T06:45:12.420Z".into()),
                completed_at: None,
                error: None,
            },
            BacklogEntry {
                id: 102,
                priority: InferencePriority::Live,
                kind: BacklogJobKind::LiveUtterance,
                source_label: "Shure MV7 (USB) utterance #49".into(),
                state: BacklogJobState::Queued,
                submitted_at: "2026-12-25T06:45:14.100Z".into(),
                started_at: None,
                completed_at: None,
                error: None,
            },
            BacklogEntry {
                id: 98,
                priority: InferencePriority::Batch,
                kind: BacklogJobKind::FileTranscription,
                source_label: "instagram_reel_20261224_C9kL2xP_long_filename_sample_clip.mp4"
                    .into(),
                state: BacklogJobState::Queued,
                submitted_at: "2026-12-25T06:43:01.000Z".into(),
                started_at: None,
                completed_at: None,
                error: None,
            },
            BacklogEntry {
                id: 97,
                priority: InferencePriority::Batch,
                kind: BacklogJobKind::FileTranscription,
                source_label: "interview-recording-alpha.wav".into(),
                state: BacklogJobState::Completed,
                submitted_at: "2026-12-25T06:42:10.000Z".into(),
                started_at: Some("2026-12-25T06:42:10.080Z".into()),
                completed_at: Some("2026-12-25T06:42:14.310Z".into()),
                error: None,
            },
            BacklogEntry {
                id: 96,
                priority: InferencePriority::Batch,
                kind: BacklogJobKind::FileTranscription,
                source_label: "corrupted-audio-sample.wav".into(),
                state: BacklogJobState::Failed,
                submitted_at: "2026-12-25T06:41:40.000Z".into(),
                started_at: Some("2026-12-25T06:41:40.050Z".into()),
                completed_at: Some("2026-12-25T06:41:40.190Z".into()),
                error: Some(
                    "invalid WAV header: truncated RIFF chunk in downloaded media file".into(),
                ),
            },
            BacklogEntry {
                id: 95,
                priority: InferencePriority::Batch,
                kind: BacklogJobKind::FileTranscription,
                source_label: "cancelled-draft-note.m4a".into(),
                state: BacklogJobState::Cancelled,
                submitted_at: "2026-12-25T06:40:55.000Z".into(),
                started_at: None,
                completed_at: Some("2026-12-25T06:40:56.000Z".into()),
                error: None,
            },
        ]
    }

    struct ShowcaseApp {
        state: BacklogViewState,
        status: DaemonStatusReport,
        entries: Vec<BacklogEntry>,
        rail_state: NavRailState,
        frames: u32,
        reply_tx: Option<oneshot::Sender<StudioWindowReply>>,
        done_rx: Option<oneshot::Receiver<StudioWindowReply>>,
        out_path: String,
        result_slot: Arc<Mutex<Option<eyre::Result<()>>>>,
    }

    impl eframe::App for ShowcaseApp {
        fn raw_input_hook(&mut self, _ctx: &Context, input: &mut RawInput) {
            WindowCapture::on_input(input);
        }

        fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
            let colors = StudioTheme::for_ui(ui);
            let ctx = ui.ctx().clone();
            self.frames += 1;
            let mut page = PageKind::Backlog;
            let rail_rect = nav_rail::reserve_rail_strip(ui, page);
            CentralPanel::default()
                .frame(
                    Frame::new()
                        .fill(colors.panel)
                        .inner_margin(Margin::symmetric(14, 10)),
                )
                .show(ui, |ui| {
                    show_daemon_summary_card(ui, &self.status);
                    ui.add_space(10.0);
                    show_active_sessions_section(ui, &mut self.state, &self.status, None);
                    ui.add_space(10.0);
                    show_backlog_table(ui, &mut self.state, &self.entries);
                });
            nav_rail::show_drawer(ui, rail_rect, &mut page, &mut self.rail_state);
            if self.frames == 4
                && let Some(tx) = self.reply_tx.take()
            {
                WindowCapture::request(&ctx, None, None, tx);
            }
            if let Some(rx) = &mut self.done_rx
                && let Ok(reply) = rx.try_recv()
            {
                let outcome = match reply {
                    StudioWindowReply::Captured { png_bytes, .. } => {
                        std::fs::write(&self.out_path, png_bytes).map_err(Into::into)
                    }
                    other @ (StudioWindowReply::PageSelected { .. }
                    | StudioWindowReply::Composer { .. }
                    | StudioWindowReply::Recovery { .. }) => {
                        Err(eyre::eyre!("unexpected showcase reply: {other:?}"))
                    }
                    StudioWindowReply::Error { message } => Err(eyre::eyre!("{message}")),
                };
                if let Ok(mut guard) = self.result_slot.lock() {
                    *guard = Some(outcome);
                }
                self.done_rx = None;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            } else {
                ctx.request_repaint();
            }
        }
    }

    #[test]
    fn backlog_view_renders_summary_and_priority_table_without_panicking() {
        let ctx = Context::default();
        StudioTheme::apply(&ctx);
        let mut state = BacklogViewState::default();
        let status = sample_status();
        let mut entries = sample_entries();
        state.sort_entries(&mut entries);
        let mut card_height = 0.0_f32;
        let mut output = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
            let before = ui.cursor().top();
            show_daemon_summary_card(ui, &status);
            card_height = ui.cursor().top() - before;
            show_active_sessions_section(ui, &mut state, &status, None);
            show_backlog_table(ui, &mut state, &entries);
        });
        assert!(
            card_height < 160.0,
            "summary card stretched unexpectedly to {card_height}pt"
        );
        output.textures_delta.clear();
    }

    #[test]
    #[ignore = "opens a native OpenGL window to capture a populated Backlog PNG; set TEAMY_CAPTURE_BACKLOG_PNG"]
    fn capture_populated_backlog_showcase() -> eyre::Result<()> {
        use eframe::NativeOptions;
        use eframe::egui::ViewportBuilder;

        let out_path = std::env::var("TEAMY_CAPTURE_BACKLOG_PNG")?;
        let status = sample_status();
        let mut entries = sample_entries();
        let mut state = BacklogViewState::default();
        state.sort_entries(&mut entries);
        state.attuned_session_id = Some(SessionId::parse("11111111-2222-3333-4444-555555555555")?);
        state
            .attuned_events
            .push_back("[06:45:09.110Z] Check the priority queue  /tʃɛk ðə praɪɔrɪti kjuː/".into());
        state.attuned_events.push_back(
            "[06:45:12.400Z] Live utterances jump straight ahead of batch files.".into(),
        );

        let (reply_tx, reply_rx) = oneshot::channel();
        let result_slot = Arc::new(Mutex::new(None));
        let slot_for_app = Arc::clone(&result_slot);
        let options = NativeOptions {
            viewport: ViewportBuilder::default()
                .with_inner_size([1200.0, 720.0])
                .with_title("Teamy Transcriber Backlog Showcase"),
            persist_window: false,
            event_loop_builder: Some(Box::new(|builder| {
                #[cfg(windows)]
                {
                    use winit::platform::windows::EventLoopBuilderExtWindows;
                    builder.with_any_thread(true);
                }
            })),
            ..NativeOptions::default()
        };
        let _ = eframe::run_native(
            "Teamy Transcriber Backlog Showcase",
            options,
            Box::new(move |cc| {
                StudioTheme::apply(&cc.egui_ctx);
                Ok(Box::new(ShowcaseApp {
                    state,
                    status,
                    entries,
                    rail_state: NavRailState::default(),
                    frames: 0,
                    reply_tx: Some(reply_tx),
                    done_rx: Some(reply_rx),
                    out_path,
                    result_slot: slot_for_app,
                }))
            }),
        );
        result_slot
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .unwrap_or_else(|| Err(eyre::eyre!("showcase did not record result")))
    }
}
