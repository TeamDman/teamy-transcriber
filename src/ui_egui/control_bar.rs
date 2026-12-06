//! Always-visible studio control and telemetry strip.

use crate::live_microphone::ModelComponent;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::ui_egui::icons::Icon;
use crate::ui_egui::icons::icon_button;
use crate::ui_egui::icons::icon_label_button;
use crate::ui_egui::session::DeviceInventory;
use crate::ui_egui::session::ModelStatus;
use crate::ui_egui::session::QueueStatus;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::session::SessionSettings;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::session::StudioMode;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Align;
use eframe::egui::ComboBox;
use eframe::egui::Frame;
use eframe::egui::Layout;
use eframe::egui::Margin;
use eframe::egui::ProgressBar;
use eframe::egui::RichText;
use eframe::egui::Stroke;
use eframe::egui::Ui;
use eframe::egui::vec2;

/// Fixed slot widths keep telemetry elements from shifting horizontally as
/// values update between `idle`/`busy`, `quiet`/`SPEECH`, or multi-digit counts.
pub const PEAK_BAR_WIDTH: f32 = 148.0;
pub const RMS_BAR_WIDTH: f32 = 148.0;
pub const VAD_SLOT_WIDTH: f32 = 96.0;
pub const WHISPER_SLOT_WIDTH: f32 = 210.0;
pub const QUEUE_SLOT_WIDTH: f32 = 186.0;
pub const ALERT_SLOT_WIDTH: f32 = 148.0;
const METER_ROW_HEIGHT: f32 = 20.0;

/// Telemetry snapshot read once per frame before rendering controls.
#[derive(Clone, Debug)]
struct ControlTelemetry {
    session: SessionStatus,
    peak_dbfs: f32,
    rms_dbfs: f32,
    vad_probability: f32,
    speech_active: bool,
    silent_secs: f32,
    queue: QueueStatus,
    whisper: ModelStatus,
    last_error: Option<String>,
}

impl ControlTelemetry {
    fn read(session: &SessionController) -> Self {
        let data = session.lock();
        let latest = data.levels.back();
        Self {
            session: data.session,
            peak_dbfs: latest.map_or(-96.0, |sample| sample.peak_dbfs),
            rms_dbfs: latest.map_or(-96.0, |sample| sample.rms_dbfs),
            vad_probability: data.vad_probability,
            speech_active: data.speech_active,
            silent_secs: data.silent_secs,
            queue: data.queue,
            whisper: data.whisper.clone(),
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
    cuda: CudaWhisperOptions,
) {
    let telemetry = ControlTelemetry::read(session);
    Frame::new()
        .fill(StudioTheme::PANEL)
        .stroke(Stroke::new(1.0, StudioTheme::BORDER))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            show_session_controls(ui, settings, devices, session, &telemetry);
            ui.add_space(4.0);
            show_meters(ui, &telemetry, cuda);
            if let Some(error) = &telemetry.last_error {
                ui.colored_label(StudioTheme::DANGER, error);
            }
        });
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
        RichText::new("MIC")
            .small()
            .strong()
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
        vec2(102.0, 24.0),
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
    if !running {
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
    }
}

