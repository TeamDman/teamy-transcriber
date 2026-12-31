//! Decluttered live studio control strip with a collapsible Settings drawer.
//!
//! Keeps high-frequency live actions on one calm top row and moves rarely-changed
//! device, storage, mode, and batching settings into a collapsible drawer that
//! starts collapsed by default. Performs zero synchronous filesystem I/O.

use crate::live_microphone::ModelComponent;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use crate::ui_egui::command_palette::CommandPaletteState;
use crate::ui_egui::control_bar_state::ControlBarState;
use crate::ui_egui::daemon_bridge::StudioDaemonBridge;
use crate::ui_egui::icons::Icon;
use crate::ui_egui::icons::icon_button;
use crate::ui_egui::icons::icon_label_button;
use crate::ui_egui::icons::icon_menu_button;
use crate::ui_egui::session::DeviceInventory;
use crate::ui_egui::session::ModelStatus;
use crate::ui_egui::session::OverallModelLoadProgress;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::session::SessionSettings;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::session::StudioMode;
use crate::ui_egui::theme::StudioTheme;
use crate::ui_egui::theme::StudioThemePreference;
use crate::ui_egui::transcript_directory::TranscriptDirectory;
use crate::ui_egui::views::fixed_slot;
use crate::ui_egui::views::format_count;
use crate::ui_egui::views::format_percent_u8;
use crate::ui_egui::views::slot_rtl;
use eframe::egui::Button;
use eframe::egui::ComboBox;
use eframe::egui::CornerRadius;
use eframe::egui::Frame;
use eframe::egui::Margin;
use eframe::egui::ProgressBar;
use eframe::egui::Rect;
use eframe::egui::RichText;
use eframe::egui::Sense;
use eframe::egui::Stroke;
use eframe::egui::StrokeKind;
use eframe::egui::TextEdit;
use eframe::egui::Ui;
use eframe::egui::pos2;
use eframe::egui::vec2;
use std::path::PathBuf;
use std::time::Duration;

/// Fixed transport button width accommodates `"Start"`, `"Stop"`, and `"Draining..."`.
pub const TRANSPORT_BUTTON_WIDTH: f32 = 112.0;
/// Fixed width for the startup loading percentage readout.
pub const LOADING_PCT_SLOT_WIDTH: f32 = 40.0;
const STATUS_ROW_HEIGHT: f32 = 20.0;

/// Minimal telemetry snapshot read once per frame for session controls and cues.
#[derive(Clone, Debug)]
struct ControlTelemetry {
    session: SessionStatus,
    speech_active: bool,
    latest_peak_dbfs: Option<f32>,
    loading: Option<OverallModelLoadProgress>,
    queued_windows: usize,
    active_plain_transcript: Option<PathBuf>,
    active_detailed_transcript: Option<PathBuf>,
    model_failure: Option<String>,
    startup_notice: Option<String>,
    last_error: Option<String>,
    playback_notice: Option<String>,
}

impl ControlTelemetry {
    fn read(session: &SessionController) -> Self {
        let data = session.lock();
        let model_failure = [&data.whisper, &data.phone, &data.vad]
            .into_iter()
            .find_map(|status| match status {
                ModelStatus::Failed(error) => Some(error.clone()),
                _ => None,
            });
        Self {
            session: data.session,
            speech_active: data.speech_active,
            latest_peak_dbfs: data.levels.back().map(|sample| sample.peak_dbfs),
            loading: data.overall_loading_progress(),
            queued_windows: data.queue.queued_windows,
            active_plain_transcript: data.active_transcript.clone(),
            active_detailed_transcript: data.active_detailed_transcript.clone(),
            model_failure,
            startup_notice: data.startup_notice.clone(),
            last_error: data.last_error.clone(),
            playback_notice: data.playback_notice.clone(),
        }
    }
}

