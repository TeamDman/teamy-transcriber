//! Dedicated top-level Daemon view showing hosting mode, lifecycle metadata,
//! model residency, RAM/VRAM telemetry, active mic leases/sessions, read-only
//! live multiplexed session monitors (waveforms + transcripts), and safe controls.

use super::daemon_hosting_mode::DaemonHostingMode;
use super::daemon_process_memory::DaemonProcessMemory;
use super::daemon_session_feed::DaemonSessionFeed;
use super::daemon_view_action::DaemonViewAction;
use super::daemon_view_state::DaemonViewState;
use super::format_count;
use super::format_dbfs;
use super::waveforms::WaveformCanvasOptions;
use super::waveforms::paint_waveform_canvas;
use crate::daemon::DaemonStatusReport;
use crate::daemon::MicLeaseInfo;
use crate::daemon::SessionId;
use crate::daemon::SessionInfo;
use crate::ui_egui::daemon_bridge::StudioDaemonBridge;
use crate::ui_egui::icons::Icon;
use crate::ui_egui::icons::icon_label_button;
use crate::ui_egui::theme::StudioTheme;
use chrono::DateTime;
use chrono::Local;
use chrono::Utc;
use eframe::egui::Align;
use eframe::egui::Button;
use eframe::egui::Color32;
use eframe::egui::CornerRadius;
use eframe::egui::FontId;
use eframe::egui::Frame;
use eframe::egui::Grid;
use eframe::egui::Label;
use eframe::egui::Layout;
use eframe::egui::Margin;
use eframe::egui::RichText;
use eframe::egui::ScrollArea;
use eframe::egui::Sense;
use eframe::egui::Stroke;
use eframe::egui::StrokeKind;
use eframe::egui::Ui;
use eframe::egui::vec2;
use std::borrow::Cow;
use std::path::PathBuf;

/// Render the top-level Daemon page without blocking the UI paint thread.
#[must_use]
pub fn show(
    ui: &mut Ui,
    state: &mut DaemonViewState,
    daemon: &StudioDaemonBridge,
    studio_capturing: bool,
    studio_models_loaded: bool,
) -> Option<DaemonViewAction> {
    let status = daemon.status_snapshot();
    let mode = daemon.hosting_mode(&status);
    let active_pid = status.running.then_some(status.pid).flatten();
    state.poll_background(ui.ctx(), active_pid);
    state.poll_observers(ui.ctx(), &status.active_sessions);

    let mut refresh_requested = false;
    let mut unload_requested = false;
    let mut observe_toggles: Vec<(SessionId, bool)> = Vec::new();
    let mut stop_sessions: Vec<SessionId> = Vec::new();
    let mut action = show_snapshot(
        ui,
        state,
        mode,
        &status,
        Utc::now(),
        studio_capturing,
        studio_models_loaded,
        &mut refresh_requested,
        &mut unload_requested,
        &mut observe_toggles,
        &mut stop_sessions,
    );

    for (session_id, should_observe) in observe_toggles {
        if should_observe {
            if !state.is_observing(session_id) {
                match daemon.observe_session(session_id, ui.ctx().clone()) {
                    Ok(stream) => {
                        state.attach_observer(session_id, stream);
                        state.action_error = None;
                    }
                    Err(error) => {
                        state.action_error = Some(error);
                    }
                }
            }
        } else {
            state.detach_observer(session_id);
        }
    }

    if let Some(session_id) = stop_sessions.into_iter().next() {
        match daemon.spawn_stop_session(session_id, ui.ctx().clone()) {
            Ok(handle) => state.set_pending_action(handle),
            Err(error) => {
                state.action_error = Some(error);
                state.action_notice = None;
            }
        }
    }

    if refresh_requested {
        daemon.request_refresh();
        if let Some(pid) = active_pid {
            state.trigger_memory_probe(ui.ctx(), pid);
        }
        state.action_notice = Some("Refreshed daemon status.".to_owned());
        state.action_error = None;
    }

    if unload_requested {
        let daemon_has_models =
            status.models.has_words() || status.models.phone_loaded || status.models.vad_loaded;
        if mode == DaemonHostingMode::Embedded && studio_models_loaded && !studio_capturing {
            action = Some(DaemonViewAction::UnloadStudioModels);
        }
        if daemon_has_models {
            match daemon.spawn_unload_idle_models(ui.ctx().clone()) {
                Ok(handle) => state.set_pending_action(handle),
                Err(error) => {
                    state.action_error = Some(error);
                    state.action_notice = None;
                }
            }
        } else if mode == DaemonHostingMode::Embedded && studio_models_loaded && !studio_capturing {
            state.action_notice = Some("Unloaded idle Studio live models.".to_owned());
            state.action_error = None;
            if let Some(pid) = active_pid {
                state.trigger_memory_probe(ui.ctx(), pid);
            }
        }
    }

    action
}

/// Pure, deterministic Daemon page renderer used by both live Studio and headless tests.
#[expect(
    clippy::too_many_arguments,
    reason = "renders a pure projection of daemon status, hosting mode, memory, live feeds, and action flags"
)]
#[must_use]
pub(crate) fn show_snapshot(
    ui: &mut Ui,
    state: &mut DaemonViewState,
    mode: DaemonHostingMode,
    status: &DaemonStatusReport,
    now: DateTime<Utc>,
    studio_capturing: bool,
    studio_models_loaded: bool,
    refresh_requested: &mut bool,
    unload_requested: &mut bool,
    observe_toggles: &mut Vec<(SessionId, bool)>,
    stop_sessions: &mut Vec<SessionId>,
) -> Option<DaemonViewAction> {
    let colors = StudioTheme::for_ui(ui);
    let mut action = None;

    show_toolbar(
        ui,
        state,
        mode,
        status,
        studio_capturing,
        studio_models_loaded,
        refresh_requested,
        unload_requested,
        &mut action,
    );

    if let Some(notice) = &state.action_notice {
        ui.add_space(4.0);
        ui.add(Label::new(RichText::new(notice).small().color(colors.success)).wrap());
    }
    if let Some(error) = &state.action_error {
        ui.add_space(4.0);
        ui.add(Label::new(RichText::new(error).small().color(colors.danger)).wrap());
    }

    ui.add_space(8.0);
    ScrollArea::vertical()
        .id_salt("daemon-view-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            show_overview_card(ui, state, mode, status, now);
            ui.add_space(10.0);
            show_model_residency_section(ui, mode, status, state.memory, studio_models_loaded);
            ui.add_space(10.0);
            show_activity_section(
                ui,
                state,
                status,
                observe_toggles,
                stop_sessions,
                &mut action,
            );
            if !state.observed_sessions.is_empty() {
                ui.add_space(10.0);
                show_observed_session_monitors(ui, state, status, observe_toggles, &mut action);
            }
        });

    action
}

