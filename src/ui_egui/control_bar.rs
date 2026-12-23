//! Always-visible studio control strip with quiet startup and fault cues.

use crate::live_microphone::ModelComponent;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use crate::ui_egui::icons::Icon;
use crate::ui_egui::icons::icon_button;
use crate::ui_egui::icons::icon_label_button;
use crate::ui_egui::session::DeviceInventory;
use crate::ui_egui::session::ModelStatus;
use crate::ui_egui::session::OverallModelLoadProgress;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::session::SessionSettings;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::session::StudioMode;
use crate::ui_egui::theme::StudioTheme;
use crate::ui_egui::transcript_directory::TranscriptDirectory;
use crate::ui_egui::views::fixed_slot;
use crate::ui_egui::views::format_count;
use crate::ui_egui::views::format_percent_u8;
use crate::ui_egui::views::slot_rtl;
use eframe::egui::ComboBox;
use eframe::egui::ProgressBar;
use eframe::egui::RichText;
use eframe::egui::Ui;
use eframe::egui::vec2;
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
    loading: Option<OverallModelLoadProgress>,
    queued_windows: usize,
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
            loading: data.overall_loading_progress(),
            queued_windows: data.queue.queued_windows,
            model_failure,
            startup_notice: data.startup_notice.clone(),
            last_error: data.last_error.clone(),
            playback_notice: data.playback_notice.clone(),
        }
    }
}

/// Render the top control strip.
pub fn show(
    ui: &mut Ui,
    settings: &mut SessionSettings,
    devices: &mut DeviceInventory,
    session: &mut SessionController,
) {
    let telemetry = ControlTelemetry::read(session);
    show_session_controls(ui, settings, devices, session, &telemetry);
    show_transcript_controls(ui, settings, session);
    if let Some(loading) = &telemetry.loading {
        ui.add_space(4.0);
        show_loading_strip(ui, loading, telemetry.session, telemetry.queued_windows);
    }
    if let Some(notice) = &telemetry.playback_notice {
        ui.colored_label(StudioTheme::WARNING, notice);
    }
    if let Some(error) = &telemetry.last_error {
        ui.add_space(4.0);
        ui.colored_label(StudioTheme::DANGER, error);
    } else if let Some(error) = &telemetry.model_failure {
        ui.add_space(4.0);
        ui.colored_label(StudioTheme::DANGER, "Model error")
            .on_hover_text(error);
    } else if let Some(notice) = &telemetry.startup_notice {
        ui.add_space(4.0);
        ui.colored_label(StudioTheme::WARNING, notice);
    }
}

fn show_session_controls(
    ui: &mut Ui,
    settings: &mut SessionSettings,
    devices: &mut DeviceInventory,
    session: &mut SessionController,
    telemetry: &ControlTelemetry,
) {
    ui.horizontal_wrapped(|ui| {
        let previous = (settings.computer_audio, settings.playback.clone());
        show_device_selectors(ui, settings, devices);
        if previous != (settings.computer_audio, settings.playback.clone()) {
            session.apply_playback(settings);
        }
    });
    ui.horizontal_wrapped(|ui| {
        show_transport_controls(ui, settings, session, telemetry);
        ui.separator();
        ComboBox::from_id_salt("studio-mode")
            .width(150.0)
            .selected_text(settings.mode.label())
            .show_ui(ui, |ui| {
                for mode in StudioMode::ALL {
                    ui.selectable_value(&mut settings.mode, mode, mode.label());
                }
            });
        ui.add_enabled_ui(!session.is_running(), |ui| {ui.checkbox(&mut settings.keep_recording, "Keep recordings");});
        ui.checkbox(&mut settings.listen_only_in_overlay, "Overlay only").on_hover_text(
            "The microphone opens only while the dictation overlay is active. Models stay warm for the idle cooldown.",
        );
        ComboBox::from_id_salt("studio-model-cooldown")
            .width(74.0)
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
            .on_hover_text("Unload models after this much idle time while the microphone is stopped");
        #[cfg(windows)]
        ui.checkbox(&mut settings.minimize_to_tray, "Minimize to tray")
            .on_hover_text("Restore from the tray icon. Turn off to minimize to the taskbar. Close still exits.");
    });
}

