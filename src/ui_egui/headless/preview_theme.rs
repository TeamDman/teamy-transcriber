use crate::ui_egui::theme::StudioThemePreference;
use arbitrary::Arbitrary;
use eframe::egui::Theme;
use facet::Facet;

/// Deterministic virtual OS input. Forced modes run against the opposite OS
/// preference so an accidental fallback to System is visible in screenshots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Facet, Arbitrary)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum PreviewTheme {
    Light,
    Dark,
    SystemLight,
    #[default]
    SystemDark,
}

impl PreviewTheme {
    pub(super) const fn preference(self) -> StudioThemePreference {
        match self {
            Self::Light => StudioThemePreference::Light,
            Self::Dark => StudioThemePreference::Dark,
            Self::SystemLight | Self::SystemDark => StudioThemePreference::System,
        }
    }

    pub(super) const fn system(self) -> Theme {
        match self {
            Self::Light | Self::SystemDark => Theme::Dark,
            Self::Dark | Self::SystemLight => Theme::Light,
        }
    }

    pub(super) const fn expected(self) -> Theme {
        match self {
            Self::Light | Self::SystemLight => Theme::Light,
            Self::Dark | Self::SystemDark => Theme::Dark,
        }
    }
}
