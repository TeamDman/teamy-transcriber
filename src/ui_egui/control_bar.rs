//! Always-visible studio control and telemetry strip.

use crate::live_microphone::ModelComponent;
use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::ui_egui::session::DeviceInventory;
use crate::ui_egui::session::ModelStatus;
use crate::ui_egui::session::QueueStatus;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::session::SessionSettings;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::session::StudioMode;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Button;
use eframe::egui::ComboBox;
use eframe::egui::Frame;
use eframe::egui::Margin;
use eframe::egui::ProgressBar;
use eframe::egui::RichText;
use eframe::egui::Stroke;
use eframe::egui::Ui;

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
            ui.add_space(3.0);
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
                        ui.selectable_value(
                            &mut settings.microphone,
                            Some(id.clone()),
                            &device.name,
                        );
                    }
                }
            });
        if ui
            .button("⟳")
            .on_hover_text("Refresh audio devices")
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
                            ui.selectable_value(
                                &mut settings.playback,
                                Some(id.clone()),
                                &device.name,
                            );
                        }
                    }
                });
        });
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
        let running = session.is_running();
        let draining = telemetry.session == SessionStatus::Draining;
        let (label, fill) = if draining {
            ("Draining...", StudioTheme::WARNING)
        } else if running {
            ("■ Stop", StudioTheme::DANGER)
        } else {
            ("▶ Start", StudioTheme::SUCCESS)
        };
        if ui
            .add_enabled(
                !draining,
                Button::new(RichText::new(label).strong().color(StudioTheme::BG))
                    .fill(fill)
                    .min_size(eframe::egui::vec2(92.0, 24.0)),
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
    });
}

fn show_meters(ui: &mut Ui, telemetry: &ControlTelemetry, cuda: CudaWhisperOptions) {
    ui.horizontal_wrapped(|ui| {
        ui.add(
            ProgressBar::new(dbfs_fraction(telemetry.peak_dbfs))
                .desired_width(150.0)
                .fill(StudioTheme::level_color(telemetry.peak_dbfs))
                .text(format!("Peak {:.1} dBFS", telemetry.peak_dbfs)),
        );
        ui.add(
            ProgressBar::new(dbfs_fraction(telemetry.rms_dbfs))
                .desired_width(150.0)
                .fill(StudioTheme::ACCENT)
                .text(format!("RMS {:.1} dBFS", telemetry.rms_dbfs)),
        );
        let vad = if telemetry.speech_active {
            format!("SPEECH {:.0}%", telemetry.vad_probability * 100.0)
        } else {
            format!("quiet {:.0}%", telemetry.vad_probability * 100.0)
        };
        ui.label(
            RichText::new(vad)
                .small()
                .strong()
                .color(if telemetry.speech_active {
                    StudioTheme::SPEECH
                } else {
                    StudioTheme::MUTED
                }),
        );
        if telemetry.silent_secs >= 3.0 {
            ui.label(
                RichText::new(format!("MIC SILENT {:.1}s", telemetry.silent_secs))
                    .small()
                    .strong()
                    .color(StudioTheme::DANGER),
            );
        }
        ui.separator();
        ui.label(
            RichText::new(format!("Whisper CUDA {}", telemetry.whisper.badge("")))
                .small()
                .color(model_color(&telemetry.whisper)),
        );
        ui.label(
            RichText::new(format!("{} · {}", cuda.device, cuda.batch_size))
                .small()
                .color(StudioTheme::MUTED),
        );
        ui.separator();
        let queue_color = queue_color(telemetry.queue);
        ui.label(
            RichText::new(format!(
                "Queue: {:.2}s ({} win)",
                telemetry.queue.unprocessed_audio_secs, telemetry.queue.queued_windows
            ))
            .small()
            .strong()
            .color(queue_color),
        );
        if telemetry.queue.draining {
            ui.label(
                RichText::new(format!("draining {}", telemetry.queue.remaining_windows))
                    .small()
                    .color(StudioTheme::WARNING),
            );
        }
    });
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
}