/// Render the decluttered primary control strip and optional collapsible Settings drawer.
#[expect(
    clippy::too_many_arguments,
    reason = "control bar coordinates session, device, settings drawer, palette, and Dot slot cleanly"
)]
pub fn show(
    ui: &mut Ui,
    state: &mut ControlBarState,
    settings: &mut SessionSettings,
    devices: &mut DeviceInventory,
    session: &mut SessionController,
    daemon: &StudioDaemonBridge,
    palette: &mut CommandPaletteState,
    dot_armed: bool,
    show_dot_settings: impl FnOnce(&mut Ui, &mut SessionSettings, &SessionController),
) {
    let colors = StudioTheme::for_ui(ui);
    let telemetry = ControlTelemetry::read(session);
    show_primary_strip(
        ui, state, settings, session, daemon, palette, &telemetry, dot_armed,
    );

    if let Some(loading) = &telemetry.loading {
        ui.add_space(4.0);
        show_loading_strip(ui, loading, telemetry.session, telemetry.queued_windows);
    }
    if let Some(notice) = &telemetry.playback_notice {
        ui.colored_label(colors.warning, notice);
    }
    if let Some(error) = &telemetry.last_error {
        ui.add_space(4.0);
        ui.colored_label(colors.danger, error);
    } else if let Some(error) = &telemetry.model_failure {
        ui.add_space(4.0);
        ui.colored_label(colors.danger, "Model error")
            .on_hover_text(error);
    } else if let Some(notice) = &telemetry.startup_notice {
        ui.add_space(4.0);
        ui.colored_label(colors.warning, notice);
    }
    if let Some(notice) = &state.notice {
        ui.add_space(4.0);
        ui.colored_label(colors.success, notice);
    }
    if let Some(error) = &state.error {
        ui.add_space(4.0);
        ui.colored_label(colors.danger, error);
    }

    if state.settings_open {
        ui.add_space(6.0);
        show_settings_drawer(ui, state, settings, devices, session, show_dot_settings);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "primary strip coordinates transport, daemon model residency, transcript actions, and palette"
)]
fn show_primary_strip(
    ui: &mut Ui,
    state: &mut ControlBarState,
    settings: &SessionSettings,
    session: &mut SessionController,
    daemon: &StudioDaemonBridge,
    palette: &mut CommandPaletteState,
    telemetry: &ControlTelemetry,
    dot_armed: bool,
) {
    let colors = StudioTheme::for_ui(ui);
    ui.horizontal_wrapped(|ui| {
        show_transport_button(ui, state, settings, session, telemetry);
        show_live_status_cue(ui, settings, session, daemon, telemetry, dot_armed, state);
        ui.separator();
        show_active_transcript_actions(ui, state, settings, session, telemetry);
        ui.separator();

        let settings_button = if state.settings_open {
            Button::new(RichText::new("Settings").color(colors.text)).fill(colors.selection)
        } else {
            Button::new("Settings")
        };
        if ui
            .add(settings_button)
            .on_hover_text("Show or hide device, recording, folder, and batching settings")
            .clicked()
        {
            state.toggle_settings();
        }

        if ui
            .add(Button::new("Commands (Ctrl+K)"))
            .on_hover_text("Open command palette (Ctrl+K or Ctrl+Shift+P)")
            .clicked()
        {
            palette.toggle();
        }
    });
}

fn show_transport_button(
    ui: &mut Ui,
    state: &mut ControlBarState,
    settings: &SessionSettings,
    session: &mut SessionController,
    telemetry: &ControlTelemetry,
) {
    let colors = StudioTheme::for_ui(ui);
    let running = session.is_running();
    let draining = telemetry.session == SessionStatus::Draining;
    let (icon, label, fill) = if draining {
        (Icon::Stop, "Draining...", colors.warning)
    } else if running {
        (Icon::Stop, "Stop", colors.danger)
    } else {
        (Icon::Play, "Start", colors.success)
    };
    if icon_label_button(
        ui,
        icon,
        label,
        colors.bg,
        Some(fill),
        vec2(TRANSPORT_BUTTON_WIDTH, 24.0),
        !draining,
    )
    .clicked()
    {
        state.notice = None;
        state.error = None;
        if running {
            session.stop();
        } else if let Err(error) = session.start(settings) {
            session.lock().last_error = Some(error);
        }
    }
}

