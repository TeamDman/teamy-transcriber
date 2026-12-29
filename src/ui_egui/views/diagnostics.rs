//! Device, model, and runtime diagnostics with a copyable summary.

use crate::live_microphone::ModelComponent;
use crate::ui_egui::session::DeviceInventory;
use crate::ui_egui::session::DiagnosticsInfo;
use crate::ui_egui::session::InputDevice;
use crate::ui_egui::session::StudioData;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::RichText;
use eframe::egui::Ui;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::Mutex;

/// State owned by the diagnostics view.
#[derive(Debug, Default)]
pub struct DiagnosticsViewState {
    pub show_ids: bool,
}

/// Render the diagnostics view.
pub fn show(
    ui: &mut Ui,
    state: &mut DiagnosticsViewState,
    devices: &mut DeviceInventory,
    diagnostics: &DiagnosticsInfo,
    studio: &Arc<Mutex<StudioData>>,
) {
    let colors = StudioTheme::for_ui(ui);
    ui.horizontal(|ui| {
        if ui.button("Refresh devices").clicked() {
            *devices = DeviceInventory::refresh();
        }
        ui.checkbox(&mut state.show_ids, "Show endpoint IDs");
        if ui.button("Copy Diagnostic Summary").clicked() {
            ui.ctx()
                .copy_text(diagnostic_summary(devices, diagnostics, studio));
        }
    });
    ui.separator();
    eframe::egui::ScrollArea::vertical().show(ui, |ui| {
        ui.collapsing(RichText::new("Microphones").strong(), |ui| {
            device_list(
                ui,
                &devices.microphones,
                state.show_ids,
                "No microphones found.",
            );
        });
        ui.collapsing(RichText::new("Playback / loopback").strong(), |ui| {
            device_list(
                ui,
                &devices.playback,
                state.show_ids,
                "No playback devices found.",
            );
        });
        ui.collapsing(RichText::new("Models").strong(), |ui| {
            model_row(ui, "Whisper", &diagnostics.whisper_model);
            model_row(ui, "Phone", &diagnostics.phone_model);
            ui.label(format!(
                "Silero VAD: {}",
                if diagnostics.vad_present {
                    "present"
                } else {
                    "not found in the Whisper model directory"
                }
            ));
            if let Ok(data) = studio.lock() {
                for (component, name) in [
                    (ModelComponent::Whisper, "Whisper"),
                    (ModelComponent::Phone, "PhoneticXeus"),
                    (ModelComponent::Vad, "Silero VAD"),
                ] {
                    ui.label(format!("  {name}: {}", data.model(component).state_label()));
                }
            }
        });
        ui.collapsing(RichText::new("Runtime").strong(), |ui| {
            ui.monospace(&diagnostics.cuda_label);
        });
        if let Some(error) = &devices.error {
            ui.add_space(6.0);
            ui.colored_label(colors.danger, error);
        }
    });
}

fn device_list(ui: &mut Ui, devices: &[InputDevice], show_ids: bool, empty: &str) {
    let colors = StudioTheme::for_ui(ui);
    if devices.is_empty() {
        ui.label(RichText::new(empty).color(colors.muted));
        return;
    }
    for device in devices {
        ui.horizontal_wrapped(|ui| {
            if device.is_default {
                ui.label(
                    RichText::new("Default")
                        .small()
                        .strong()
                        .color(colors.accent),
                );
            }
            ui.strong(&device.name);
            if let Some(rate) = device.sample_rate_hz {
                ui.label(
                    RichText::new(format!("{rate} Hz"))
                        .small()
                        .color(colors.muted),
                );
            }
            if let Some(channels) = device.channels {
                ui.label(
                    RichText::new(format!("{channels} ch"))
                        .small()
                        .color(colors.muted),
                );
            }
            if show_ids {
                ui.monospace(
                    RichText::new(device.id.as_deref().unwrap_or("<none>"))
                        .small()
                        .color(colors.muted),
                );
            }
        });
    }
}

