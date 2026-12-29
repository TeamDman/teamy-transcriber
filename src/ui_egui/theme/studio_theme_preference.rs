use arbitrary::Arbitrary;
use eframe::egui::Context;
use eframe::egui::ThemePreference;
use facet::Facet;

/// App-local preference. System follows egui's OS input, including live changes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Facet, Arbitrary)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum StudioThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl StudioThemePreference {
    pub(crate) const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    pub(crate) fn activate(self, ctx: &Context) {
        ctx.set_theme(match self {
            Self::System => ThemePreference::System,
            Self::Light => ThemePreference::Light,
            Self::Dark => ThemePreference::Dark,
        });
        ctx.request_repaint();
    }
}