fn show_live_status_cue(
    ui: &mut Ui,
    settings: &SessionSettings,
    session: &mut SessionController,
    daemon: &StudioDaemonBridge,
    telemetry: &ControlTelemetry,
    dot_armed: bool,
    state: &mut ControlBarState,
) {
    let colors = StudioTheme::for_ui(ui);
    let (dot_color, status_text) = match telemetry.session {
        SessionStatus::Live if telemetry.speech_active => (colors.speech, "Speech"),
        SessionStatus::Live => (colors.success, "Live"),
        SessionStatus::Starting => (colors.accent, "Starting"),
        SessionStatus::Draining => (colors.warning, "Draining"),
        SessionStatus::Idle if settings.listen_only_in_overlay => (colors.muted, "Overlay only"),
        SessionStatus::Idle => (colors.muted, "Idle"),
    };

    let (dot_rect, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
    ui.painter()
        .circle_filled(dot_rect.center(), 4.0, dot_color);
    show_status_label(ui, status_text, dot_color);

    if telemetry.session == SessionStatus::Live {
        show_mini_level_meter(ui, telemetry.latest_peak_dbfs, telemetry.speech_active);
    }

    if settings.private {
        ui.label(
            RichText::new("Private")
                .small()
                .strong()
                .color(colors.warning),
        )
        .on_hover_text("Private mode enabled (isolated local storage)");
    }

    if dot_armed
        && ui
            .small_button(RichText::new("Dot armed").color(colors.accent))
            .on_hover_text("Dot sharing is armed. Click to open Settings.")
            .clicked()
    {
        state.settings_open = true;
    }

    show_model_residency(ui, state, settings, session, daemon);
}

/// Reserve room for every status at the current font scale, keeping adjacent controls still.
fn show_status_label(ui: &mut Ui, text: &str, color: eframe::egui::Color32) {
    use crate::ui_egui::views::slot_ltr;
    use eframe::egui::FontSelection;
    use eframe::egui::TextWrapMode;
    use eframe::egui::WidgetText;

    let width = [
        "Live",
        "Speech",
        "Starting",
        "Draining",
        "Overlay only",
        "Idle",
    ]
    .into_iter()
    .map(|label| {
        WidgetText::from(RichText::new(label).small().strong())
            .into_galley(
                ui,
                Some(TextWrapMode::Extend),
                f32::INFINITY,
                FontSelection::Default,
            )
            .size()
            .x
    })
    .fold(0.0_f32, f32::max)
    .ceil();
    fixed_slot(ui, width, 18.0, slot_ltr(), |ui| {
        ui.label(RichText::new(text).small().strong().color(color));
    });
}

fn show_mini_level_meter(ui: &mut Ui, peak_dbfs: Option<f32>, speech_active: bool) {
    let colors = StudioTheme::for_ui(ui);
    let meter_size = vec2(44.0, 10.0);
    let (rect, response) = ui.allocate_exact_size(meter_size, Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(3), colors.bg);
        painter.rect_stroke(
            rect,
            CornerRadius::same(3),
            Stroke::new(1.0, colors.border),
            StrokeKind::Inside,
        );
        let dbfs = peak_dbfs.unwrap_or(-96.0);
        let level = ((dbfs + 60.0) / 60.0).clamp(0.0, 1.0);
        if level > 0.01 {
            let fill_color = if speech_active {
                colors.speech
            } else {
                colors.level_color(dbfs)
            };
            let inner = rect.shrink(1.5);
            let fill_rect = Rect::from_min_max(
                inner.min,
                pos2(inner.left() + inner.width() * level, inner.bottom()),
            );
            painter.rect_filled(fill_rect, CornerRadius::same(2), fill_color);
        }
    }
    if let Some(dbfs) = peak_dbfs {
        response.on_hover_text(format!("Live peak {dbfs:.1} dBFS"));
    }
}

