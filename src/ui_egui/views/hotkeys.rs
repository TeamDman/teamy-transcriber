//! Global hotkey configuration view with live key-chord capture.

use crate::ui_egui::hotkeys::HotkeyAction;
use crate::ui_egui::hotkeys::HotkeyBinding;
use crate::ui_egui::hotkeys::HotkeyChord;
use crate::ui_egui::hotkeys::HotkeyManager;
use crate::ui_egui::hotkeys::RegistrationStatus;
use crate::ui_egui::hotkeys::format_held_modifiers;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Button;
use eframe::egui::ComboBox;
use eframe::egui::CornerRadius;
use eframe::egui::Event;
use eframe::egui::Frame;
use eframe::egui::Key;
use eframe::egui::Margin;
use eframe::egui::Modifiers;
use eframe::egui::RichText;
use eframe::egui::ScrollArea;
use eframe::egui::Stroke;
use eframe::egui::Ui;
use eframe::egui::vec2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CaptureTarget {
    New,
    Rebind(u32),
}

/// Persistent UI state for the Hotkeys view.
#[derive(Debug, Default)]
pub struct HotkeysViewState {
    selected_action: HotkeyAction,
    capturing: Option<CaptureTarget>,
}

impl HotkeysViewState {
    /// Whether the view is currently listening for a key press to bind.
    #[must_use]
    pub const fn is_capturing(&self) -> bool {
        self.capturing.is_some()
    }

    /// Cancel any in-progress key capture (for example when leaving the Hotkeys page).
    pub fn cancel_capture(&mut self) {
        self.capturing = None;
    }
}

/// Render the global hotkeys configuration page.
pub fn show(ui: &mut Ui, state: &mut HotkeysViewState, manager: &mut HotkeyManager) {
    let colors = StudioTheme::for_ui(ui);
    if let Some(target) = state.capturing {
        manager.set_paused(true);
        if let Some(outcome) = poll_key_capture(ui) {
            match outcome {
                CaptureOutcome::Cancelled => {
                    state.capturing = None;
                }
                CaptureOutcome::Captured(chord) => {
                    let ok = match target {
                        CaptureTarget::New => manager.add_binding(state.selected_action, chord),
                        CaptureTarget::Rebind(id) => manager.rebind(id, chord),
                    };
                    if ok {
                        state.capturing = None;
                    }
                }
            }
        }
    } else {
        manager.set_paused(false);
    }

    let capture_before = state.capturing;
    let (action_update, remove_id) = show_editor(
        ui,
        state,
        manager.bindings(),
        |id| manager.registration_status(id),
        manager.last_error(),
    );
    if state.capturing.is_some() && state.capturing != capture_before {
        manager.clear_error();
    }
    if let Some((id, action)) = action_update {
        manager.set_action(id, action);
    }
    if let Some(id) = remove_id {
        if state.capturing == Some(CaptureTarget::Rebind(id)) {
            state.capturing = None;
        }
        manager.remove_binding(id);
    }
    if let Some(feedback) = manager.last_feedback() {
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);
        let time = feedback.at.format("%H:%M:%S");
        let color = if feedback.ok {
            colors.success
        } else {
            colors.warning
        };
        ui.label(
            RichText::new(format!("Last run at {time} · {}", feedback.message))
                .small()
                .color(color),
        );
    }
}

/// Paint the real controls without invoking a global listener or writing a binding.
pub(crate) fn show_editor(
    ui: &mut Ui,
    state: &mut HotkeysViewState,
    bindings: &[HotkeyBinding],
    registration_status: impl Fn(u32) -> RegistrationStatus,
    error: Option<&str>,
) -> (Option<(u32, HotkeyAction)>, Option<u32>) {
    let colors = StudioTheme::for_ui(ui);
    ui.strong("Hotkeys");
    ui.add_space(2.0);
    ui.label(
        RichText::new(
            "Global shortcuts work even when Teamy Transcriber is unfocused or minimized.",
        )
        .small()
        .color(colors.muted),
    );
    ui.add_space(10.0);

    show_add_section(ui, state);

    if let Some(error) = error {
        ui.add_space(8.0);
        ui.label(RichText::new(error).small().color(colors.danger));
    }

    ui.add_space(12.0);
    ui.separator();
    ui.add_space(10.0);

    if bindings.is_empty() {
        ui.label(
            RichText::new(
                "No hotkeys configured yet. Choose an action above and click Bind hotkey.",
            )
            .color(colors.muted),
        );
        return (None, None);
    }

    let mut action_update: Option<(u32, HotkeyAction)> = None;
    let mut remove_id: Option<u32> = None;

    ScrollArea::vertical()
        .id_salt("hotkeys-list-scroll")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for binding in bindings {
                let status = registration_status(binding.id);
                show_binding_row(
                    ui,
                    binding,
                    &status,
                    state,
                    &mut action_update,
                    &mut remove_id,
                );
                ui.add_space(6.0);
            }
        });

    (action_update, remove_id)
}