#[expect(
    clippy::too_many_arguments,
    reason = "toolbar coordinates mode, status, safe unload eligibility, and button callbacks"
)]
fn show_toolbar(
    ui: &mut Ui,
    state: &DaemonViewState,
    mode: DaemonHostingMode,
    status: &DaemonStatusReport,
    studio_capturing: bool,
    studio_models_loaded: bool,
    refresh_requested: &mut bool,
    unload_requested: &mut bool,
    action: &mut Option<DaemonViewAction>,
) {
    let colors = StudioTheme::for_ui(ui);
    let daemon_has_models =
        status.models.has_words() || status.models.phone_loaded || status.models.vad_loaded;
    let any_models_loaded =
        daemon_has_models || (mode == DaemonHostingMode::Embedded && studio_models_loaded);
    let busy_work = studio_capturing
        || status.window_streams > 0
        || !status.active_sessions.is_empty()
        || status.backlog_running > 0
        || status.backlog_queued > 0;
    let can_unload = status.running
        && mode != DaemonHostingMode::Disconnected
        && any_models_loaded
        && !busy_work
        && !state.action_in_flight();

    let unload_tooltip = if !status.running || mode == DaemonHostingMode::Disconnected {
        "Connect to or host a running daemon before unloading models."
    } else if busy_work {
        "Unload is disabled while active dictation, sessions, or backlog jobs are running."
    } else if !any_models_loaded {
        "No resident models are currently loaded."
    } else {
        "Unload idle resident models to reclaim RAM and GPU VRAM without interrupting dictation."
    };

    let (mode_color, status_text, status_color) = match (mode, status.running) {
        (DaemonHostingMode::Embedded, true) => (colors.accent, "RUNNING", colors.success),
        (DaemonHostingMode::External, true) => (colors.accent, "CONNECTED", colors.success),
        (DaemonHostingMode::Disconnected, _) => (colors.muted, "DISCONNECTED", colors.muted),
        (_, false) => (colors.warning, "OFFLINE", colors.warning),
    };

    let show_title_and_badges = |ui: &mut Ui| {
        ui.label(RichText::new("Resident Daemon").strong().size(16.0));
        badge(ui, mode.label(), mode_color);
        badge(ui, status_text, status_color);
        if state.is_busy() {
            ui.spinner();
        }
    };

    if ui.available_width() >= 780.0 {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
            show_title_and_badges(ui);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                show_toolbar_actions(
                    ui,
                    state,
                    can_unload,
                    unload_tooltip,
                    true,
                    refresh_requested,
                    unload_requested,
                    action,
                );
            });
        });
    } else {
        centered_wrap_row(ui, show_title_and_badges);
        ui.add_space(4.0);
        centered_wrap_row(ui, |ui| {
            show_toolbar_actions(
                ui,
                state,
                can_unload,
                unload_tooltip,
                false,
                refresh_requested,
                unload_requested,
                action,
            );
        });
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "toolbar action buttons share refresh, unload, and backlog state flags cleanly"
)]
fn show_toolbar_actions(
    ui: &mut Ui,
    state: &DaemonViewState,
    can_unload: bool,
    unload_tooltip: &str,
    right_to_left: bool,
    refresh_requested: &mut bool,
    unload_requested: &mut bool,
    action: &mut Option<DaemonViewAction>,
) {
    let colors = StudioTheme::for_ui(ui);
    let show_open_backlog = |ui: &mut Ui, action: &mut Option<DaemonViewAction>| {
        if ui
            .button("Open Backlog")
            .on_hover_text("Inspect active sessions and priority transcription queue")
            .clicked()
        {
            *action = Some(DaemonViewAction::OpenBacklog);
        }
    };
    let show_unload = |ui: &mut Ui, unload_requested: &mut bool| {
        if ui
            .add_enabled(can_unload, Button::new("Unload idle models"))
            .on_hover_text(unload_tooltip)
            .on_disabled_hover_text(unload_tooltip)
            .clicked()
        {
            *unload_requested = true;
        }
    };
    let show_refresh = |ui: &mut Ui, refresh_requested: &mut bool| {
        if icon_label_button(
            ui,
            Icon::Refresh,
            "Refresh",
            colors.text,
            Some(colors.panel_alt),
            vec2(78.0, 22.0),
            !state.is_busy(),
        )
        .on_hover_text("Refresh daemon snapshot and RAM/VRAM telemetry")
        .clicked()
        {
            *refresh_requested = true;
        }
    };

    if right_to_left {
        show_open_backlog(ui, action);
        show_unload(ui, unload_requested);
        show_refresh(ui, refresh_requested);
    } else {
        show_refresh(ui, refresh_requested);
        show_unload(ui, unload_requested);
        show_open_backlog(ui, action);
    }
}

fn show_overview_card(
    ui: &mut Ui,
    state: &mut DaemonViewState,
    mode: DaemonHostingMode,
    status: &DaemonStatusReport,
    now: DateTime<Utc>,
) {
    let colors = StudioTheme::for_ui(ui);
    section_card(ui, |ui| {
        ui.label(RichText::new("Connection & Lifecycle").strong().size(14.0));
        ui.add_space(2.0);
        ui.add(
            Label::new(
                RichText::new(mode.description())
                    .small()
                    .color(colors.muted),
            )
            .wrap(),
        );
        ui.add_space(8.0);

        let value_col_width = (ui.available_width() - 156.0).max(140.0);
        Grid::new("daemon-overview-grid")
            .num_columns(2)
            .spacing(vec2(16.0, 6.0))
            .max_col_width(value_col_width)
            .show(ui, |ui| {
                ui.label(RichText::new("Hosting mode").small().color(colors.muted));
                ui.add(Label::new(RichText::new(mode.label()).strong()).wrap());
                ui.end_row();

                ui.label(RichText::new("Process ID").small().color(colors.muted));
                let pid_text = status
                    .pid
                    .map_or_else(|| "Not running".to_owned(), |pid| pid.to_string());
                ui.label(RichText::new(pid_text).monospace());
                ui.end_row();

                ui.label(RichText::new("IPC endpoint").small().color(colors.muted));
                if let Some(endpoint) = &status.endpoint {
                    ui.horizontal(|ui| {
                        let copy_label = if state.endpoint_recently_copied() {
                            "Copied"
                        } else {
                            "Copy"
                        };
                        let text_budget = (value_col_width - 58.0).max(80.0);
                        ui.scope(|ui| {
                            ui.set_max_width(text_budget);
                            ui.add(
                                Label::new(RichText::new(endpoint).small().monospace()).truncate(),
                            )
                            .on_hover_text(endpoint);
                        });
                        if ui.small_button(copy_label).clicked() {
                            ui.ctx().copy_text(endpoint.clone());
                            state.mark_endpoint_copied();
                        }
                    });
                } else {
                    ui.label(RichText::new("None").small().color(colors.muted));
                }
                ui.end_row();

                ui.label(
                    RichText::new("Started / uptime")
                        .small()
                        .color(colors.muted),
                );
                let started_text = status.started_at.as_deref().map_or_else(
                    || "—".to_owned(),
                    |started| format_started_and_uptime(started, now),
                );
                ui.add(Label::new(RichText::new(started_text).monospace().small()).wrap());
                ui.end_row();

                ui.label(RichText::new("Idle timeout").small().color(colors.muted));
                let idle_text = format_idle_policy(
                    status.running,
                    status.idle_timeout_minutes,
                    status.idle_remaining_secs,
                );
                let idle_color = if status.idle_remaining_secs.is_some() {
                    colors.warning
                } else {
                    colors.text
                };
                ui.add(Label::new(RichText::new(idle_text).color(idle_color)).wrap());
                ui.end_row();

                ui.label(
                    RichText::new("Open Studio windows")
                        .small()
                        .color(colors.muted),
                );
                ui.label(format_count(status.studio_windows, "window", "windows"));
                ui.end_row();
            });
    });
}

