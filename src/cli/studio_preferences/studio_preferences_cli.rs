use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::ui_egui::studio_settings::StudioSettings;
use crate::ui_egui::theme::StudioThemePreference;
use arbitrary::Arbitrary;
use facet::Facet;
use figue as args;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum Switch {
    On,
    Off,
    Default,
}

impl Switch {
    fn resolve(self, default: bool) -> bool {
        match self {
            Self::On => true,
            Self::Off => false,
            Self::Default => default,
        }
    }
}

#[derive(Facet, Arbitrary, Debug, PartialEq, Default)]
#[facet(rename_all = "kebab-case")]
pub struct StudioPreferencesArgs {
    /// Studio appearance (system, light, dark). System follows the OS.
    #[facet(args::named)]
    pub theme: Option<StudioThemePreference>,
    /// Minimize the Windows Studio window to the tray (on, off, default).
    #[facet(args::named)]
    #[arbitrary(default)]
    pub minimize_to_tray: Option<Switch>,
    #[cfg(feature = "dot")]
    /// Include matching IPA in shared microphone words (on, off, default). Never arms sharing.
    #[facet(args::named)]
    #[arbitrary(default)]
    pub send_phonemes: Option<Switch>,
}

/// Persisted Studio UI preferences returned by `studio-preferences`.
#[derive(Facet, Debug)]
pub struct SavedPreferences {
    pub theme: StudioThemePreference,
    pub minimize_to_tray: bool,
    #[cfg(feature = "dot")]
    pub send_phonemes: bool,
}

impl StudioPreferencesArgs {
    pub(crate) fn invoke(self, home: &AppHome) -> eyre::Result<CliOutput> {
        let write = self.theme.is_some() || self.minimize_to_tray.is_some();
        #[cfg(feature = "dot")]
        let write = write || self.send_phonemes.is_some();
        let _guard = write
            .then(|| StudioSettings::lock_home(home, true))
            .transpose()?;
        let mut saved = StudioSettings::load(home)?;
        let defaults = StudioSettings::default();
        if let Some(theme) = self.theme {
            saved.theme = theme;
        }
        if let Some(value) = self.minimize_to_tray {
            saved.minimize_to_tray = value.resolve(defaults.minimize_to_tray);
        }
        #[cfg(feature = "dot")]
        if let Some(value) = self.send_phonemes {
            saved.delivery.send_phonemes = value.resolve(defaults.delivery.send_phonemes);
        }
        if write {
            saved.save(home)?;
        }
        Ok(CliOutput::facet(
            SavedPreferences {
                theme: saved.theme,
                minimize_to_tray: saved.minimize_to_tray,
                #[cfg(feature = "dot")]
                send_phonemes: saved.delivery.send_phonemes,
            },
            None,
        ))
    }
}

#[test]
fn preferences_preserve_private_settings_and_refuse_live_writes() -> eyre::Result<()> {
    let home = AppHome(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()));
    let before = StudioSettings {
        private: true,
        mic_label: "Fixture".into(),
        ..Default::default()
    };
    before.save(&home)?;
    let change = || StudioPreferencesArgs {
        theme: Some(StudioThemePreference::Dark),
        minimize_to_tray: Some(Switch::Off),
        #[cfg(feature = "dot")]
        send_phonemes: Some(Switch::On),
    };
    let guard = StudioSettings::lock_home(&home, false)?;
    let _err = change().invoke(&home).unwrap_err();
    assert_eq!(StudioSettings::load(&home)?, before);
    drop(guard);
    change().invoke(&home)?;
    let saved = StudioSettings::load(&home)?;
    assert_eq!(saved.theme, StudioThemePreference::Dark);
    assert!(!saved.minimize_to_tray && saved.private);
    assert_eq!(saved.delivery.send_phonemes, cfg!(feature = "dot"));
    StudioPreferencesArgs {
        theme: Some(StudioThemePreference::System),
        minimize_to_tray: Some(Switch::Default),
        #[cfg(feature = "dot")]
        send_phonemes: Some(Switch::Default),
    }
    .invoke(&home)?;
    assert_eq!(StudioSettings::load(&home)?, before);
    std::fs::remove_dir_all(home.0)?;
    Ok(())
}