fn model_row(ui: &mut Ui, name: &str, path: &Result<std::path::PathBuf, String>) {
    let colors = StudioTheme::for_ui(ui);
    match path {
        Ok(path) => {
            ui.label(format!("{name}:"));
            ui.monospace(path.display().to_string());
        }
        Err(error) => {
            ui.colored_label(colors.danger, format!("{name}: {error}"));
        }
    }
}

/// Build the plain-text diagnostic summary copied to the clipboard.
#[must_use]
pub fn diagnostic_summary(
    devices: &DeviceInventory,
    diagnostics: &DiagnosticsInfo,
    studio: &Arc<Mutex<StudioData>>,
) -> String {
    let mut summary = String::new();
    summary.push_str("Teamy Transcriber studio diagnostics\n");
    let _ = writeln!(summary, "Runtime: {}", diagnostics.cuda_label);
    let _ = writeln!(
        summary,
        "Whisper model: {}",
        path_text(&diagnostics.whisper_model)
    );
    let _ = writeln!(
        summary,
        "Phone model: {}",
        path_text(&diagnostics.phone_model)
    );
    let _ = writeln!(summary, "Silero VAD present: {}", diagnostics.vad_present);
    summary.push_str("\nMicrophones:\n");
    for device in &devices.microphones {
        let _ = writeln!(
            summary,
            "  {}{} {} Hz {}",
            if device.is_default { "* " } else { "  " },
            device.name,
            device
                .sample_rate_hz
                .map_or_else(|| "?".to_owned(), |rate| rate.to_string()),
            device
                .channels
                .map_or_else(String::new, |channels| format!("{channels} ch")),
        );
    }
    summary.push_str("\nPlayback:\n");
    for device in &devices.playback {
        let _ = writeln!(
            summary,
            "  {}{} {} Hz",
            if device.is_default { "* " } else { "  " },
            device.name,
            device
                .sample_rate_hz
                .map_or_else(|| "?".to_owned(), |rate| rate.to_string()),
        );
    }
    if let Ok(data) = studio.lock() {
        summary.push_str("\nLive state:\n");
        let _ = writeln!(summary, "  Session: {:?}", data.session);
        if let Some(device) = &data.device {
            let _ = writeln!(
                summary,
                "  Device: {} · {} Hz · {} ch · {}",
                device.name, device.sample_rate_hz, device.channels, device.format_label
            );
        }
        let _ = writeln!(
            summary,
            "  Queue: {:.2}s · {} windows · draining {}",
            data.queue.unprocessed_audio_secs, data.queue.queued_windows, data.queue.draining
        );
    }
    if let Some(error) = &devices.error {
        let _ = writeln!(summary, "\nDevice error: {error}");
    }
    summary
}

fn path_text(path: &Result<std::path::PathBuf, String>) -> String {
    match path {
        Ok(path) => path.display().to_string(),
        Err(error) => format!("unavailable ({error})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_includes_runtime_and_device_markers() {
        let devices = DeviceInventory {
            microphones: vec![InputDevice {
                id: Some("mic-1".to_owned()),
                name: "Studio Mic".to_owned(),
                is_default: true,
                sample_rate_hz: Some(48_000),
                channels: Some(2),
            }],
            playback: Vec::new(),
            error: None,
        };
        let diagnostics = DiagnosticsInfo {
            whisper_model: Ok(std::path::PathBuf::from("models/whisper")),
            phone_model: Err("missing".to_owned()),
            vad_present: true,
            cuda_label: "CUDA device 0".to_owned(),
        };
        let studio = Arc::new(Mutex::new(StudioData::default()));
        let summary = diagnostic_summary(&devices, &diagnostics, &studio);
        assert!(summary.contains("CUDA device 0"));
        assert!(summary.contains("* Studio Mic"));
        assert!(summary.contains("Phone model: unavailable"));
    }
}