fn show_model_residency_section(
    ui: &mut Ui,
    mode: DaemonHostingMode,
    status: &DaemonStatusReport,
    memory: Option<DaemonProcessMemory>,
    studio_models_loaded: bool,
) {
    let colors = StudioTheme::for_ui(ui);
    section_card(ui, |ui| {
        centered_wrap_row(ui, |ui| {
            ui.label(
                RichText::new("Model Residency & Memory")
                    .strong()
                    .size(14.0),
            );
            let loaded_count = usize::from(status.models.has_words())
                + usize::from(status.models.phone_loaded)
                + usize::from(status.models.vad_loaded);
            badge(
                ui,
                format!("{loaded_count}/3 daemon models resident"),
                if loaded_count > 0 {
                    colors.success
                } else {
                    colors.muted
                },
            );
            if mode == DaemonHostingMode::Embedded && studio_models_loaded {
                badge(ui, "Studio fallback cache active", colors.accent);
            }
        });
        ui.add_space(8.0);

        let phone_note = status.models.phone_device_bytes.map_or_else(
            || "PhoneticXeus IPA recognizer (CUDA, loaded on demand).".to_owned(),
            |bytes| {
                format!(
                    "PhoneticXeus · {} MiB of CUDA model buffers, excluding runtime and scratch.",
                    bytes.div_ceil(1024 * 1024)
                )
            },
        );
        let cards = [
            (
                status.models.word_label(),
                status.models.has_words(),
                status.models.word_dir(),
                "Shared speech-to-text model (loaded on demand).",
            ),
            (
                "Phone / IPA",
                status.models.phone_loaded,
                status.models.phone_model_dir.as_deref(),
                phone_note.as_str(),
            ),
            (
                "Silero VAD",
                status.models.vad_loaded,
                None,
                if status.models.vad_loaded {
                    "Silero VAD available for the resident word model."
                } else {
                    "Standby until a word model with Silero VAD loads."
                },
            ),
        ];

        let available = ui.available_width();
        if available >= 760.0 {
            ui.columns(3, |columns| {
                for (col, (title, loaded, dir, note)) in columns.iter_mut().zip(cards) {
                    model_residency_card(col, title, loaded, dir, note);
                }
            });
        } else if available >= 460.0 {
            ui.columns(2, |columns| {
                for (col, (title, loaded, dir, note)) in columns.iter_mut().zip(&cards[..2]) {
                    model_residency_card(col, title, *loaded, *dir, note);
                }
            });
            ui.add_space(8.0);
            let (title, loaded, dir, note) = cards[2];
            model_residency_card(ui, title, loaded, dir, note);
        } else {
            for (idx, (title, loaded, dir, note)) in cards.into_iter().enumerate() {
                if idx > 0 {
                    ui.add_space(8.0);
                }
                model_residency_card(ui, title, loaded, dir, note);
            }
        }

        ui.add_space(8.0);
        show_memory_summary_strip(ui, status.running, memory);
    });
}

fn model_residency_card(
    ui: &mut Ui,
    title: &str,
    loaded: bool,
    model_dir: Option<&str>,
    fallback_note: &str,
) {
    let colors = StudioTheme::for_ui(ui);
    Frame::new()
        .fill(colors.bg)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(5.0)
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            let inner_width = ui.available_width().max(0.0);
            ui.set_min_width(inner_width);
            ui.set_max_width(inner_width);
            ui.set_min_height(46.0);
            ui.horizontal(|ui| {
                ui.add(Label::new(RichText::new(title).strong()).truncate());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (label, color) = if loaded {
                        ("Loaded", colors.success)
                    } else {
                        ("Unloaded", colors.muted)
                    };
                    badge(ui, label, color);
                });
            });
            ui.add_space(4.0);
            if let Some(dir) = model_dir {
                let display_dir = strip_windows_verbatim_prefix(dir);
                ui.add(
                    Label::new(
                        RichText::new(display_dir.as_ref())
                            .small()
                            .monospace()
                            .color(colors.text),
                    )
                    .truncate(),
                )
                .on_hover_text(display_dir.as_ref());
            } else {
                ui.add(Label::new(RichText::new(fallback_note).small().color(colors.muted)).wrap());
            }
        });
}

fn show_memory_summary_strip(ui: &mut Ui, running: bool, memory: Option<DaemonProcessMemory>) {
    let colors = StudioTheme::for_ui(ui);
    Frame::new()
        .fill(colors.bg)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(5.0)
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            let inner_width = ui.available_width().max(0.0);
            ui.set_min_width(inner_width);
            ui.set_max_width(inner_width);
            centered_wrap_row(ui, |ui| {
                ui.label(
                    RichText::new("Process Memory")
                        .small()
                        .strong()
                        .color(colors.muted),
                );
                if !running {
                    ui.label(
                        RichText::new("Daemon is not running.")
                            .small()
                            .color(colors.muted),
                    );
                    return;
                }
                let Some(sample) = memory else {
                    ui.label(
                        RichText::new("Sampling RAM & VRAM off UI thread…")
                            .small()
                            .color(colors.muted),
                    );
                    return;
                };
                let ram = sample
                    .working_set_bytes
                    .map_or_else(|| "unavailable".to_owned(), format_bytes);
                let dedicated_vram = sample
                    .dedicated_vram_bytes
                    .map_or_else(|| "unavailable".to_owned(), format_bytes);
                let shared_vram = sample
                    .shared_vram_bytes
                    .map_or_else(|| "unavailable".to_owned(), format_bytes);

                ui.label(RichText::new(format!("RAM: {ram}")).small().monospace());
                subtle_divider(ui);
                let vram_color = if sample.dedicated_vram_bytes.is_some_and(|b| b > 0) {
                    colors.accent
                } else {
                    colors.text
                };
                ui.label(
                    RichText::new(format!("Dedicated VRAM: {dedicated_vram}"))
                        .small()
                        .monospace()
                        .color(vram_color),
                );
                subtle_divider(ui);
                ui.label(
                    RichText::new(format!("Shared GPU: {shared_vram}"))
                        .small()
                        .monospace()
                        .color(colors.muted),
                );
            });
        });
}

