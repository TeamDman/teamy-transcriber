//! Always-visible studio control and telemetry strip.

use crate::live_microphone::ModelComponent;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use crate::ui_egui::icons::Icon;
use crate::ui_egui::icons::icon_button;
use crate::ui_egui::icons::icon_label_button;
use crate::ui_egui::session::DeviceInventory;
use crate::ui_egui::session::ModelStatus;
use crate::ui_egui::session::OverallModelLoadProgress;
use crate::ui_egui::session::QueueStatus;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::session::SessionSettings;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::session::StudioMode;
use crate::ui_egui::theme::StudioTheme;
use crate::ui_egui::views::fixed_slot;
use crate::ui_egui::views::format_dbfs;
use crate::ui_egui::views::format_percent_u8;
use crate::ui_egui::views::format_vad_compact;
use crate::ui_egui::views::slot_ltr;
use eframe::egui::ComboBox;
use eframe::egui::ProgressBar;
use eframe::egui::RichText;
use eframe::egui::Ui;
use eframe::egui::vec2;

/// Fixed slot widths keep telemetry elements from shifting horizontally as
/// values update between states or digit counts.
pub const PEAK_BAR_WIDTH: f32 = 152.0;
pub const RMS_BAR_WIDTH: f32 = 152.0;
pub const VAD_SLOT_WIDTH: f32 = 104.0;
pub const ACTIVITY_SLOT_WIDTH: f32 = 248.0;
pub const QUEUE_SLOT_WIDTH: f32 = 156.0;
pub const ALERT_SLOT_WIDTH: f32 = 148.0;
const METER_ROW_HEIGHT: f32 = 20.0;
const TRANSPORT_BUTTON_WIDTH: f32 = 112.0;

/// Telemetry snapshot read once per frame before rendering controls.
#[derive(Clone, Debug)]
struct ControlTelemetry {
    session: SessionStatus,
    peak_dbfs: f32,
    rms_dbfs: f32,
    vad_probability: Option<f32>,
    speech_active: bool,
    silent_secs: f32,
    queue: QueueStatus,
    loading: Option<OverallModelLoadProgress>,
    transcribing: bool,
    model_failure: Option<String>,
    startup_notice: Option<String>,
    last_error: Option<String>,
}

impl ControlTelemetry {
    fn read(session: &SessionController) -> Self {
        let data = session.lock();
        let latest = data.levels.back();
        let model_failure = [&data.whisper, &data.phone, &data.vad]
            .into_iter()
            .find_map(|status| match status {
                ModelStatus::Failed(error) => Some(error.clone()),
                _ => None,
            });
        Self {
            session: data.session,
            peak_dbfs: latest.map_or(-96.0, |sample| sample.peak_dbfs),
            rms_dbfs: latest.map_or(-96.0, |sample| sample.rms_dbfs),
            vad_probability: data.vad_probability,
            speech_active: data.speech_active,
            silent_secs: data.silent_secs,
            queue: data.queue,
            loading: data.overall_loading_progress(),
            transcribing: data.is_transcribing(),
            model_failure,
            startup_notice: data.startup_notice.clone(),
            last_error: data.last_error.clone(),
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
    ui.add_space(4.0);
    show_meters(ui, &telemetry);
    if let Some(error) = &telemetry.last_error {
        ui.add_space(2.0);
        ui.colored_label(StudioTheme::DANGER, error);
    } else if let Some(notice) = &telemetry.startup_notice {
        ui.add_space(2.0);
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
        show_device_selectors(ui, settings, devices);
        ui.separator();
        ComboBox::from_id_salt("studio-mode")
            .width(150.0)
            .selected_text(settings.mode.label())
            .show_ui(ui, |ui| {
                for mode in StudioMode::ALL {
                    ui.selectable_value(&mut settings.mode, mode, mode.label());
                }
            });
        ui.checkbox(&mut settings.keep_recording, "Keep recordings");
        ui.separator();
        show_transport_controls(ui, settings, session, telemetry);
    });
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
    ui.add_enabled_ui(settings.computer_audio, |ui| {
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
    });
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
            .width(90.0)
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
            });
    });
}