fn show_active_transcript_actions(
    ui: &mut Ui,
    state: &mut ControlBarState,
    settings: &SessionSettings,
    session: &SessionController,
    telemetry: &ControlTelemetry,
) {
    let colors = StudioTheme::for_ui(ui);
    let plain = telemetry.active_plain_transcript.as_ref();
    let detailed = telemetry.active_detailed_transcript.as_ref();
    let has_plain = plain.is_some();
    let copied = state.recently_copied_plain_path();

    let copy_label = if copied { "Copied" } else { "Copy plain path" };
    let copy_fg = if copied { colors.success } else { colors.text };
    let copy_response = icon_label_button(
        ui,
        Icon::Copy,
        copy_label,
        copy_fg,
        Some(colors.panel_alt),
        vec2(108.0, 22.0),
        has_plain,
    );
    let copy_response = if let Some(path) = plain {
        copy_response.on_hover_text(format!("Copy plain transcript path: {}", path.display()))
    } else {
        copy_response.on_disabled_hover_text(
            "No active transcript file (enable Keep transcripts or Keep recordings in Settings)",
        )
    };
    if copy_response.clicked()
        && let Some(path) = plain
    {
        ui.ctx().copy_text(path.display().to_string());
        state.mark_plain_path_copied();
    }

    let open_response = ui.add_enabled(has_plain, Button::new("Open in VS Code"));
    let open_response = if let Some(path) = plain {
        open_response.on_hover_text(format!("Open plain transcript: {}", path.display()))
    } else {
        open_response.on_disabled_hover_text("No active transcript file")
    };
    if open_response.clicked()
        && let Some(path) = plain
    {
        state.open_in_vs_code(path.clone(), ui.ctx().clone());
    }

    show_transcript_more_menu(ui, state, settings, session, plain, detailed);
}

fn show_transcript_more_menu(
    ui: &mut Ui,
    state: &mut ControlBarState,
    settings: &SessionSettings,
    session: &SessionController,
    plain: Option<&PathBuf>,
    detailed: Option<&PathBuf>,
) {
    let colors = StudioTheme::for_ui(ui);
    let has_plain = plain.is_some();
    let has_detailed = detailed.is_some();
    icon_menu_button(
        ui,
        Icon::MoreHorizontal,
        22.0,
        13.0,
        colors.muted,
        "More transcript file actions (detailed .ndjson, copy paths, open folder)",
        |ui| {
            if ui
                .add_enabled(
                    has_detailed,
                    Button::new("Open detailed transcript in VS Code (.ndjson)"),
                )
                .clicked()
            {
                if let Some(path) = detailed {
                    state.open_in_vs_code(path.clone(), ui.ctx().clone());
                }
                ui.close();
            }
            if ui
                .add_enabled(
                    has_detailed,
                    Button::new("Copy detailed transcript path (.ndjson)"),
                )
                .clicked()
            {
                if let Some(path) = detailed {
                    ui.ctx().copy_text(path.display().to_string());
                    state.error = None;
                }
                ui.close();
            }
            if ui
                .add_enabled(has_plain, Button::new("Show plain transcript in Explorer"))
                .clicked()
            {
                if let Some(path) = plain {
                    state.open_in_explorer(path.clone(), ui.ctx().clone());
                }
                ui.close();
            }
            if ui
                .add_enabled(
                    has_detailed,
                    Button::new("Show detailed transcript in Explorer"),
                )
                .clicked()
            {
                if let Some(path) = detailed {
                    state.open_in_explorer(path.clone(), ui.ctx().clone());
                }
                ui.close();
            }
            ui.separator();
            if ui.button("Open transcript folder").clicked() {
                let (home, directory) = session.transcript_destination(settings);
                state.open_transcript_folder(home, directory, ui.ctx().clone());
                ui.close();
            }
        },
    );
}

pub(super) fn show_settings_drawer(
    ui: &mut Ui,
    state: &mut ControlBarState,
    settings: &mut SessionSettings,
    devices: &mut DeviceInventory,
    session: &SessionController,
    show_dot_settings: impl FnOnce(&mut Ui, &mut SessionSettings, &SessionController),
) {
    // Withdraw the previous idle settings before a user action can change
    // Private, the microphone or retention. If a shortcut has already won
    // the lock, the session is running and storage controls are disabled.
    // Studio publishes the edited snapshot at the end of the frame.
    if ui.input(|input| {
        input.pointer.any_click()
            || input.events.iter().any(|event| {
                matches!(
                    event,
                    eframe::egui::Event::Key { .. }
                        | eframe::egui::Event::Text(_)
                        | eframe::egui::Event::Paste(_)
                        | eframe::egui::Event::AccessKitActionRequest(_)
                )
            })
    }) {
        session.revoke_overlay();
    }
    let running = session.is_running();
    settings_frame(ui).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        show_audio_settings_row(ui, settings, devices, session, running);
        ui.add_space(4.0);
        show_session_settings_row(ui, settings, running);
        ui.add_space(4.0);
        state.speech.show(ui, session);
        ui.add_space(4.0);
        show_storage_settings_row(ui, state, settings, session, running);
        if cfg!(feature = "dot") {
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);
            show_dot_settings(ui, settings, session);
        }
    });
}