fn show_activity_section(
    ui: &mut Ui,
    state: &DaemonViewState,
    status: &DaemonStatusReport,
    observe_toggles: &mut Vec<(SessionId, bool)>,
    stop_sessions: &mut Vec<SessionId>,
    action: &mut Option<DaemonViewAction>,
) {
    let colors = StudioTheme::for_ui(ui);
    section_card(ui, |ui| {
        if ui.available_width() >= 360.0 {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Active Leases, Sessions & Backlog")
                        .strong()
                        .size(14.0),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("View Backlog ->").clicked() {
                        *action = Some(DaemonViewAction::OpenBacklog);
                    }
                });
            });
        } else {
            centered_wrap_row(ui, |ui| {
                ui.label(
                    RichText::new("Active Leases, Sessions & Backlog")
                        .strong()
                        .size(14.0),
                );
                if ui.small_button("View Backlog ->").clicked() {
                    *action = Some(DaemonViewAction::OpenBacklog);
                }
            });
        }
        ui.add_space(4.0);
        centered_wrap_row(ui, |ui| {
            badge(
                ui,
                format_count(status.active_leases.len(), "mic lease", "mic leases"),
                if status.active_leases.is_empty() {
                    colors.muted
                } else {
                    colors.accent
                },
            );
            badge(
                ui,
                format_count(status.active_sessions.len(), "session", "sessions"),
                if status.active_sessions.is_empty() {
                    colors.muted
                } else {
                    colors.success
                },
            );
            badge(
                ui,
                format!(
                    "{} queued · {} running",
                    status.backlog_queued, status.backlog_running
                ),
                if status.backlog_running > 0 {
                    colors.accent
                } else if status.backlog_queued > 0 {
                    colors.warning
                } else {
                    colors.muted
                },
            );
        });

        ui.add_space(8.0);
        if status.window_streams > 0 {
            ui.label(format!(
                "Local capture streams using this model host: {}",
                status.window_streams
            ));
        }
        show_mic_leases_list(ui, &status.active_leases);
        ui.add_space(8.0);
        show_active_sessions_list(
            ui,
            state,
            &status.active_sessions,
            observe_toggles,
            stop_sessions,
            action,
        );
    });
}

fn show_mic_leases_list(ui: &mut Ui, leases: &[MicLeaseInfo]) {
    let colors = StudioTheme::for_ui(ui);
    ui.label(
        RichText::new("Active Microphone Leases")
            .small()
            .strong()
            .color(colors.muted),
    );
    ui.add_space(4.0);
    if leases.is_empty() {
        ui.label(
            RichText::new("No active microphone leases.")
                .small()
                .color(colors.muted),
        );
        return;
    }
    for lease in leases {
        centered_wrap_row(ui, |ui| {
            ui.label(RichText::new(&lease.device_key).strong());
            badge(
                ui,
                format_count(lease.active_sessions, "session", "sessions"),
                colors.accent,
            );
            ui.label(
                RichText::new(format!("since {}", compact_timestamp(&lease.started_at)))
                    .small()
                    .monospace()
                    .color(colors.muted),
            );
        });
    }
}

fn show_active_sessions_list(
    ui: &mut Ui,
    state: &DaemonViewState,
    sessions: &[SessionInfo],
    observe_toggles: &mut Vec<(SessionId, bool)>,
    stop_sessions: &mut Vec<SessionId>,
    action: &mut Option<DaemonViewAction>,
) {
    let colors = StudioTheme::for_ui(ui);
    centered_wrap_row(ui, |ui| {
        ui.label(
            RichText::new("Active Live Sessions")
                .small()
                .strong()
                .color(colors.muted),
        );
        if sessions.len() > 1 {
            let parsed_ids: Vec<SessionId> = sessions
                .iter()
                .filter_map(|s| SessionId::parse(&s.session_id).ok())
                .collect();
            let all_observed =
                !parsed_ids.is_empty() && parsed_ids.iter().all(|id| state.is_observing(*id));
            if all_observed {
                if ui.small_button("Stop observing all").clicked() {
                    for id in parsed_ids {
                        observe_toggles.push((id, false));
                    }
                }
            } else if ui.small_button("Observe all").clicked() {
                for id in parsed_ids {
                    observe_toggles.push((id, true));
                }
            }
        }
    });
    ui.add_space(4.0);
    if sessions.is_empty() {
        ui.label(
            RichText::new("No active live sessions.")
                .small()
                .color(colors.muted),
        );
        return;
    }
    for session in sessions {
        show_active_session_row(ui, state, session, observe_toggles, stop_sessions, action);
    }
}

fn show_active_session_row(
    ui: &mut Ui,
    state: &DaemonViewState,
    session: &SessionInfo,
    observe_toggles: &mut Vec<(SessionId, bool)>,
    stop_sessions: &mut Vec<SessionId>,
    action: &mut Option<DaemonViewAction>,
) {
    let colors = StudioTheme::for_ui(ui);
    let parsed_id = SessionId::parse(&session.session_id).ok();
    let is_observing = parsed_id.is_some_and(|id| state.is_observing(id));
    let saving_path = session
        .detailed_transcript_path
        .as_deref()
        .or(session.plain_transcript_path.as_deref());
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
        if saving_path.is_some() {
            badge(ui, "Saving transcript", colors.success);
        } else {
            badge(ui, "Not saving", colors.muted);
        }
        if session.attuned_subscribers > 0 {
            badge(
                ui,
                format_count(
                    session.attuned_subscribers,
                    "attuned client",
                    "attuned clients",
                ),
                colors.success,
            );
        }
        if let Some(path) = saving_path
            && ui.small_button("Open file").on_hover_text(path).clicked()
        {
            *action = Some(DaemonViewAction::OpenPathInVsCode(PathBuf::from(path)));
        }
        if let Some(id) = parsed_id {
            let button_label = if is_observing { "Observing" } else { "Observe" };
            if ui
                .small_button(button_label)
                .on_hover_text(if is_observing {
                    "Stop observing this session's live waveform and transcript"
                } else {
                    "Open a read-only live waveform & transcript monitor for this session"
                })
                .clicked()
            {
                observe_toggles.push((id, !is_observing));
            }
            if ui
                .add_enabled(
                    !state.action_in_flight(),
                    Button::new(RichText::new("Stop").color(colors.danger)).small(),
                )
                .on_hover_text(
                    "Stop this active daemon session without disturbing sibling sessions",
                )
                .clicked()
            {
                stop_sessions.push(id);
            }
        }
    });
}