fn show_meters(ui: &mut Ui, telemetry: &ControlTelemetry) {
    ui.horizontal_wrapped(|ui| {
        ui.add(
            ProgressBar::new(dbfs_fraction(telemetry.peak_dbfs))
                .desired_width(PEAK_BAR_WIDTH)
                .fill(StudioTheme::level_color(telemetry.peak_dbfs))
                .text(
                    RichText::new(format_dbfs("Peak", telemetry.peak_dbfs))
                        .monospace()
                        .small(),
                ),
        );
        ui.add(
            ProgressBar::new(dbfs_fraction(telemetry.rms_dbfs))
                .desired_width(RMS_BAR_WIDTH)
                .fill(StudioTheme::ACCENT)
                .text(
                    RichText::new(format_dbfs("RMS", telemetry.rms_dbfs))
                        .monospace()
                        .small(),
                ),
        );
        fixed_slot(ui, VAD_SLOT_WIDTH, METER_ROW_HEIGHT, slot_ltr(), |ui| {
            let vad = format_vad_compact(telemetry.speech_active, telemetry.vad_probability);
            ui.label(RichText::new(vad).monospace().small().strong().color(
                if telemetry.speech_active {
                    StudioTheme::SPEECH
                } else {
                    StudioTheme::MUTED
                },
            ));
        });
        ui.separator();
        fixed_slot(
            ui,
            ACTIVITY_SLOT_WIDTH,
            METER_ROW_HEIGHT,
            slot_ltr(),
            |ui| {
                show_activity_slot(ui, telemetry);
            },
        );
        fixed_slot(ui, QUEUE_SLOT_WIDTH, METER_ROW_HEIGHT, slot_ltr(), |ui| {
            if let Some(queue_text) = format_queue_slot(telemetry.queue) {
                ui.label(
                    RichText::new(queue_text)
                        .monospace()
                        .small()
                        .strong()
                        .color(queue_color(telemetry.queue)),
                );
            }
        });
        fixed_slot(ui, ALERT_SLOT_WIDTH, METER_ROW_HEIGHT, slot_ltr(), |ui| {
            if telemetry.silent_secs >= 3.0 {
                ui.label(
                    RichText::new(format!("Mic silent {:4.1}s", telemetry.silent_secs))
                        .monospace()
                        .small()
                        .strong()
                        .color(StudioTheme::DANGER),
                );
            }
        });
    });
}

fn show_activity_slot(ui: &mut Ui, telemetry: &ControlTelemetry) {
    if let Some(loading) = &telemetry.loading {
        ui.add(
            ProgressBar::new(loading.fraction())
                .desired_width(88.0)
                .fill(StudioTheme::ACCENT),
        );
        ui.label(
            RichText::new(format_percent_u8(loading.percent()))
                .monospace()
                .small()
                .strong()
                .color(StudioTheme::ACCENT),
        );
        ui.label(
            RichText::new("Loading models")
                .small()
                .color(StudioTheme::MUTED),
        )
        .on_hover_text(&loading.stage_label);
    } else if let Some(error) = &telemetry.model_failure {
        ui.label(
            RichText::new("Model error")
                .small()
                .strong()
                .color(StudioTheme::DANGER),
        )
        .on_hover_text(error);
    } else if telemetry.transcribing {
        ui.label(
            RichText::new("Transcribing...")
                .small()
                .color(StudioTheme::ACCENT),
        );
    }
}

fn format_queue_slot(queue: QueueStatus) -> Option<String> {
    if queue.draining {
        Some(format!("Draining ({:>3} left)", queue.remaining_windows))
    } else if queue.queued_windows > 0 || queue.unprocessed_audio_secs > 0.0 {
        Some(format!(
            "Queue {:5.1}s ({:>3})",
            queue.unprocessed_audio_secs, queue.queued_windows
        ))
    } else {
        None
    }
}

fn dbfs_fraction(dbfs: f32) -> f32 {
    ((dbfs + 60.0) / 60.0).clamp(0.0, 1.0)
}

fn queue_color(queue: QueueStatus) -> eframe::egui::Color32 {
    if queue.draining {
        StudioTheme::WARNING
    } else if queue.unprocessed_audio_secs >= 5.0 || queue.queued_windows >= 3 {
        StudioTheme::DANGER
    } else if queue.unprocessed_audio_secs > 0.0 || queue.queued_windows > 0 {
        StudioTheme::WARNING
    } else {
        StudioTheme::SUCCESS
    }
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
    fn queue_colors_escalate_with_backlog() {
        assert_eq!(queue_color(QueueStatus::default()), StudioTheme::SUCCESS);
        assert_eq!(
            queue_color(QueueStatus {
                unprocessed_audio_secs: 1.0,
                queued_windows: 1,
                ..QueueStatus::default()
            }),
            StudioTheme::WARNING
        );
        assert_eq!(
            queue_color(QueueStatus {
                unprocessed_audio_secs: 9.0,
                queued_windows: 4,
                ..QueueStatus::default()
            }),
            StudioTheme::DANGER
        );
    }

    #[test]
    fn dbfs_fraction_is_clamped() {
        assert_eq!(dbfs_fraction(-96.0), 0.0);
        assert_eq!(dbfs_fraction(0.0), 1.0);
    }

    #[test]
    fn queue_slot_hides_when_empty_and_keeps_fixed_width_when_active() {
        assert_eq!(format_queue_slot(QueueStatus::default()), None);
        let one = format_queue_slot(QueueStatus {
            unprocessed_audio_secs: 1.2,
            queued_windows: 1,
            ..QueueStatus::default()
        })
        .unwrap();
        let many = format_queue_slot(QueueStatus {
            unprocessed_audio_secs: 12.4,
            queued_windows: 42,
            ..QueueStatus::default()
        })
        .unwrap();
        assert_eq!(one.len(), many.len());
    }
}