fn show_transcript_controls(
    ui: &mut Ui,
    settings: &mut SessionSettings,
    session: &SessionController,
) {
    let running = session.is_running();
    let id = ui.make_persistent_id("transcript-folder-error");
    let mut error = ui.data(|data| data.get_temp::<String>(id));
    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(!running, |ui| {
            ui.checkbox(&mut settings.private, "Private")
                .on_hover_text("Separate unencrypted storage. See Recordings → Private.");
            ui.checkbox(&mut settings.keep_transcripts, "Keep transcripts")
                .on_hover_text("Save text independently of audio. Unavailable in Monitor mode.");
            if settings.private {
                ui.label("private/transcripts");
                return;
            }
            let mut use_default = settings.transcript_directory == TranscriptDirectory::Default;
            let changed = ui
                .checkbox(&mut use_default, "Use default folder")
                .changed();
            if changed && use_default {
                settings.transcript_directory = TranscriptDirectory::Default;
                error = None;
            }
            let browse = ui.button("Browse…");
            let browse = match &settings.transcript_directory {
                TranscriptDirectory::Default => browse,
                TranscriptDirectory::Custom(path) => {
                    browse.on_hover_text(path.display().to_string())
                }
            };
            if (changed && !use_default) || browse.clicked() {
                let mut dialog = rfd::FileDialog::new();
                if let TranscriptDirectory::Custom(path) = &settings.transcript_directory {
                    dialog = dialog.set_directory(path);
                }
                if let Some(path) = dialog.pick_folder() {
                    settings.transcript_directory = TranscriptDirectory::Custom(path);
                    error = None;
                }
            }
        });
        if ui.button("Open transcript folder").clicked() {
            error = session
                .transcript_directory(settings)
                .and_then(|path| {
                    open::that_detached(path)
                        .map_err(|error| format!("Could not open folder: {error}"))
                })
                .err();
        }
    });
    show_active_transcript_actions(ui, session, &mut error);
    if settings.computer_audio {
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!running, |ui| {
                ui.label("Mic");
                ui.add(
                    eframe::egui::TextEdit::singleline(&mut settings.mic_label)
                        .hint_text("Mic")
                        .desired_width(90.),
                );
                ui.label("System");
                ui.add(
                    eframe::egui::TextEdit::singleline(&mut settings.system_label)
                        .hint_text("System")
                        .desired_width(90.),
                );
            });
        });
    }
    if let Some(message) = &error {
        ui.colored_label(StudioTheme::DANGER, message);
    }
    ui.data_mut(|data| {
        if let Some(error) = error {
            data.insert_temp(id, error);
        } else {
            data.remove::<String>(id);
        }
    });
}

fn show_active_transcript_actions(
    ui: &mut Ui,
    session: &SessionController,
    error: &mut Option<String>,
) {
    ui.horizontal_wrapped(|ui| {
        let active = session.lock().active_transcript.clone();
        let has_file = active.is_some();
        let copy = ui.add_enabled(
            has_file,
            eframe::egui::Button::new("Copy active transcript path"),
        );
        if copy.clicked()
            && let Some(path) = &active
        {
            ui.ctx().copy_text(path.display().to_string());
            *error = None;
        }
        let open = ui.add_enabled(
            has_file,
            eframe::egui::Button::new("Open active transcript in VS Code"),
        );
        if open.clicked()
            && let Some(path) = &active
        {
            *error = open_in_vs_code(path).err();
        }
        if !has_file {
            ui.label("No active transcript file");
        }
    });
}