pub(super) fn settings_frame(ui: &Ui) -> Frame {
    let colors = StudioTheme::for_ui(ui);
    Frame::new()
        .fill(colors.panel_alt)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 8))
}

fn show_audio_settings_row(
    ui: &mut Ui,
    settings: &mut SessionSettings,
    devices: &mut DeviceInventory,
    session: &SessionController,
    running: bool,
) {
    let colors = StudioTheme::for_ui(ui);
    ui.horizontal_wrapped(|ui| {
        let previous = (settings.computer_audio, settings.playback.clone());
        show_device_selectors(ui, settings, devices);
        if previous != (settings.computer_audio, settings.playback.clone()) {
            session.apply_playback(settings);
        }
        if settings.computer_audio {
            ui.separator();
            ui.add_enabled_ui(!running, |ui| {
                ui.label(RichText::new("Mic label").small().color(colors.muted));
                ui.add(
                    TextEdit::singleline(&mut settings.mic_label)
                        .hint_text("Mic")
                        .desired_width(84.0),
                );
                ui.label(RichText::new("System label").small().color(colors.muted));
                ui.add(
                    TextEdit::singleline(&mut settings.system_label)
                        .hint_text("System")
                        .desired_width(84.0),
                );
            });
        }
    });
}

pub(super) fn show_session_settings_row(
    ui: &mut Ui,
    settings: &mut SessionSettings,
    running: bool,
) {
    let colors = StudioTheme::for_ui(ui);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Theme").small().color(colors.muted));
        let theme_label = match (settings.theme, ui.visuals().dark_mode) {
            (StudioThemePreference::System, true) => "System (dark)",
            (StudioThemePreference::System, false) => "System (light)",
            (choice, _) => choice.label(),
        };
        ComboBox::from_id_salt("studio-theme")
            .width(112.0)
            .selected_text(theme_label)
            .show_ui(ui, |ui| {
                for choice in StudioThemePreference::ALL {
                    ui.selectable_value(&mut settings.theme, choice, choice.label());
                }
            })
            .response
            .on_hover_text("Follow the system appearance or use a fixed theme in Studio.");
        ui.separator();
        ui.label(
            RichText::new("Output mode")
                .small()
                .color(colors.muted),
        );
        ComboBox::from_id_salt("studio-mode")
            .width(146.0)
            .selected_text(settings.mode.label())
            .show_ui(ui, |ui| {
                for mode in StudioMode::ALL {
                    ui.selectable_value(&mut settings.mode, mode, mode.label());
                }
            });
        ui.add_enabled_ui(!running, |ui| {
            ui.label(RichText::new("Chunk").small().color(colors.muted));
            ComboBox::from_id_salt("studio-chunk")
                .width(84.0)
                .selected_text(format!("{} ms", settings.chunk_ms.get()))
                .show_ui(ui, |ui| {
                    for chunk in [500_u64, 1_000, 2_000, 5_000, 10_000] {
                        if let Ok(chunk) = MicrophoneChunkMilliseconds::try_from(chunk) {
                            ui.selectable_value(
                                &mut settings.chunk_ms,
                                chunk,
                                format!("{} ms", chunk.get()),
                            );
                        }
                    }
                })
                .response
                .on_hover_text("Maximum speech window duration before transcription");
        });
        ui.separator();
        ui.checkbox(&mut settings.listen_only_in_overlay, "Overlay only")
            .on_hover_text(
                "The microphone opens only while the dictation overlay is active. Models stay warm for the idle cooldown.",
            );
        ui.label(RichText::new("Cooldown").small().color(colors.muted));
        ComboBox::from_id_salt("studio-model-cooldown")
            .width(68.0)
            .selected_text(cooldown_label(settings.model_idle_unload_minutes))
            .show_ui(ui, |ui| {
                for minutes in [0_u32, 5, 15, 30, 60] {
                    ui.selectable_value(
                        &mut settings.model_idle_unload_minutes,
                        minutes,
                        cooldown_label(minutes),
                    );
                }
            })
            .response
            .on_hover_text(
                "Unload models after this much idle time while the microphone is stopped",
            );
        #[cfg(windows)]
        ui.checkbox(&mut settings.minimize_to_tray, "Minimize to tray")
            .on_hover_text(
                "Restore from the tray icon. Turn off to minimize to the taskbar. Close still exits.",
            );
    });
}

