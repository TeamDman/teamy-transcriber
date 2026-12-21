//! Dark studio palette and `egui` style used by every view.

use crate::ui_egui::fonts;
use eframe::egui::Color32;
use eframe::egui::Context;
use eframe::egui::FontFamily;
use eframe::egui::FontId;
use eframe::egui::TextStyle;
use eframe::egui::Vec2;
use eframe::egui::Visuals;

/// High-contrast dark palette for the studio.
#[derive(Clone, Copy, Debug)]
pub struct StudioTheme;

impl StudioTheme {
    pub const BG: Color32 = Color32::from_rgb(0x12, 0x14, 0x18);
    pub const PANEL: Color32 = Color32::from_rgb(0x1a, 0x1d, 0x23);
    pub const PANEL_ALT: Color32 = Color32::from_rgb(0x22, 0x26, 0x2e);
    pub const BORDER: Color32 = Color32::from_rgb(0x32, 0x38, 0x42);
    pub const TEXT: Color32 = Color32::from_rgb(0xe8, 0xeb, 0xf0);
    pub const MUTED: Color32 = Color32::from_rgb(0x98, 0xa2, 0xb2);
    pub const ACCENT: Color32 = Color32::from_rgb(0x5a, 0xa9, 0xe6);
    pub const ACCENT_DIM: Color32 = Color32::from_rgb(0x2d, 0x5f, 0x86);
    pub const SUCCESS: Color32 = Color32::from_rgb(0x4c, 0xc3, 0x8a);
    pub const WARNING: Color32 = Color32::from_rgb(0xe0, 0xa8, 0x3e);
    pub const DANGER: Color32 = Color32::from_rgb(0xe0, 0x5c, 0x5c);
    pub const SPEECH: Color32 = Color32::from_rgb(0xf2, 0xb9, 0x4b);
    pub const WAVE: Color32 = Color32::from_rgb(0x4c, 0xc9, 0xf0);

    /// Read the user's current Windows Personalization accent color from DWM settings.
    #[must_use]
    pub fn windows_accent_color() -> Option<Color32> {
        #[cfg(windows)]
        {
            windows_accent::read()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// Blend `color` toward white by `amount` (`0.0..=1.0`) for dark-surface highlights.
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped [0, 255] interpolated color channels fit cleanly in u8"
    )]
    pub fn lift_for_dark_surface(color: Color32, amount: f32) -> Color32 {
        let t = amount.clamp(0.0, 1.0);
        let lift = |channel: u8| -> u8 {
            let base = f32::from(channel);
            (base + (255.0 - base) * t).round().clamp(0.0, 255.0) as u8
        };
        Color32::from_rgb(lift(color.r()), lift(color.g()), lift(color.b()))
    }

    /// Install the studio visuals and typography.
    pub fn apply(context: &Context) {
        fonts::configure_studio_fonts(context);
        Self::apply_visuals(context);
    }

    /// Also used by the virtual viewport with egui's bundled fonts.
    pub(super) fn apply_visuals(context: &Context) {
        let mut visuals = Visuals::dark();
        visuals.override_text_color = Some(Self::TEXT);
        visuals.panel_fill = Self::PANEL;
        visuals.window_fill = Self::PANEL;
        visuals.extreme_bg_color = Self::BG;
        visuals.faint_bg_color = Self::PANEL_ALT;
        visuals.code_bg_color = Self::BG;
        visuals.selection.bg_fill = Self::ACCENT_DIM;
        visuals.selection.stroke = eframe::egui::Stroke::new(1.0, Self::TEXT);
        visuals.window_stroke = eframe::egui::Stroke::new(1.0, Self::BORDER);
        visuals.hyperlink_color = Self::ACCENT;
        visuals.warn_fg_color = Self::WARNING;
        visuals.error_fg_color = Self::DANGER;
        visuals.widgets.noninteractive.bg_fill = Self::PANEL;
        visuals.widgets.noninteractive.bg_stroke = eframe::egui::Stroke::new(1.0, Self::BORDER);
        visuals.widgets.noninteractive.fg_stroke = eframe::egui::Stroke::new(1.0, Self::TEXT);
        for widget in [
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
            &mut visuals.widgets.open,
        ] {
            widget.corner_radius = eframe::egui::CornerRadius::same(4);
        }
        visuals.widgets.inactive.bg_fill = Self::PANEL_ALT;
        visuals.widgets.inactive.weak_bg_fill = Self::PANEL_ALT;
        visuals.widgets.inactive.bg_stroke = eframe::egui::Stroke::new(1.0, Self::BORDER);
        visuals.widgets.inactive.fg_stroke = eframe::egui::Stroke::new(1.0, Self::MUTED);
        visuals.widgets.hovered.bg_fill = Self::BORDER;
        visuals.widgets.hovered.weak_bg_fill = Self::BORDER;
        visuals.widgets.hovered.bg_stroke = eframe::egui::Stroke::new(1.0, Self::ACCENT_DIM);
        visuals.widgets.hovered.fg_stroke = eframe::egui::Stroke::new(1.0, Self::TEXT);
        visuals.widgets.active.bg_fill = Self::ACCENT_DIM;
        visuals.widgets.active.weak_bg_fill = Self::ACCENT_DIM;
        visuals.widgets.active.bg_stroke = eframe::egui::Stroke::new(1.0, Self::ACCENT);
        visuals.widgets.active.fg_stroke = eframe::egui::Stroke::new(1.0, Self::TEXT);
        context.set_visuals(visuals);
        context.all_styles_mut(|style| {
            style.spacing.item_spacing = eframe::egui::vec2(6.0, 5.0);
            style.spacing.button_padding = eframe::egui::vec2(8.0, 4.0);
            style.spacing.interact_size.y = 22.0;
            style.text_styles = text_styles();
        });
    }