fn show_meters(ui: &mut Ui, telemetry: &ControlTelemetry, cuda: CudaWhisperOptions) {
    ui.horizontal_wrapped(|ui| {
        ui.add(
            ProgressBar::new(dbfs_fraction(telemetry.peak_dbfs))
                .desired_width(PEAK_BAR_WIDTH)
                .fill(StudioTheme::level_color(telemetry.peak_dbfs))
                .text(
                    RichText::new(format!("Peak {:5.1} dBFS", telemetry.peak_dbfs))
                        .monospace()
                        .small(),
                ),
        );
        ui.add(
            ProgressBar::new(dbfs_fraction(telemetry.rms_dbfs))
                .desired_width(RMS_BAR_WIDTH)
                .fill(StudioTheme::ACCENT)
                .text(
                    RichText::new(format!("RMS  {:5.1} dBFS", telemetry.rms_dbfs))
                        .monospace()
                        .small(),
                ),
        );
        fixed_slot(ui, VAD_SLOT_WIDTH, |ui| {
            let vad = format_vad_slot(telemetry.speech_active, telemetry.vad_probability);
            ui.label(RichText::new(vad).monospace().small().strong().color(
                if telemetry.speech_active {
                    StudioTheme::SPEECH
                } else {
                    StudioTheme::MUTED
                },
            ));
        });
        ui.separator();
        fixed_slot(ui, WHISPER_SLOT_WIDTH, |ui| {
            let label = format_whisper_slot(&telemetry.whisper, cuda);
            let response = ui.label(
                RichText::new(label)
                    .monospace()
                    .small()
                    .color(model_color(&telemetry.whisper)),
            );
            if let ModelStatus::Failed(error) = &telemetry.whisper {
                response.on_hover_text(error);
            }
        });
        ui.separator();
        fixed_slot(ui, QUEUE_SLOT_WIDTH, |ui| {
            let queue_color = queue_color(telemetry.queue);
            ui.label(
                RichText::new(format_queue_slot(telemetry.queue))
                    .monospace()
                    .small()
                    .strong()
                    .color(queue_color),
            );
        });
        fixed_slot(ui, ALERT_SLOT_WIDTH, |ui| {
            if telemetry.queue.draining {
                ui.label(
                    RichText::new(format!(
                        "DRAIN {:>3} win",
                        telemetry.queue.remaining_windows
                    ))
                    .monospace()
                    .small()
                    .strong()
                    .color(StudioTheme::WARNING),
                );
            } else if telemetry.silent_secs >= 3.0 {
                ui.label(
                    RichText::new(format!("MIC SILENT {:4.1}s", telemetry.silent_secs))
                        .monospace()
                        .small()
                        .strong()
                        .color(StudioTheme::DANGER),
                );
            }
        });
    });
}

fn fixed_slot(ui: &mut Ui, width: f32, add_contents: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        vec2(width, METER_ROW_HEIGHT),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.set_max_width(width);
            add_contents(ui);
        },
    );
}

fn format_vad_slot(speech_active: bool, vad_probability: f32) -> String {
    let pct = (vad_probability * 100.0).clamp(0.0, 100.0);
    if speech_active {
        format!("SPEECH {pct:3.0}%")
    } else {
        format!("quiet  {pct:3.0}%")
    }
}

fn format_whisper_slot(status: &ModelStatus, cuda: CudaWhisperOptions) -> String {
    format!(
        "Whisper {:<10} ({}/{})",
        status.compact_state(),
        cuda.device,
        cuda.batch_size
    )
}

fn format_queue_slot(queue: QueueStatus) -> String {
    format!(
        "Queue: {:5.2}s ({:>3} win)",
        queue.unprocessed_audio_secs, queue.queued_windows
    )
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

fn model_color(status: &ModelStatus) -> eframe::egui::Color32 {
    match status {
        ModelStatus::Ready { .. } | ModelStatus::Idle => StudioTheme::SUCCESS,
        ModelStatus::Loading | ModelStatus::Transcribing => StudioTheme::ACCENT,
        ModelStatus::Failed(_) => StudioTheme::DANGER,
        ModelStatus::Unknown => StudioTheme::MUTED,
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
    fn whisper_and_vad_slot_labels_have_constant_character_widths() {
        let cuda = CudaWhisperOptions::default();
        let idle = format_whisper_slot(&ModelStatus::Idle, cuda);
        let busy = format_whisper_slot(&ModelStatus::Transcribing, cuda);
        let loading = format_whisper_slot(&ModelStatus::Loading, cuda);
        let ready = format_whisper_slot(&ModelStatus::Ready { elapsed_ms: 1200 }, cuda);
        assert_eq!(idle.len(), busy.len());
        assert_eq!(idle.len(), loading.len());
        assert_eq!(idle.len(), ready.len());

        let quiet = format_vad_slot(false, 0.0);
        let speech = format_vad_slot(true, 1.0);
        assert_eq!(quiet.len(), speech.len());
    }
}
