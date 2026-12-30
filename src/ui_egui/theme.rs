//! Studio palettes and egui styles shared by every view.

mod studio_theme_preference;
use crate::ui_egui::fonts;
use eframe::egui::Color32;
use eframe::egui::Context;
use eframe::egui::CornerRadius;
use eframe::egui::FontFamily;
use eframe::egui::FontId;
use eframe::egui::Rgba;
use eframe::egui::Stroke;
use eframe::egui::TextStyle;
use eframe::egui::Theme;
use eframe::egui::ThemePreference;
use eframe::egui::Ui;
use eframe::egui::Vec2;
use eframe::egui::ViewportId;
use eframe::egui::Visuals;
pub use studio_theme_preference::StudioThemePreference;
use teamy_tracing::capture::LogLevel;

/// Semantic colors shared by widget styles, custom painters and the native overlay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StudioTheme {
    pub bg: Color32,
    pub panel: Color32,
    pub panel_alt: Color32,
    pub border: Color32,
    pub hover: Color32,
    pub outline: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub selection: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub speech: Color32,
    pub wave: Color32,
}

impl StudioTheme {
    pub const DARK: Self = Self {
        bg: Color32::from_rgb(0x12, 0x14, 0x18),
        panel: Color32::from_rgb(0x1a, 0x1d, 0x23),
        panel_alt: Color32::from_rgb(0x25, 0x2a, 0x33),
        border: Color32::from_rgb(0x3c, 0x43, 0x50),
        hover: Color32::from_rgb(0x31, 0x3b, 0x49),
        outline: Color32::from_rgb(0x77, 0x88, 0x9c),
        text: Color32::from_rgb(0xec, 0xf0, 0xf7),
        muted: Color32::from_rgb(0xb1, 0xbd, 0xce),
        accent: Color32::from_rgb(0x73, 0xc1, 0xff),
        selection: Color32::from_rgb(0x22, 0x43, 0x60),
        success: Color32::from_rgb(0x64, 0xd6, 0xa0),
        warning: Color32::from_rgb(0xf4, 0xc1, 0x66),
        danger: Color32::from_rgb(0xff, 0x91, 0x95),
        speech: Color32::from_rgb(0xff, 0xcc, 0x6f),
        wave: Color32::from_rgb(0x61, 0xd8, 0xf8),
    };

    pub const LIGHT: Self = Self {
        bg: Color32::from_rgb(0xff, 0xff, 0xff),
        panel: Color32::from_rgb(0xf5, 0xf8, 0xfb),
        panel_alt: Color32::from_rgb(0xe9, 0xef, 0xf5),
        border: Color32::from_rgb(0xca, 0xd4, 0xdf),
        hover: Color32::from_rgb(0xdf, 0xe9, 0xf3),
        outline: Color32::from_rgb(0x74, 0x84, 0x96),
        text: Color32::from_rgb(0x15, 0x23, 0x35),
        muted: Color32::from_rgb(0x39, 0x4d, 0x63),
        accent: Color32::from_rgb(0x00, 0x54, 0x93),
        selection: Color32::from_rgb(0xc4, 0xe2, 0xff),
        success: Color32::from_rgb(0x08, 0x60, 0x3f),
        warning: Color32::from_rgb(0x80, 0x48, 0x00),
        danger: Color32::from_rgb(0xaa, 0x1b, 0x30),
        speech: Color32::from_rgb(0x75, 0x40, 0x00),
        wave: Color32::from_rgb(0x00, 0x5e, 0x7b),
    };