    /// Level color for a dBFS reading.
    #[must_use]
    pub fn level_color(dbfs: f32) -> Color32 {
        if dbfs >= -6.0 {
            Self::DANGER
        } else if dbfs >= -18.0 {
            Self::WARNING
        } else if dbfs >= -60.0 {
            Self::SUCCESS
        } else {
            Self::MUTED
        }
    }
}

fn text_styles() -> std::collections::BTreeMap<TextStyle, FontId> {
    let mut styles = std::collections::BTreeMap::new();
    styles.insert(
        TextStyle::Heading,
        FontId::new(20.0, FontFamily::Proportional),
    );
    styles.insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
    styles.insert(
        TextStyle::Button,
        FontId::new(13.0, FontFamily::Proportional),
    );
    styles.insert(
        TextStyle::Small,
        FontId::new(11.5, FontFamily::Proportional),
    );
    styles.insert(
        TextStyle::Monospace,
        FontId::new(12.5, FontFamily::Monospace),
    );
    styles
}

/// Apply a compact spacing tweak around `ui`.
pub fn compact(ui: &mut eframe::egui::Ui, contents: impl FnOnce(&mut eframe::egui::Ui)) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);
        contents(ui);
    });
}

#[cfg(windows)]
mod windows_accent {
    use eframe::egui::Color32;
    use std::ffi::c_void;
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    use windows::Win32::System::Registry::RRF_RT_REG_DWORD;
    use windows::Win32::System::Registry::RegGetValueW;
    use windows::core::PCWSTR;
    use windows::core::w;

    pub(super) fn read() -> Option<Color32> {
        if let Some(abgr) = read_dwm_dword(w!("AccentColor")) {
            return Some(abgr_to_color32(abgr));
        }
        read_dwm_dword(w!("ColorizationColor")).map(argb_to_color32)
    }

    fn read_dwm_dword(value_name: PCWSTR) -> Option<u32> {
        let mut value = 0_u32;
        let mut size = u32::try_from(size_of::<u32>()).ok()?;
        // SAFETY: Reads a `REG_DWORD` into our 4-byte stack variable without opening a handle.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\DWM"),
                value_name,
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut value).cast::<c_void>()),
                Some(&raw mut size),
            )
        };
        status.is_ok().then_some(value)
    }

    pub(super) const fn abgr_to_color32(abgr: u32) -> Color32 {
        let r = (abgr & 0xFF) as u8;
        let g = ((abgr >> 8) & 0xFF) as u8;
        let b = ((abgr >> 16) & 0xFF) as u8;
        Color32::from_rgb(r, g, b)
    }

    pub(super) const fn argb_to_color32(argb: u32) -> Color32 {
        let r = ((argb >> 16) & 0xFF) as u8;
        let g = ((argb >> 8) & 0xFF) as u8;
        let b = (argb & 0xFF) as u8;
        Color32::from_rgb(r, g, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_installs_without_a_renderer() {
        let context = Context::default();
        StudioTheme::apply(&context);
    }

    #[test]
    fn level_colors_escalate_with_loudness() {
        assert_eq!(StudioTheme::level_color(-70.0), StudioTheme::MUTED);
        assert_eq!(StudioTheme::level_color(-30.0), StudioTheme::SUCCESS);
        assert_eq!(StudioTheme::level_color(-12.0), StudioTheme::WARNING);
        assert_eq!(StudioTheme::level_color(-3.0), StudioTheme::DANGER);
    }

    #[cfg(windows)]
    #[test]
    fn parses_dwm_abgr_and_argb_accent_dwords_identically() {
        // Real DWM values for #228357: AccentColor (ABGR) and ColorizationColor (ARGB).
        assert_eq!(
            windows_accent::abgr_to_color32(0xFF57_8322),
            Color32::from_rgb(0x22, 0x83, 0x57)
        );
        assert_eq!(
            windows_accent::argb_to_color32(0x0022_8357),
            Color32::from_rgb(0x22, 0x83, 0x57)
        );
    }
}