fn open_in_vs_code(path: &std::path::Path) -> Result<(), String> {
    use std::env;
    use std::path::PathBuf;
    use std::process::Command;
    use std::process::Stdio;

    if !path.is_file() {
        return Err("The active transcript file is no longer available.".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut candidates: Vec<PathBuf> = ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"]
            .into_iter()
            .filter_map(env::var_os)
            .flat_map(|root| {
                let dir = PathBuf::from(root);
                [
                    dir.join("Programs/Microsoft VS Code/Code.exe"),
                    dir.join("Microsoft VS Code/Code.exe"),
                ]
            })
            .filter(|exe| exe.is_file())
            .collect();
        // Fall back to PATH-resolved launchers (covers Scoop and custom installs).
        candidates.push(PathBuf::from("Code.exe"));
        candidates.push(PathBuf::from("code.cmd"));

        let mut last_error = None;
        for executable in candidates {
            let mut command = Command::new(&executable);
            // Detached GUI launchers must not inherit Studio's stdio handles
            // (which may be detached after `FreeConsole()`).
            command
                .arg("--reuse-window")
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if executable
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd"))
            {
                command.creation_flags(CREATE_NO_WINDOW);
            }
            match command.spawn() {
                Ok(_) => return Ok(()),
                Err(error) => last_error = Some((executable, error)),
            }
        }
        Err(last_error.map_or_else(
            || {
                "Could not open VS Code (neither standard install path nor Code.exe/code.cmd on PATH was found).".into()
            },
            |(exe, error)| format!("Could not open VS Code ({}): {error}", exe.display()),
        ))
    }
    #[cfg(not(windows))]
    {
        Command::new("code")
            .arg("--reuse-window")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("Could not open VS Code: {error}"))
    }
}

fn show_device_selectors(
    ui: &mut Ui,
    settings: &mut SessionSettings,
    devices: &mut DeviceInventory,
) {
    ui.label(
        RichText::new("Microphone")
            .small()
            .color(StudioTheme::MUTED),
    );
    ComboBox::from_id_salt("studio-mic")
        .width(190.0)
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
        StudioTheme::MUTED,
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
            .width(170.0)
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

fn show_transport_controls(
    ui: &mut Ui,
    settings: &mut SessionSettings,
    session: &mut SessionController,
    telemetry: &ControlTelemetry,
) {
    let running = session.is_running();
    let draining = telemetry.session == SessionStatus::Draining;
    let (icon, label, fill) = if draining {
        (Icon::Stop, "Draining...", StudioTheme::WARNING)
    } else if running {
        (Icon::Stop, "Stop", StudioTheme::DANGER)
    } else {
        (Icon::Play, "Start", StudioTheme::SUCCESS)
    };
    if icon_label_button(
        ui,
        icon,
        label,
        StudioTheme::BG,
        Some(fill),
        vec2(TRANSPORT_BUTTON_WIDTH, 24.0),
        !draining,
    )
    .clicked()
    {
        if running {
            session.stop();
        } else if let Err(error) = session.start(settings) {
            session.lock().last_error = Some(error);
        }
    }
    ui.add_enabled_ui(!running, |ui| {
        ComboBox::from_id_salt("studio-chunk")
            .width(88.0)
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
    show_model_residency(ui, settings, session);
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

fn show_model_residency(ui: &mut Ui, settings: &SessionSettings, session: &mut SessionController) {
    if session.is_running() || !session.models_loaded() {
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
        ui.label(RichText::new(label).small().color(StudioTheme::MUTED));
        if ui
            .small_button("Unload")
            .on_hover_text("Free model memory now")
            .clicked()
        {
            let _ = session.unload_models();
        }
    });
}

fn show_loading_strip(
    ui: &mut Ui,
    loading: &OverallModelLoadProgress,
    session: SessionStatus,
    queued_windows: usize,
) {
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
                        .color(StudioTheme::ACCENT),
                );
            },
        );
        ui.add(
            ProgressBar::new(loading.fraction())
                .desired_width(160.0)
                .fill(StudioTheme::ACCENT),
        );
        ui.label(
            RichText::new(&loading.stage_label)
                .small()
                .color(StudioTheme::TEXT),
        );
        if queued_windows > 0 {
            ui.label(
                RichText::new(format!(
                    "· {} buffered",
                    format_count(queued_windows, "utterance", "utterances")
                ))
                .small()
                .color(StudioTheme::ACCENT),
            );
        } else if session == SessionStatus::Live {
            ui.label(
                RichText::new("· early speech is buffered")
                    .small()
                    .color(StudioTheme::MUTED),
            );
        }
    });
}

/// Convenience accessor used by tests and the diagnostics view.
#[must_use]
pub fn whisper_component() -> ModelComponent {
    ModelComponent::Whisper
}