fn show_observed_session_monitors(
    ui: &mut Ui,
    state: &DaemonViewState,
    status: &DaemonStatusReport,
    observe_toggles: &mut Vec<(SessionId, bool)>,
    action: &mut Option<DaemonViewAction>,
) {
    let colors = StudioTheme::for_ui(ui);
    section_card(ui, |ui| {
        if ui.available_width() >= 480.0 {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                ui.label(
                    RichText::new("Live Session Monitors (Read-Only)")
                        .strong()
                        .size(14.0),
                );
                badge(
                    ui,
                    format_count(
                        state.observed_sessions.len(),
                        "observed session",
                        "observed sessions",
                    ),
                    colors.accent,
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Close all monitors").clicked() {
                        for &id in state.observed_sessions.keys() {
                            observe_toggles.push((id, false));
                        }
                    }
                });
            });
        } else {
            centered_wrap_row(ui, |ui| {
                ui.label(
                    RichText::new("Live Session Monitors (Read-Only)")
                        .strong()
                        .size(14.0),
                );
                badge(
                    ui,
                    format_count(
                        state.observed_sessions.len(),
                        "observed session",
                        "observed sessions",
                    ),
                    colors.accent,
                );
                if ui.small_button("Close all monitors").clicked() {
                    for &id in state.observed_sessions.keys() {
                        observe_toggles.push((id, false));
                    }
                }
            });
        }
        ui.add_space(6.0);

        for (&session_id, feed) in &state.observed_sessions {
            let sid_text = session_id.to_string();
            let info = status
                .active_sessions
                .iter()
                .find(|session| session.session_id == sid_text);
            show_single_session_monitor(ui, session_id, feed, info, observe_toggles, action);
            ui.add_space(8.0);
        }
    });
}

fn show_single_session_monitor(
    ui: &mut Ui,
    session_id: SessionId,
    feed: &DaemonSessionFeed,
    info: Option<&SessionInfo>,
    observe_toggles: &mut Vec<(SessionId, bool)>,
    action: &mut Option<DaemonViewAction>,
) {
    let colors = StudioTheme::for_ui(ui);
    Frame::new()
        .fill(colors.bg)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(5.0)
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            let inner_width = ui.available_width().max(0.0);
            ui.set_min_width(inner_width);
            ui.set_max_width(inner_width);
            show_session_monitor_header(ui, session_id, feed, info, observe_toggles);
            if let Some(session) = info {
                ui.add_space(4.0);
                show_session_transcript_files_row(ui, session, action);
            }
            ui.add_space(6.0);
            let bins: Vec<_> = feed.waveform_bins.iter().copied().collect();
            let empty_hint = if feed.is_live() {
                Some("Listening for session audio…")
            } else {
                Some("Session ended")
            };
            paint_waveform_canvas(
                ui,
                &bins,
                &[],
                WaveformCanvasOptions {
                    is_live: feed.is_live(),
                    show_vad: false,
                    height: 54.0,
                    show_corner_labels: false,
                    empty_hint,
                },
            );
            ui.add_space(6.0);
            show_session_transcript_box(ui, session_id, feed);
        });
}

fn show_session_monitor_header(
    ui: &mut Ui,
    session_id: SessionId,
    feed: &DaemonSessionFeed,
    info: Option<&SessionInfo>,
    observe_toggles: &mut Vec<(SessionId, bool)>,
) {
    let colors = StudioTheme::for_ui(ui);
    let sid_text = session_id.to_string();
    let short_id = &sid_text[..sid_text.len().min(8)];
    let title = info.map_or("Ended session", |s| s.label.as_str());
    let transcript_copy = feed.transcript_text();

    if ui.available_width() >= 440.0 {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
            ui.label(RichText::new(title).strong());
            ui.label(
                RichText::new(short_id)
                    .small()
                    .monospace()
                    .color(colors.accent),
            );
            if feed.is_live() {
                badge(ui, "LIVE", colors.success);
            } else {
                badge(ui, "ENDED", colors.muted);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("Detach").clicked() {
                    observe_toggles.push((session_id, false));
                }
                if ui
                    .add_enabled(
                        !transcript_copy.is_empty(),
                        Button::new("Copy lines").small(),
                    )
                    .clicked()
                {
                    ui.ctx().copy_text(transcript_copy.clone());
                }
            });
        });
    } else {
        centered_wrap_row(ui, |ui| {
            ui.label(RichText::new(title).strong());
            ui.label(
                RichText::new(short_id)
                    .small()
                    .monospace()
                    .color(colors.accent),
            );
            if feed.is_live() {
                badge(ui, "LIVE", colors.success);
            } else {
                badge(ui, "ENDED", colors.muted);
            }
            if ui
                .add_enabled(
                    !transcript_copy.is_empty(),
                    Button::new("Copy lines").small(),
                )
                .clicked()
            {
                ui.ctx().copy_text(transcript_copy.clone());
            }
            if ui.small_button("Detach").clicked() {
                observe_toggles.push((session_id, false));
            }
        });
    }

    if info.is_some() || feed.latest_peak_dbfs.is_some() || feed.latest_rms_dbfs.is_some() {
        ui.add_space(3.0);
        centered_wrap_row(ui, |ui| {
            if let Some(session) = info {
                badge(ui, session.kind.label(), colors.accent);
                ui.label(
                    RichText::new(format!("{} · {}", session.device_key, session.mode))
                        .small()
                        .color(colors.muted),
                );
            }
            if let Some(peak) = feed.latest_peak_dbfs {
                ui.label(
                    RichText::new(format_dbfs("Peak", peak))
                        .small()
                        .monospace()
                        .color(colors.muted),
                );
            }
            if let Some(rms) = feed.latest_rms_dbfs {
                ui.label(
                    RichText::new(format_dbfs("RMS", rms))
                        .small()
                        .monospace()
                        .color(colors.muted),
                );
            }
        });
    }
}

fn show_session_transcript_box(ui: &mut Ui, session_id: SessionId, feed: &DaemonSessionFeed) {
    let colors = StudioTheme::for_ui(ui);
    Frame::new()
        .fill(colors.panel_alt)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(4.0)
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            let inner_width = ui.available_width().max(0.0);
            ui.set_min_width(inner_width);
            ui.set_max_width(inner_width);
            ScrollArea::vertical()
                .id_salt(("daemon-session-transcript", session_id))
                .max_height(115.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    if feed.transcript_lines.is_empty() {
                        ui.label(
                            RichText::new("Waiting for transcribed utterances…")
                                .small()
                                .color(colors.muted),
                        );
                    } else {
                        for line in &feed.transcript_lines {
                            ui.add(
                                Label::new(RichText::new(line).small().monospace())
                                    .selectable(true)
                                    .wrap(),
                            );
                        }
                    }
                });
        });
}