fn show_add_section(ui: &mut Ui, state: &mut HotkeysViewState) {
    let colors = StudioTheme::for_ui(ui);
    Frame::new()
        .fill(colors.bg)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Action").small().color(colors.muted));
                ComboBox::from_id_salt("hotkey-new-action")
                    .width(280.0)
                    .selected_text(state.selected_action.label())
                    .show_ui(ui, |ui| {
                        for action in HotkeyAction::ALL {
                            ui.selectable_value(&mut state.selected_action, action, action.label());
                        }
                    });

                let capturing_new = state.capturing == Some(CaptureTarget::New);
                if capturing_new {
                    let prompt = capture_prompt_label(ui);
                    let button = Button::new(RichText::new(prompt).color(colors.bg))
                        .fill(colors.accent)
                        .min_size(vec2(170.0, 24.0));
                    let _ = ui.add(button);
                    if ui
                        .add(Button::new("Cancel").min_size(vec2(64.0, 24.0)))
                        .clicked()
                    {
                        state.capturing = None;
                    }
                } else if ui
                    .add(
                        Button::new("Bind hotkey")
                            .fill(colors.panel_alt)
                            .min_size(vec2(108.0, 24.0)),
                    )
                    .on_hover_text("Click, then press the key combination you want to bind")
                    .clicked()
                {
                    state.capturing = Some(CaptureTarget::New);
                }
            });

            ui.add_space(6.0);
            let helper = if state.capturing == Some(CaptureTarget::New) {
                "Press a key or modifier combo now (for example F9 or Ctrl + Shift + G). Press Esc to cancel."
            } else {
                state.selected_action.description()
            };
            ui.label(RichText::new(helper).small().color(colors.muted));
        });
}

fn show_binding_row(
    ui: &mut Ui,
    binding: &HotkeyBinding,
    status: &RegistrationStatus,
    state: &mut HotkeysViewState,
    action_update: &mut Option<(u32, HotkeyAction)>,
    remove_id: &mut Option<u32>,
) {
    let colors = StudioTheme::for_ui(ui);
    let capturing_this = state.capturing == Some(CaptureTarget::Rebind(binding.id));

    Frame::new()
        .fill(colors.bg)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                show_keycap_badge(ui, &binding.chord.display_label());

                let mut selected_action = binding.action;
                // Leave room for status and actions on a compact, scaled window.
                let width = (ui.available_rect_before_wrap().width() - 222.0).clamp(214.0, 280.0);
                ComboBox::from_id_salt(("hotkey-row-action", binding.id))
                    .width(width)
                    .selected_text(selected_action.label())
                    .show_ui(ui, |ui| {
                        for action in HotkeyAction::ALL {
                            if ui
                                .selectable_value(&mut selected_action, action, action.label())
                                .changed()
                            {
                                *action_update = Some((binding.id, selected_action));
                            }
                        }
                    });

                show_registration_status(ui, status);

                if capturing_this {
                    let prompt = capture_prompt_label(ui);
                    let _ = ui.add(
                        Button::new(RichText::new(prompt).color(colors.bg))
                            .fill(colors.accent)
                            .min_size(vec2(150.0, 22.0)),
                    );
                    if ui
                        .add(Button::new("Cancel").min_size(vec2(60.0, 22.0)))
                        .clicked()
                    {
                        state.capturing = None;
                    }
                } else {
                    if ui
                        .add(
                            Button::new("Rebind")
                                .fill(colors.panel_alt)
                                .min_size(vec2(64.0, 22.0)),
                        )
                        .clicked()
                    {
                        state.capturing = Some(CaptureTarget::Rebind(binding.id));
                    }
                    if ui
                        .add(
                            Button::new(RichText::new("Remove").color(colors.danger))
                                .min_size(vec2(68.0, 22.0)),
                        )
                        .clicked()
                    {
                        *remove_id = Some(binding.id);
                    }
                }
            });
        });
}

fn show_registration_status(ui: &mut Ui, status: &RegistrationStatus) {
    let colors = StudioTheme::for_ui(ui);
    match status {
        RegistrationStatus::Active => {
            ui.label(RichText::new("Active").small().color(colors.success));
        }
        RegistrationStatus::Paused => {
            ui.label(RichText::new("Paused").small().color(colors.muted));
        }
        RegistrationStatus::Failed(reason) => {
            ui.label(RichText::new("Unavailable").small().color(colors.danger))
                .on_hover_text(reason);
        }
        RegistrationStatus::Unsupported => {
            ui.label(RichText::new("Windows only").small().color(colors.muted));
        }
    }
}

fn show_keycap_badge(ui: &mut Ui, label: &str) {
    let colors = StudioTheme::for_ui(ui);
    Frame::new()
        .fill(colors.panel_alt)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(label).monospace().strong().color(colors.text));
        });
}

fn capture_prompt_label(ui: &Ui) -> String {
    let modifiers = ui.ctx().input(|input| input.modifiers);
    let held = format_held_modifiers(modifiers);
    if held.is_empty() {
        "Press a key...".to_owned()
    } else {
        format!("{held} + ...")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CaptureOutcome {
    Cancelled,
    Captured(HotkeyChord),
}

fn poll_key_capture(ui: &Ui) -> Option<CaptureOutcome> {
    ui.ctx().input(|input| {
        for event in &input.events {
            if let Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } = *event
            {
                if key == Key::Escape && modifiers == Modifiers::NONE {
                    return Some(CaptureOutcome::Cancelled);
                }
                if let Some(chord) = HotkeyChord::from_egui(modifiers, key) {
                    return Some(CaptureOutcome::Captured(chord));
                }
            }
        }
        None
    })
}