fn show_storage_settings_row(
    ui: &mut Ui,
    state: &mut ControlBarState,
    settings: &mut SessionSettings,
    session: &SessionController,
    running: bool,
) {
    let colors = StudioTheme::for_ui(ui);
    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(!running, |ui| {
            ui.checkbox(&mut settings.keep_recording, "Keep recordings")
                .on_hover_text(
                    "Retain captured WAV audio windows (also saves paired plain and detailed transcripts unless in Monitor mode).",
                );
            ui.checkbox(&mut settings.keep_transcripts, "Keep transcripts")
                .on_hover_text(
                    "Save paired .plain.txt and .detailed.ndjson transcripts independently of audio. Unavailable in Monitor mode.",
                );
            ui.checkbox(&mut settings.private, "Private")
                .on_hover_text("Separate unencrypted storage. See Recordings -> Private.");
            ui.separator();
            ui.label(
                RichText::new("Transcript folder")
                    .small()
                    .color(colors.muted),
            );
            if settings.private {
                ui.label("private/transcripts");
            } else {
                let mut use_default =
                    settings.transcript_directory == TranscriptDirectory::Default;
                let changed = ui.checkbox(&mut use_default, "Default").changed();
                if changed && use_default {
                    settings.transcript_directory = TranscriptDirectory::Default;
                    state.error = None;
                }
                let browse_label = if state.is_picking_folder() {
                    "Choosing..."
                } else {
                    "Pick folder..."
                };
                let browse =
                    ui.add_enabled(!state.is_picking_folder(), Button::new(browse_label));
                let browse = match &settings.transcript_directory {
                    TranscriptDirectory::Default => browse,
                    TranscriptDirectory::Custom(path) => {
                        browse.on_hover_text(path.display().to_string())
                    }
                };
                if (changed && !use_default) || browse.clicked() {
                    state.pick_transcript_folder(
                        &settings.transcript_directory,
                        ui.ctx().clone(),
                    );
                }
            }
        });
        if ui.button("Open folder").clicked() {
            let (home, directory) = session.transcript_destination(settings);
            state.open_transcript_folder(home, directory, ui.ctx().clone());
        }
    });
}

fn show_device_selectors(
    ui: &mut Ui,
    settings: &mut SessionSettings,
    devices: &mut DeviceInventory,
) {
    let colors = StudioTheme::for_ui(ui);
    ui.label(RichText::new("Microphone").small().color(colors.muted));
    ComboBox::from_id_salt("studio-mic")
        .width(184.0)
        .selected_text(devices.microphone_name(settings.microphone.as_deref()))
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut settings.microphone, None, "System default");
            for device in &devices.microphones {
                if let Some(id) = &device.id {
                    ui.selectable_value(&mut settings.microphone, Some(id.clone()), &device.name);
                }
            }
        });
    if icon_button(
        ui,
        Icon::Refresh,
        24.0,
        14.0,
        colors.muted,
        false,
        "Refresh audio devices",
    )
    .clicked()
    {
        *devices = DeviceInventory::refresh();
    }
    ui.separator();
    ui.checkbox(&mut settings.computer_audio, "Computer Audio");
    if settings.computer_audio {
        ComboBox::from_id_salt("studio-playback")
            .width(166.0)
            .selected_text(devices.playback_name(settings.playback.as_deref()))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut settings.playback, None, "System default");
                for device in &devices.playback {
                    if let Some(id) = &device.id {
                        ui.selectable_value(&mut settings.playback, Some(id.clone()), &device.name);
                    }
                }
            });
    }
}