fn show_session_transcript_files_row(
    ui: &mut Ui,
    session: &SessionInfo,
    action: &mut Option<DaemonViewAction>,
) {
    let colors = StudioTheme::for_ui(ui);
    if session.plain_transcript_path.is_none() && session.detailed_transcript_path.is_none() {
        ui.label(
            RichText::new("Transcript persistence: not saving to disk")
                .small()
                .color(colors.muted),
        );
        return;
    }
    for (kind_label, maybe_path) in [
        ("Plain", session.plain_transcript_path.as_deref()),
        ("Detailed", session.detailed_transcript_path.as_deref()),
    ] {
        let Some(path) = maybe_path else {
            continue;
        };
        let display_path = strip_windows_verbatim_prefix(path);
        centered_wrap_row(ui, |ui| {
            ui.label(
                RichText::new(format!("Saving {kind_label}:"))
                    .small()
                    .strong()
                    .color(colors.success),
            );
            ui.add(Label::new(RichText::new(display_path.as_ref()).small().monospace()).truncate())
                .on_hover_text(display_path.as_ref());
            if ui.small_button("Open").clicked() {
                *action = Some(DaemonViewAction::OpenPathInVsCode(PathBuf::from(path)));
            }
            if ui.small_button("Reveal").clicked() {
                *action = Some(DaemonViewAction::OpenPathInExplorer(PathBuf::from(path)));
            }
            if ui.small_button("Copy path").clicked() {
                ui.ctx().copy_text(display_path.into_owned());
            }
        });
    }
}

fn section_card(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    let colors = StudioTheme::for_ui(ui);
    Frame::new()
        .fill(colors.panel_alt)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(6.0)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            let inner_width = ui.available_width().max(0.0);
            ui.set_min_width(inner_width);
            ui.set_max_width(inner_width);
            contents(ui);
        });
}

/// Strip leading Windows extended-length verbatim path prefixes (`\\?\` or `\\?\UNC\`)
/// for clean UI display without mutating underlying filesystem paths.
#[must_use]
pub fn strip_windows_verbatim_prefix(path: &str) -> Cow<'_, str> {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        Cow::Owned(format!(r"\\{unc}"))
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        Cow::Borrowed(rest)
    } else {
        Cow::Borrowed(path)
    }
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

fn compact_timestamp(rfc3339: &str) -> &str {
    rfc3339.split_once('T').map_or(rfc3339, |(_, time)| time)
}

/// Format an RFC 3339 start timestamp alongside its elapsed uptime relative to `now`.
#[must_use]
pub fn format_started_and_uptime(started_at: &str, now: DateTime<Utc>) -> String {
    let Ok(parsed) = DateTime::parse_from_rfc3339(started_at) else {
        return started_at.to_owned();
    };
    let started_utc = parsed.with_timezone(&Utc);
    let local_stamp = started_utc
        .with_timezone(&Local)
        .format("%Y-%m-%d %H:%M:%S");
    let elapsed_secs = now.signed_duration_since(started_utc).num_seconds().max(0);
    #[expect(
        clippy::cast_sign_loss,
        reason = "elapsed_secs is clamped to >= 0 before casting to u64"
    )]
    let uptime = format_duration_compact(elapsed_secs as u64);
    format!("{local_stamp} (up {uptime})")
}

/// Format the idle auto-shutdown policy and live countdown.
#[must_use]
pub fn format_idle_policy(
    running: bool,
    idle_timeout_minutes: u32,
    idle_remaining_secs: Option<u64>,
) -> String {
    if idle_timeout_minutes == 0 {
        return "Disabled (stays resident until stopped)".to_owned();
    }
    if !running {
        return format!("{idle_timeout_minutes} min (not running)");
    }
    match idle_remaining_secs {
        Some(remaining) => format!(
            "{idle_timeout_minutes} min · shutting down in {}",
            format_duration_compact(remaining)
        ),
        None => format!("{idle_timeout_minutes} min · active (countdown paused)"),
    }
}

/// Format a nonnegative duration in seconds into a compact human-readable string.
#[must_use]
pub fn format_duration_compact(total_secs: u64) -> String {
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3_600;
    let minutes = (total_secs % 3_600) / 60;
    let secs = total_secs % 60;
    if days > 0 {
        format!("{days}d {hours:02}h {minutes:02}m")
    } else if hours > 0 {
        format!("{hours}h {minutes:02}m {secs:02}s")
    } else if minutes > 0 {
        format!("{minutes}m {secs:02}s")
    } else {
        format!("{secs}s")
    }
}