    #[must_use]
    pub const fn for_theme(theme: Theme) -> &'static Self {
        match theme {
            Theme::Dark => &Self::DARK,
            Theme::Light => &Self::LIGHT,
        }
    }

    /// Read the local style so an in-flight frame always uses matching colors.
    #[must_use]
    pub fn for_ui(ui: &Ui) -> &'static Self {
        Self::for_theme(Theme::from_dark_mode(ui.visuals().dark_mode))
    }

    /// The native popup can be visible while the root window is asleep in the
    /// tray. A newer system signal wins until egui processes another root frame.
    /// Explicit overrides always win over the native signal.
    pub(super) fn for_overlay(ctx: &Context, system_hint: Option<(u64, Theme)>) -> &'static Self {
        if let Some((frame, system)) = system_hint
            && ctx.options(|options| options.theme_preference) == ThemePreference::System
            && (ctx.cumulative_frame_nr_for(ViewportId::ROOT) == frame
                || ctx.system_theme().is_none())
        {
            return Self::for_theme(system);
        }
        Self::for_theme(ctx.theme())
    }

    #[cfg(windows)]
    pub(super) fn windows_theme_hint(ctx: &Context) -> Option<(u64, Theme)> {
        let frame = ctx.cumulative_frame_nr_for(ViewportId::ROOT);
        windows_appearance::app_theme().map(|theme| (frame, theme))
    }

    /// Read the user's current Windows Personalization accent color from DWM settings.
    #[must_use]
    pub fn windows_accent_color() -> Option<Color32> {
        #[cfg(windows)]
        {
            windows_appearance::read()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// Adapt the user's DWM accent for overlay chrome while preserving its hue.
    ///
    /// Returns an opaque chromatic accent unchanged when it already meets WCAG AA
    /// contrast against `panel_alt`, or smoothly lifts/darkens its luminance in-hue
    /// until it reaches legible contrast. Falls back to `self.accent` only when no
    /// usable accent is present (`None`, translucent, or achromatic with low contrast).
    pub(crate) fn overlay_accent(&self, color: Option<Color32>) -> Color32 {
        const MIN_CONTRAST: f32 = 4.5;
        let Some(ink) = color.filter(|&ink| ink.a() == 255) else {
            return self.accent;
        };
        if contrast(ink, self.panel_alt) >= MIN_CONTRAST {
            return ink;
        }
        if ink.r() == ink.g() && ink.g() == ink.b() {
            return self.accent;
        }
        self.adjust_accent_luminance(ink, MIN_CONTRAST)
    }

    /// Pick the higher-contrast foreground ink (`bg` or `text`) for text placed on `surface`.
    #[must_use]
    pub(crate) fn contrast_ink(&self, surface: Color32) -> Color32 {
        if contrast(self.bg, surface) >= contrast(self.text, surface) {
            self.bg
        } else {
            self.text
        }
    }

    fn adjust_accent_luminance(&self, ink: Color32, target_contrast: f32) -> Color32 {
        let lift_lighter = relative_luminance(self.text) > relative_luminance(self.panel_alt);
        if lift_lighter {
            let max_channel = ink.r().max(ink.g()).max(ink.b());
            if max_channel > 0 {
                let max_scale = 255.0 / f32::from(max_channel);
                let ceiling = scale_rgb(ink, max_scale);
                if contrast(ceiling, self.panel_alt) >= target_contrast {
                    let mut lo = 1.0_f32;
                    let mut hi = max_scale;
                    for _ in 0..16 {
                        let mid = f32::midpoint(lo, hi);
                        if contrast(scale_rgb(ink, mid), self.panel_alt) >= target_contrast {
                            hi = mid;
                        } else {
                            lo = mid;
                        }
                    }
                    return scale_rgb(ink, hi);
                }
                return self.lerp_toward_text_until_contrast(ceiling, target_contrast);
            }
            return self.lerp_toward_text_until_contrast(ink, target_contrast);
        }

        if contrast(Color32::BLACK, self.panel_alt) >= target_contrast {
            let mut lo = 0.0_f32;
            let mut hi = 1.0_f32;
            for _ in 0..16 {
                let mid = f32::midpoint(lo, hi);
                if contrast(scale_rgb(ink, mid), self.panel_alt) >= target_contrast {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            return scale_rgb(ink, lo);
        }
        self.lerp_toward_text_until_contrast(ink, target_contrast)
    }

    fn lerp_toward_text_until_contrast(&self, base: Color32, target_contrast: f32) -> Color32 {
        let mut lo = 0.0_f32;
        let mut hi = 1.0_f32;
        for _ in 0..16 {
            let mid = f32::midpoint(lo, hi);
            if contrast(base.lerp_to_gamma(self.text, mid), self.panel_alt) >= target_contrast {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        base.lerp_to_gamma(self.text, hi)
    }

    /// Install the studio visuals and typography.
    pub fn apply(context: &Context) {
        fonts::configure_studio_fonts(context);
        Self::apply_visuals(context);
    }

    /// Populate *both* egui slots before the first `RawInput`. System may change
    /// the active slot at any frame, including after a native window is created.
    pub(super) fn apply_visuals(context: &Context) {
        context.options_mut(|options| options.fallback_theme = Theme::Dark);
        for theme in [Theme::Dark, Theme::Light] {
            let colors = Self::for_theme(theme);
            context.set_visuals_of(theme, colors.visuals(theme));
        }
        context.all_styles_mut(|style| {
            style.spacing.item_spacing = eframe::egui::vec2(6.0, 5.0);
            style.spacing.button_padding = eframe::egui::vec2(8.0, 4.0);
            style.spacing.interact_size.y = 22.0;
            style.text_styles = text_styles();
        });
    }

    fn visuals(&self, theme: Theme) -> Visuals {
        let mut visuals = theme.default_visuals();
        visuals.override_text_color = Some(self.text);
        visuals.weak_text_color = Some(self.muted);
        visuals.disabled_alpha = 0.82;
        visuals.panel_fill = self.panel;
        visuals.window_fill = self.panel;
        visuals.extreme_bg_color = self.bg;
        visuals.text_edit_bg_color = Some(self.bg);
        visuals.faint_bg_color = self.panel_alt;
        visuals.code_bg_color = self.bg;
        visuals.selection.bg_fill = self.selection;
        visuals.selection.stroke = Stroke::new(1.0, self.text);
        visuals.window_stroke = Stroke::new(1.0, self.border);
        visuals.hyperlink_color = self.accent;
        visuals.warn_fg_color = self.warning;
        visuals.error_fg_color = self.danger;
        visuals.text_cursor.stroke.color = self.accent;
        visuals.ime_composition.active_underline_stroke.color = self.accent;
        visuals.ime_composition.inactive_underline_stroke.color = self.muted;
        let widgets = &mut visuals.widgets;
        for (widget, fill, edge) in [
            (&mut widgets.noninteractive, self.panel, self.border),
            (&mut widgets.inactive, self.panel_alt, self.outline),
            (&mut widgets.hovered, self.hover, self.accent),
            (&mut widgets.active, self.selection, self.accent),
            (&mut widgets.open, self.selection, self.accent),
        ] {
            widget.corner_radius = CornerRadius::same(4);
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0, edge);
            widget.fg_stroke = Stroke::new(1.0, self.text);
        }
        visuals
    }

    pub(super) const fn log_color(&self, level: LogLevel) -> Color32 {
        match level {
            LogLevel::Trace | LogLevel::Debug => self.muted,
            LogLevel::Info => self.text,
            LogLevel::Warn => self.warning,
            LogLevel::Error => self.danger,
        }
    }

    /// Keep terminal syntax colors when possible, including in light mode.
    pub(super) fn readable_ink(&self, ink: Color32, surface: Color32) -> Color32 {
        let opaque = ink.to_opaque();
        for amount in [0.0, 0.25, 0.5, 0.75] {
            let candidate = opaque.lerp_to_gamma(self.text, amount);
            if contrast(candidate, surface) >= 4.5 {
                return candidate;
            }
        }
        self.text
    }

    /// Level color for a dBFS reading.
    #[must_use]
    pub const fn level_color(&self, dbfs: f32) -> Color32 {
        if dbfs >= -6.0 {
            self.danger
        } else if dbfs >= -18.0 {
            self.warning
        } else if dbfs >= -60.0 {
            self.success
        } else {
            self.muted
        }
    }
}

/// WCAG relative luminance in linear sRGB.
fn relative_luminance(color: Color32) -> f32 {
    let linear = Rgba::from(color);
    0.2126 * linear.r() + 0.7152 * linear.g() + 0.0722 * linear.b()
}

/// WCAG contrast uses relative luminance in linear sRGB.
fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (relative_luminance(a), relative_luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "scaled RGB channels are clamped to 0.0..=255.0 before converting to u8"
)]
fn scale_rgb(color: Color32, factor: f32) -> Color32 {
    let scale = |channel: u8| (f32::from(channel) * factor).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(scale(color.r()), scale(color.g()), scale(color.b()))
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
mod windows_appearance {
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

    pub(super) fn app_theme() -> Option<super::Theme> {
        match read_dword(
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
        ) {
            Some(0) => Some(super::Theme::Dark),
            Some(1) => Some(super::Theme::Light),
            _ => None,
        }
    }

    fn read_dwm_dword(value_name: PCWSTR) -> Option<u32> {
        read_dword(w!(r"Software\Microsoft\Windows\DWM"), value_name)
    }

    fn read_dword(key: PCWSTR, value_name: PCWSTR) -> Option<u32> {
        let mut value = 0_u32;
        let mut size = u32::try_from(size_of::<u32>()).ok()?;
        // SAFETY: Reads a `REG_DWORD` into our 4-byte stack variable without opening a handle.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key,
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
    fn follows_live_system_changes_and_pins_the_selected_egui_slot() {
        use eframe::egui::RawInput;

        let ctx = Context::default();
        StudioTheme::apply_visuals(&ctx);
        for (preference, os, expected) in [
            (StudioThemePreference::System, None, Theme::Dark),
            (
                StudioThemePreference::System,
                Some(Theme::Light),
                Theme::Light,
            ),
            (
                StudioThemePreference::System,
                Some(Theme::Dark),
                Theme::Dark,
            ),
            (
                StudioThemePreference::Light,
                Some(Theme::Dark),
                Theme::Light,
            ),
            (StudioThemePreference::Dark, Some(Theme::Light), Theme::Dark),
            (
                StudioThemePreference::System,
                Some(Theme::Light),
                Theme::Light,
            ),
        ] {
            preference.activate(&ctx);
            let mut output = ctx.run_ui(
                RawInput {
                    system_theme: os,
                    ..Default::default()
                },
                |ui| {
                    let colors = StudioTheme::for_theme(expected);
                    assert_eq!(ctx.theme(), expected);
                    assert_eq!(StudioTheme::for_ui(ui), colors);
                    let visuals = ui.visuals();
                    assert_eq!(visuals.panel_fill, colors.panel);
                    assert_eq!(visuals.widgets.inactive.weak_bg_fill, colors.panel_alt);
                    assert_eq!(visuals.selection.bg_fill, colors.selection);
                    assert_eq!(visuals.error_fg_color, colors.danger);
                    assert_eq!(visuals.weak_text_color(), colors.muted);
                    assert_eq!(visuals.text_color(), colors.text);
                },
            );
            output.textures_delta.clear();
        }
    }

    #[test]
    fn tray_popup_observes_newer_os_signals_without_overriding_a_pinned_theme() {
        use eframe::egui::RawInput;
        let ctx = Context::default();
        StudioTheme::apply_visuals(&ctx);
        let frame = |os| {
            let mut output = ctx.run_ui(
                RawInput {
                    system_theme: Some(os),
                    ..Default::default()
                },
                |_| {},
            );
            output.textures_delta.clear();
        };
        frame(Theme::Dark);
        let hint = Some((ctx.cumulative_frame_nr_for(ViewportId::ROOT), Theme::Light));
        assert_eq!(StudioTheme::for_overlay(&ctx, None), &StudioTheme::DARK);
        assert_eq!(StudioTheme::for_overlay(&ctx, hint), &StudioTheme::LIGHT);
        StudioThemePreference::Dark.activate(&ctx);
        assert_eq!(StudioTheme::for_overlay(&ctx, hint), &StudioTheme::DARK);
        StudioThemePreference::System.activate(&ctx);
        frame(Theme::Dark);
        assert_eq!(StudioTheme::for_overlay(&ctx, hint), &StudioTheme::DARK);
        frame(Theme::Light);
        assert_eq!(StudioTheme::for_overlay(&ctx, None), &StudioTheme::LIGHT);
        StudioThemePreference::Light.activate(&ctx);
        frame(Theme::Dark);
        frame(Theme::Light);
        frame(Theme::Dark);
        assert_eq!(StudioTheme::for_overlay(&ctx, None), &StudioTheme::LIGHT);
    }

    #[test]
    fn both_palettes_keep_normal_selected_disabled_and_status_text_legible() {
        for theme in [Theme::Light, Theme::Dark] {
            let c = StudioTheme::for_theme(theme);
            let v = c.visuals(theme);
            for surface in [c.bg, c.panel, c.panel_alt, c.hover, c.selection] {
                for ink in [
                    c.text, c.muted, c.accent, c.success, c.warning, c.danger, c.wave, c.speech,
                ] {
                    assert!(
                        contrast(ink, surface) >= 4.5,
                        "{theme:?} {ink:?} on {surface:?}"
                    );
                }
            }
            for surface in [c.bg, c.panel, c.panel_alt] {
                for ink in [v.text_color(), v.weak_text_color()] {
                    let faded = surface.lerp_to_gamma(ink, v.disabled_alpha());
                    assert!(
                        contrast(faded, surface) >= 4.5,
                        "disabled {theme:?} {ink:?}"
                    );
                }
                assert!(contrast(c.outline, surface) >= 3.0);
            }
            for widget in [
                &v.widgets.inactive,
                &v.widgets.hovered,
                &v.widgets.active,
                &v.widgets.open,
            ] {
                assert!(contrast(widget.fg_stroke.color, widget.bg_fill) >= 4.5);
                assert!(contrast(widget.fg_stroke.color, widget.weak_bg_fill) >= 4.5);
            }
            for surface in [c.bg, c.selection] {
                for ink in [
                    Color32::WHITE,
                    Color32::BLACK,
                    Color32::GRAY,
                    c.panel,
                    c.danger,
                ] {
                    assert!(contrast(c.readable_ink(ink, surface), surface) >= 4.5);
                }
            }
            assert_eq!(c.overlay_accent(Some(Color32::TRANSPARENT)), c.accent);
            assert_eq!(c.overlay_accent(Some(c.success)), c.success);
            for accent in [
                None,
                Some(Color32::from_rgb(0x22, 0x83, 0x57)),
                Some(Color32::from_rgb(0, 120, 212)),
                Some(Color32::from_gray(5)),
                Some(Color32::from_gray(250)),
                Some(Color32::BLACK),
                Some(Color32::WHITE),
                Some(c.panel),
            ] {
                let usable = c.overlay_accent(accent);
                assert!(
                    contrast(usable, c.panel_alt) >= 4.5,
                    "{theme:?} accent {accent:?} -> {usable:?} had insufficient panel_alt contrast"
                );
                assert!(
                    contrast(usable, c.bg) >= 4.5,
                    "{theme:?} accent {accent:?} -> {usable:?} had insufficient bg contrast"
                );
                let highlight = usable.lerp_to_gamma(c.text, 0.22);
                assert!(
                    contrast(c.contrast_ink(highlight), highlight) >= 4.5,
                    "{theme:?} accent {accent:?} highlight {highlight:?} had insufficient pill ink contrast"
                );
            }
        }
    }

    #[test]
    fn overlay_accent_preserves_green_and_blue_windows_accents_with_legible_contrast() {
        let windows_green = Color32::from_rgb(0x22, 0x83, 0x57);
        let windows_blue = Color32::from_rgb(0, 120, 212);
        for theme in [Theme::Dark, Theme::Light] {
            let colors = StudioTheme::for_theme(theme);

            let green = colors.overlay_accent(Some(windows_green));
            assert!(
                green.g() > green.r() && green.g() > green.b(),
                "{theme:?}: expected green hue preserved for #228357, got {green:?}"
            );
            assert!(
                contrast(green, colors.panel_alt) >= 4.5,
                "{theme:?}: green {green:?} contrast vs panel_alt was {}",
                contrast(green, colors.panel_alt)
            );
            assert!(contrast(green, colors.bg) >= 4.5);
            let green_pill = green.lerp_to_gamma(colors.text, 0.22);
            assert!(contrast(colors.contrast_ink(green_pill), green_pill) >= 4.5);

            let blue = colors.overlay_accent(Some(windows_blue));
            assert!(
                blue.b() > blue.r() && blue.b() > blue.g(),
                "{theme:?}: expected blue hue preserved for #0078d4, got {blue:?}"
            );
            assert!(contrast(blue, colors.panel_alt) >= 4.5);
        }

        // Unreadable achromatic accents still fall back to the palette accent.
        assert_eq!(
            StudioTheme::DARK.overlay_accent(Some(Color32::BLACK)),
            StudioTheme::DARK.accent
        );
        assert_eq!(
            StudioTheme::DARK.overlay_accent(Some(Color32::from_gray(5))),
            StudioTheme::DARK.accent
        );
        assert_eq!(
            StudioTheme::LIGHT.overlay_accent(Some(Color32::WHITE)),
            StudioTheme::LIGHT.accent
        );
        assert_eq!(
            StudioTheme::LIGHT.overlay_accent(Some(Color32::from_gray(250))),
            StudioTheme::LIGHT.accent
        );
    }

    #[test]
    fn level_colors_escalate_with_loudness() {
        for colors in [StudioTheme::DARK, StudioTheme::LIGHT] {
            assert_eq!(colors.level_color(-70.0), colors.muted);
            assert_eq!(colors.level_color(-30.0), colors.success);
            assert_eq!(colors.level_color(-12.0), colors.warning);
            assert_eq!(colors.level_color(-3.0), colors.danger);
        }
    }

    #[cfg(windows)]
    #[test]
    fn parses_dwm_abgr_and_argb_accent_dwords_identically() {
        // Real DWM values for #228357: AccentColor (ABGR) and ColorizationColor (ARGB).
        assert_eq!(
            windows_appearance::abgr_to_color32(0xFF57_8322),
            Color32::from_rgb(0x22, 0x83, 0x57)
        );
        assert_eq!(
            windows_appearance::argb_to_color32(0x0022_8357),
            Color32::from_rgb(0x22, 0x83, 0x57)
        );
    }
}