fn cooldown_label(minutes: u32) -> String {
    if minutes == 0 {
        "Off".to_owned()
    } else {
        format!("{minutes}m")
    }
}

fn idle_timeout(settings: &SessionSettings) -> Option<Duration> {
    let minutes = settings.model_idle_unload_minutes;
    (minutes > 0).then(|| Duration::from_secs(u64::from(minutes) * 60))
}

fn show_model_residency(
    ui: &mut Ui,
    state: &mut ControlBarState,
    settings: &SessionSettings,
    session: &mut SessionController,
    daemon: &StudioDaemonBridge,
) {
    let colors = StudioTheme::for_ui(ui);
    let daemon_status = daemon.status_snapshot();
    let daemon_has_models = daemon_status.models.has_words()
        || daemon_status.models.phone_loaded
        || daemon_status.models.vad_loaded;
    if session.is_running() || (!session.models_loaded() && !daemon_has_models) {
        return;
    }
    ui.horizontal(|ui| {
        let remaining =
            idle_timeout(settings).and_then(|timeout| session.idle_unload_remaining(timeout));
        let label = remaining.map_or_else(
            || "Models warm".to_owned(),
            |remaining| {
                let minutes = remaining.as_secs().div_ceil(60);
                format!("Models warm ({minutes}m)")
            },
        );
        ui.label(RichText::new(label).small().color(colors.muted));
        let button_label = if state.is_unloading_models() {
            "Unloading..."
        } else {
            "Unload"
        };
        if ui
            .add_enabled(
                !state.is_unloading_models(),
                Button::new(button_label).small(),
            )
            .on_hover_text("Free shared daemon and local model memory now")
            .clicked()
        {
            state.start_model_unload(session, daemon, ui.ctx().clone(), true);
        }
    });
}

fn show_loading_strip(
    ui: &mut Ui,
    loading: &OverallModelLoadProgress,
    session: SessionStatus,
    queued_windows: usize,
) {
    let colors = StudioTheme::for_ui(ui);
    ui.horizontal_wrapped(|ui| {
        fixed_slot(
            ui,
            LOADING_PCT_SLOT_WIDTH,
            STATUS_ROW_HEIGHT,
            slot_rtl(),
            |ui| {
                ui.label(
                    RichText::new(format_percent_u8(loading.percent()))
                        .monospace()
                        .small()
                        .strong()
                        .color(colors.accent),
                );
            },
        );
        ui.add(
            ProgressBar::new(loading.fraction())
                .desired_width(160.0)
                .fill(colors.accent),
        );
        ui.label(
            RichText::new(&loading.stage_label)
                .small()
                .color(colors.text),
        );
        if queued_windows > 0 {
            ui.label(
                RichText::new(format!(
                    "· {} buffered",
                    format_count(queued_windows, "utterance", "utterances")
                ))
                .small()
                .color(colors.accent),
            );
        } else if session == SessionStatus::Live {
            ui.label(
                RichText::new("· early speech is buffered")
                    .small()
                    .color(colors.muted),
            );
        }
    });
}

/// Convenience accessor used by tests and the diagnostics view.
#[must_use]
pub fn whisper_component() -> ModelComponent {
    ModelComponent::Whisper
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_status_does_not_shift_next_control() {
        let ctx = eframe::egui::Context::default();
        StudioTheme::apply(&ctx);
        let mut output = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
            let colors = StudioTheme::for_ui(ui);
            let positions = ["Live", "Speech"].map(|label| {
                ui.horizontal_wrapped(|ui| {
                    let start = ui.cursor().min;
                    show_status_label(ui, label, colors.success);
                    let next = ui.label("Next control").rect.min;
                    next - start
                })
                .inner
            });
            assert!((positions[0].x - positions[1].x).abs() < 0.1);
            assert!((positions[0].y - positions[1].y).abs() < 0.1);
        });
        output.textures_delta.clear();
    }
}