/// Format a byte count into a readable binary unit (`B`, `KiB`, `MiB`, `GiB`).
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    #[expect(
        clippy::cast_precision_loss,
        reason = "human-readable byte formatting needs only 2 decimal digits of display precision"
    )]
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::MicSessionKind;
    use crate::daemon::ModelResidencySummary;
    use eframe::egui::Context;
    use eframe::egui::Event;
    use eframe::egui::Modifiers;
    use eframe::egui::PointerButton;
    use eframe::egui::Pos2;
    use eframe::egui::RawInput;
    use eframe::egui::Rect;
    use eframe::egui::Shape;

    struct DaemonTestFrame {
        texts: Vec<(String, Rect)>,
        max_shape_right: f32,
        content_right: f32,
        action: Option<DaemonViewAction>,
        refresh_requested: bool,
        unload_requested: bool,
        observe_toggles: Vec<(SessionId, bool)>,
        stop_sessions: Vec<SessionId>,
    }

    impl DaemonTestFrame {
        fn contains(&self, needle: &str) -> bool {
            self.texts.iter().any(|(text, _)| text.contains(needle))
        }

        fn find_rect(&self, exact: &str) -> Rect {
            self.texts
                .iter()
                .find(|(text, _)| text == exact)
                .unwrap_or_else(|| panic!("expected visible text {exact:?}"))
                .1
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "test frame helper forwards viewport width and pure snapshot inputs directly"
    )]
    fn run_frame_at_width(
        ctx: &Context,
        viewport_width: f32,
        state: &mut DaemonViewState,
        mode: DaemonHostingMode,
        status: &DaemonStatusReport,
        studio_capturing: bool,
        studio_models_loaded: bool,
        events: Vec<Event>,
    ) -> DaemonTestFrame {
        use eframe::egui::CentralPanel;

        let now = DateTime::parse_from_rfc3339("2026-12-30T08:30:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut action = None;
        let mut refresh_requested = false;
        let mut unload_requested = false;
        let mut observe_toggles = Vec::new();
        let mut stop_sessions = Vec::new();
        let mut content_right = 0.0_f32;
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    vec2(viewport_width, 1800.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                CentralPanel::default()
                    .frame(
                        Frame::new()
                            .fill(StudioTheme::for_ui(ui).panel)
                            .inner_margin(Margin::symmetric(14, 10)),
                    )
                    .show(ui, |ui| {
                        action = show_snapshot(
                            ui,
                            state,
                            mode,
                            status,
                            now,
                            studio_capturing,
                            studio_models_loaded,
                            &mut refresh_requested,
                            &mut unload_requested,
                            &mut observe_toggles,
                            &mut stop_sessions,
                        );
                        content_right = ui.min_rect().right();
                    });
            },
        );
        output.textures_delta.clear();
        let mut max_shape_right = 0.0_f32;
        let mut texts = Vec::new();
        for item in &output.shapes {
            let bounds = item.shape.visual_bounding_rect();
            if bounds.is_finite() {
                max_shape_right = max_shape_right.max(bounds.right());
            }
            if let Shape::Text(text) = &item.shape {
                texts.push((
                    text.galley.text().to_owned(),
                    Rect::from_min_size(text.pos, text.galley.size()),
                ));
            }
        }
        DaemonTestFrame {
            texts,
            max_shape_right,
            content_right,
            action,
            refresh_requested,
            unload_requested,
            observe_toggles,
            stop_sessions,
        }
    }

    fn run_frame(
        ctx: &Context,
        state: &mut DaemonViewState,
        mode: DaemonHostingMode,
        status: &DaemonStatusReport,
        studio_capturing: bool,
        studio_models_loaded: bool,
        events: Vec<Event>,
    ) -> DaemonTestFrame {
        run_frame_at_width(
            ctx,
            1140.0,
            state,
            mode,
            status,
            studio_capturing,
            studio_models_loaded,
            events,
        )
    }

    fn click_button(
        ctx: &Context,
        state: &mut DaemonViewState,
        mode: DaemonHostingMode,
        status: &DaemonStatusReport,
        studio_capturing: bool,
        studio_models_loaded: bool,
        label: &str,
    ) -> DaemonTestFrame {
        let initial = run_frame(
            ctx,
            state,
            mode,
            status,
            studio_capturing,
            studio_models_loaded,
            vec![],
        );
        let pos = initial.find_rect(label).center();
        let _ = run_frame(
            ctx,
            state,
            mode,
            status,
            studio_capturing,
            studio_models_loaded,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        run_frame(
            ctx,
            state,
            mode,
            status,
            studio_capturing,
            studio_models_loaded,
            vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
        )
    }

    fn populated_status() -> DaemonStatusReport {
        DaemonStatusReport {
            running: true,
            pid: Some(4242),
            endpoint: Some(r"\\.\pipe\teamy-transcriber-test".into()),
            started_at: Some("2026-12-30T08:15:00Z".into()),
            idle_timeout_minutes: 15,
            idle_remaining_secs: Some(725),
            studio_windows: 1,
            window_streams: 0,
            models: ModelResidencySummary {
                tinyasr_loaded: false,
                tinyasr_model_dir: None,
                whisper_loaded: true,
                whisper_model_dir: Some("models/whisper-large-v3".into()),
                phone_loaded: true,
                phone_device_bytes: Some(2_300_000_000),
                phone_model_dir: Some("models/phonetic-xeus".into()),
                vad_loaded: true,
            },
            active_leases: vec![MicLeaseInfo {
                device_key: "Shure MV7".into(),
                active_sessions: 2,
                started_at: "2026-12-30T08:20:00Z".into(),
            }],
            active_sessions: vec![
                SessionInfo {
                    session_id: "11111111-2222-3333-4444-555555555555".into(),
                    device_key: "Shure MV7".into(),
                    kind: MicSessionKind::Studio,
                    label: "Studio live".into(),
                    mode: "words-and-phonemes".into(),
                    started_at: "2026-12-30T08:20:00Z".into(),
                    attuned_subscribers: 1,
                    plain_transcript_path: Some("transcripts/studio.plain.txt".into()),
                    detailed_transcript_path: Some("transcripts/studio.detailed.ndjson".into()),
                },
                SessionInfo {
                    session_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
                    device_key: "Shure MV7".into(),
                    kind: MicSessionKind::CtmpListen,
                    label: "CTMP listen".into(),
                    mode: "words".into(),
                    started_at: "2026-12-30T08:21:00Z".into(),
                    attuned_subscribers: 0,
                    plain_transcript_path: None,
                    detailed_transcript_path: None,
                },
            ],
            backlog_queued: 2,
            backlog_running: 1,
        }
    }

    #[test]
    fn formatters_produce_clean_units_uptime_and_idle_policies() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GiB");

        assert_eq!(format_duration_compact(42), "42s");
        assert_eq!(format_duration_compact(125), "2m 05s");
        assert_eq!(format_duration_compact(3_665), "1h 01m 05s");
        assert_eq!(format_duration_compact(90_060), "1d 01h 01m");

        let now = DateTime::parse_from_rfc3339("2026-12-30T08:30:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let started = format_started_and_uptime("2026-12-30T08:15:00Z", now);
        assert!(started.contains("(up 15m 00s)"), "unexpected: {started}");

        assert!(format_idle_policy(true, 0, None).contains("Disabled"));
        assert!(format_idle_policy(true, 15, Some(125)).contains("2m 05s"));
        assert!(format_idle_policy(true, 15, None).contains("countdown paused"));
        assert!(format_idle_policy(false, 15, None).contains("not running"));
    }

    fn check_embedded_buttons(
        ctx: &Context,
        state: &mut DaemonViewState,
        status: &DaemonStatusReport,
        studio_id: SessionId,
    ) {
        // Clicking "Open Backlog" emits DaemonViewAction::OpenBacklog.
        let jumped = click_button(
            ctx,
            state,
            DaemonHostingMode::Embedded,
            status,
            false,
            true,
            "Open Backlog",
        );
        assert_eq!(jumped.action, Some(DaemonViewAction::OpenBacklog));

        // Clicking "Refresh" triggers a refresh request cleanly.
        let refreshed = click_button(
            ctx,
            state,
            DaemonHostingMode::Embedded,
            status,
            false,
            true,
            "Refresh",
        );
        assert!(refreshed.refresh_requested);

        // Clicking "Stop observing all" toggles off both concurrent observed sessions.
        let stopped_all = click_button(
            ctx,
            state,
            DaemonHostingMode::Embedded,
            status,
            false,
            true,
            "Stop observing all",
        );
        assert_eq!(stopped_all.observe_toggles.len(), 2);
        assert!(stopped_all.observe_toggles.iter().all(|(_, obs)| !obs));

        // Clicking "Stop" emits the corresponding active session ID.
        let stopped_session = click_button(
            ctx,
            state,
            DaemonHostingMode::Embedded,
            status,
            false,
            true,
            "Stop",
        );
        assert_eq!(stopped_session.stop_sessions, vec![studio_id]);

        // While active sessions/backlog exist, clicking "Unload idle models" must NOT fire.
        let blocked_unload = click_button(
            ctx,
            state,
            DaemonHostingMode::Embedded,
            status,
            false,
            true,
            "Unload idle models",
        );
        assert!(!blocked_unload.unload_requested);
    }

    fn check_external_and_disconnected(ctx: &Context, state: &mut DaemonViewState) {
        // 2. External idle daemon with models loaded -> Unload idle models IS allowed.
        state.detach_all_observers();
        let mut external_status = populated_status();
        external_status.active_leases.clear();
        external_status.active_sessions.clear();
        external_status.backlog_queued = 0;
        external_status.backlog_running = 0;
        let external = run_frame(
            ctx,
            state,
            DaemonHostingMode::External,
            &external_status,
            false,
            false,
            vec![],
        );
        assert!(external.contains("External resident daemon"));
        assert!(external.contains("CONNECTED"));
        let unloaded = click_button(
            ctx,
            state,
            DaemonHostingMode::External,
            &external_status,
            false,
            false,
            "Unload idle models",
        );
        assert!(unloaded.unload_requested);

        // 3. Disconnected state renders cleanly without panicking.
        let offline = DaemonStatusReport::not_running(15);
        let mut offline_state = DaemonViewState::fixture(None);
        let disconnected = run_frame(
            ctx,
            &mut offline_state,
            DaemonHostingMode::Disconnected,
            &offline,
            false,
            false,
            vec![],
        );
        assert!(disconnected.contains("Disconnected"));
        assert!(disconnected.contains("DISCONNECTED"));
        assert!(disconnected.contains("No active microphone leases."));
        assert!(disconnected.contains("No active live sessions."));
    }

    #[test]
    fn daemon_view_renders_embedded_external_disconnected_and_live_session_monitors() {
        let ctx = Context::default();
        StudioTheme::apply_visuals(&ctx);

        // 1. Embedded daemon with populated models, leases, 2 multiplexed sessions, RAM/VRAM.
        let status = populated_status();
        let mut state = DaemonViewState::fixture(Some(DaemonProcessMemory {
            pid: 4242,
            working_set_bytes: Some(512 * 1024 * 1024),
            dedicated_vram_bytes: Some(4 * 1024 * 1024 * 1024),
            shared_vram_bytes: Some(128 * 1024 * 1024),
        }));
        let studio_id = SessionId::parse("11111111-2222-3333-4444-555555555555").unwrap();
        let ctmp_id = SessionId::parse("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap();
        state.observed_sessions.insert(
            studio_id,
            DaemonSessionFeed::fixture(
                studio_id,
                &[0.12, 0.45, 0.31],
                &["[08:20:05.000Z] Hello from Studio"],
            ),
        );
        state.observed_sessions.insert(
            ctmp_id,
            DaemonSessionFeed::fixture(
                ctmp_id,
                &[0.20, 0.65, 0.50],
                &["[08:21:03.000Z] Live Voice notebook utterance"],
            ),
        );

        // Warm 1 sizing pass for nested ScrollArea layout before inspecting rendered text.
        let _ = run_frame(
            &ctx,
            &mut state,
            DaemonHostingMode::Embedded,
            &status,
            false,
            true,
            vec![],
        );
        let embedded = run_frame(
            &ctx,
            &mut state,
            DaemonHostingMode::Embedded,
            &status,
            false,
            true,
            vec![],
        );
        assert!(embedded.contains("Embedded in Studio"));
        assert!(embedded.contains("RUNNING"));
        assert!(embedded.contains("4242"));
        assert!(embedded.contains("up 15m 00s"));
        assert!(embedded.contains("12m 05s"));
        assert!(embedded.contains("3/3 daemon models resident"));
        assert!(embedded.contains("RAM: 512.0 MiB"));
        assert!(embedded.contains("Dedicated VRAM: 4.00 GiB"));
        assert!(embedded.contains("Shure MV7"));
        assert!(embedded.contains("2 queued · 1 running"));
        assert!(embedded.contains("Saving transcript"));
        assert!(embedded.contains("Not saving"));
        assert!(embedded.contains("Live Session Monitors (Read-Only)"));
        assert!(embedded.contains("Hello from Studio"));
        assert!(embedded.contains("Live Voice notebook utterance"));
        assert!(embedded.contains("transcripts/studio.detailed.ndjson"));

        check_embedded_buttons(&ctx, &mut state, &status, studio_id);

        check_external_and_disconnected(&ctx, &mut state);
    }

    #[test]
    fn daemon_view_strips_windows_verbatim_prefix_and_never_clips_horizontally() {
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\C:\Users\example\.cache\huggingface"),
            r"C:\Users\example\.cache\huggingface"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\UNC\server\share\models\whisper"),
            r"\\server\share\models\whisper"
        );
        assert_eq!(
            strip_windows_verbatim_prefix("models/whisper-large-v3"),
            "models/whisper-large-v3"
        );

        let mut status = populated_status();
        status.endpoint =
            Some(r"\\.\pipe\teamy-transcriber-very-long-instance-identifier-1234567890".into());
        status.models.whisper_model_dir = Some(
            r"\\?\C:\Users\example\.cache\huggingface\hub\models--openai--whisper-large-v3-turbo\snapshots\abcdef0123456789"
                .into(),
        );
        status.models.phone_model_dir = Some(
            r"\\?\C:\Users\example\AppData\Local\teamy-transcriber\models\phonetic-xeus-v1".into(),
        );

        let studio_id = SessionId::parse("11111111-2222-3333-4444-555555555555").unwrap();
        for width in [880.0_f32, 640.0, 420.0] {
            let ctx = Context::default();
            StudioTheme::apply_visuals(&ctx);
            let mut state = DaemonViewState::fixture(Some(DaemonProcessMemory {
                pid: 4242,
                working_set_bytes: Some(512 * 1024 * 1024),
                dedicated_vram_bytes: Some(7 * 1024 * 1024 * 1024),
                shared_vram_bytes: Some(128 * 1024 * 1024),
            }));
            state.observed_sessions.insert(
                studio_id,
                DaemonSessionFeed::fixture(
                    studio_id,
                    &[0.15, 0.55, 0.35],
                    &["[08:20:05.000Z] Zero horizontal clipping check"],
                ),
            );

            // Run two frames so egui layout converges completely.
            let _ = run_frame_at_width(
                &ctx,
                width,
                &mut state,
                DaemonHostingMode::Embedded,
                &status,
                false,
                false,
                vec![],
            );
            let frame = run_frame_at_width(
                &ctx,
                width,
                &mut state,
                DaemonHostingMode::Embedded,
                &status,
                false,
                false,
                vec![],
            );

            assert!(
                frame.content_right <= width + 0.5,
                "width={width}: content_right={} exceeded viewport right edge",
                frame.content_right
            );
            assert!(
                frame.max_shape_right <= width + 0.5,
                "width={width}: painted shape right={} exceeded viewport right edge",
                frame.max_shape_right
            );

            // Every section and key control must stay cleanly inside the viewport width.
            for required in ["Silero VAD", "View Backlog ->", "Stop"] {
                let rect = frame.find_rect(required);
                assert!(
                    rect.right() <= width + 0.5,
                    "width={width}: {required:?} rect {rect:?} clipped past viewport right"
                );
            }

            // Raw Windows verbatim prefixes must never be shown in the UI.
            assert!(
                !frame.contains(r"\\?\"),
                "width={width}: raw Windows verbatim prefix should be stripped"
            );
            assert!(
                frame.contains(r"C:\Users\example"),
                "width={width}: stripped drive path should remain visible"
            );
        }
    }
}
