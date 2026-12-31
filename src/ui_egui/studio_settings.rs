//! Persisted studio privacy and model-cooldown preferences.

use super::session::DEFAULT_MODEL_IDLE_UNLOAD_MINUTES;
use super::session::SessionSettings;
use super::theme::StudioThemePreference;
use super::transcript_directory::TranscriptDirectory;
use crate::paths::AppHome;
use crate::transcript_batcher::DeliveryOptions;
use eyre::Context;
use eyre::Result;
use eyre::eyre;
use facet::Facet;
use facet_json::RawJson;
use std::fs;
use std::io::ErrorKind;
use uuid::Uuid;

const SETTINGS_FILE: &str = "studio-settings.json";
const CURRENT_SCHEMA_VERSION: u32 = 4;
pub(crate) const DEFAULT_MINIMIZE_TO_TRAY: bool = true;

#[derive(Facet)]
struct VersionHeader {
    #[facet(default = RawJson::new("0"))]
    schema_version: RawJson<'static>,
}

#[derive(Facet)]
#[facet(deny_unknown_fields)]
struct StudioSettingsV1 {
    schema_version: u32,
    listen_only_in_overlay: bool,
    model_idle_unload_minutes: u32,
}

#[derive(Facet)]
struct StudioSettingsV2 {
    #[facet(default)]
    delivery: DeliveryOptions,
    schema_version: u32,
    listen_only_in_overlay: bool,
    model_idle_unload_minutes: u32,
    keep_transcripts: bool,
    transcript_directory: TranscriptDirectory,
    #[facet(default)]
    private: bool,
    #[facet(default)]
    mic_label: String,
    #[facet(default)]
    system_label: String,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "persisted v4 settings schema stores independent user toggles"
)]
#[derive(Facet)]
struct StudioSettingsV4 {
    // Additive v4 field. Earlier writers ignored unknown fields.
    #[facet(default)]
    theme: StudioThemePreference,
    minimize_to_tray: bool,
    schema_version: u32,
    #[facet(default)]
    delivery: DeliveryOptions,
    listen_only_in_overlay: bool,
    model_idle_unload_minutes: u32,
    keep_transcripts: bool,
    transcript_directory: TranscriptDirectory,
    #[facet(default)]
    private: bool,
    #[facet(default)]
    mic_label: String,
    #[facet(default)]
    system_label: String,
}

/// Studio preferences that survive a restart.
#[expect(
    clippy::struct_excessive_bools,
    reason = "Studio preferences store independent user toggles"
)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StudioSettings {
    pub theme: StudioThemePreference,
    pub minimize_to_tray: bool,
    pub delivery: DeliveryOptions,
    pub listen_only_in_overlay: bool,
    pub model_idle_unload_minutes: u32,
    pub keep_transcripts: bool,
    pub private: bool,
    pub mic_label: String,
    pub system_label: String,
    pub transcript_directory: TranscriptDirectory,
}

impl Default for StudioSettings {
    fn default() -> Self {
        Self {
            theme: StudioThemePreference::default(),
            minimize_to_tray: DEFAULT_MINIMIZE_TO_TRAY,
            delivery: DeliveryOptions::default(),
            listen_only_in_overlay: false,
            model_idle_unload_minutes: DEFAULT_MODEL_IDLE_UNLOAD_MINUTES,
            keep_transcripts: false,
            private: false,
            mic_label: String::new(),
            system_label: String::new(),
            transcript_directory: TranscriptDirectory::default(),
        }
    }
}

impl StudioSettings {
    // Hold a shared lock for the entire window lifetime, including the final save.
    // A headless write must never race Studio's debounced settings snapshot.
    pub(crate) fn lock_home(home: &AppHome, exclusive: bool) -> Result<fs::File> {
        home.ensure_dir()?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(home.file_path("studio-settings.lock"))?;
        if exclusive {
            file.try_lock().wrap_err(
                "Studio is in use. Change preferences in the window or close Studio first.",
            )?;
        } else {
            file.try_lock_shared()
                .wrap_err("Studio preferences are being updated. Try again.")?;
        }
        Ok(file)
    }

    /// Read `AppHome/studio-settings.json`, falling back to defaults when absent.
    ///
    /// # Errors
    ///
    /// Returns an error when the file exists but cannot be read or decoded.
    pub fn load(app_home: &AppHome) -> Result<Self> {
        let path = app_home.file_path(SETTINGS_FILE);
        match fs::read(&path) {
            Ok(bytes) => Self::decode(&bytes)
                .wrap_err_with(|| format!("invalid studio settings at {}", path.display())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).wrap_err_with(|| format!("reading {}", path.display())),
        }
    }

    /// Save settings atomically to `AppHome/studio-settings.json`.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings directory or file cannot be written.
    pub fn save(&self, app_home: &AppHome) -> Result<()> {
        let encoded = self.encode()?;
        app_home.ensure_dir()?;
        let temporary = app_home.file_path(&format!(".studio-settings-{}.tmp", Uuid::new_v4()));
        let result: Result<()> = (|| {
            fs::write(&temporary, encoded)?;
            fs::rename(&temporary, app_home.file_path(SETTINGS_FILE))?;
            Ok(())
        })();
        if result.is_err() {
            let _cleanup = fs::remove_file(&temporary);
        }
        result.wrap_err("saving studio settings")
    }

    /// Apply persisted values to live session settings.
    pub fn apply_to(&self, settings: &mut SessionSettings) {
        settings.theme = self.theme;
        settings.minimize_to_tray = self.minimize_to_tray;
        settings.delivery = self.delivery;
        settings.listen_only_in_overlay = self.listen_only_in_overlay;
        settings.model_idle_unload_minutes = self.model_idle_unload_minutes;
        settings.keep_transcripts = self.keep_transcripts;
        settings.private = self.private;
        settings.mic_label.clone_from(&self.mic_label);
        settings.system_label.clone_from(&self.system_label);
        settings
            .transcript_directory
            .clone_from(&self.transcript_directory);
    }

    /// Capture the persisted subset of live session settings.
    #[must_use]
    pub fn from_session(settings: &SessionSettings) -> Self {
        Self {
            theme: settings.theme,
            minimize_to_tray: settings.minimize_to_tray,
            delivery: settings.delivery.normalized(),
            listen_only_in_overlay: settings.listen_only_in_overlay,
            model_idle_unload_minutes: settings.model_idle_unload_minutes,
            keep_transcripts: settings.keep_transcripts,
            private: settings.private,
            mic_label: settings.mic_label.clone(),
            system_label: settings.system_label.clone(),
            transcript_directory: settings.transcript_directory.clone(),
        }
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let header: VersionHeader = facet_json::from_slice(bytes)?;
        let version = header
            .schema_version
            .as_str()
            .trim()
            .parse::<u32>()
            .wrap_err("studio settings schema_version must be an unsigned JSON integer")?;
        match version {
            1 => {
                let parsed: StudioSettingsV1 = facet_json::from_slice(bytes)?;
                Ok(Self {
                    listen_only_in_overlay: parsed.listen_only_in_overlay,
                    model_idle_unload_minutes: parsed.model_idle_unload_minutes,
                    ..Self::default()
                })
            }
            2 | 3 => {
                let parsed: StudioSettingsV2 = facet_json::from_slice(bytes)?;
                Ok(Self {
                    theme: StudioThemePreference::default(),
                    minimize_to_tray: DEFAULT_MINIMIZE_TO_TRAY,
                    listen_only_in_overlay: parsed.listen_only_in_overlay,
                    model_idle_unload_minutes: parsed.model_idle_unload_minutes,
                    delivery: parsed.delivery.normalized(),
                    keep_transcripts: parsed.keep_transcripts,
                    private: parsed.private,
                    mic_label: parsed.mic_label,
                    system_label: parsed.system_label,
                    transcript_directory: parsed.transcript_directory,
                })
            }
            CURRENT_SCHEMA_VERSION => {
                let parsed: StudioSettingsV4 = facet_json::from_slice(bytes)?;
                Ok(Self {
                    theme: parsed.theme,
                    minimize_to_tray: parsed.minimize_to_tray,
                    listen_only_in_overlay: parsed.listen_only_in_overlay,
                    model_idle_unload_minutes: parsed.model_idle_unload_minutes,
                    delivery: parsed.delivery.normalized(),
                    keep_transcripts: parsed.keep_transcripts,
                    private: parsed.private,
                    mic_label: parsed.mic_label,
                    system_label: parsed.system_label,
                    transcript_directory: parsed.transcript_directory,
                })
            }
            _ => Err(eyre!(
                "unsupported studio settings schema_version {version}"
            )),
        }
    }

    fn encode(&self) -> Result<String> {
        Ok(facet_json::to_string_pretty(&StudioSettingsV4 {
            theme: self.theme,
            minimize_to_tray: self.minimize_to_tray,
            schema_version: CURRENT_SCHEMA_VERSION,
            delivery: self.delivery.normalized(),
            listen_only_in_overlay: self.listen_only_in_overlay,
            model_idle_unload_minutes: self.model_idle_unload_minutes,
            keep_transcripts: self.keep_transcripts,
            private: self.private,
            mic_label: self.mic_label.clone(),
            system_label: self.system_label.clone(),
            transcript_directory: self.transcript_directory.clone(),
        })?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::TranscriptTextMode;
    use std::env;

    #[test]
    fn round_trips_privacy_and_cooldown_preferences() -> Result<()> {
        let root = env::temp_dir().join(format!("studio-settings-{}", Uuid::new_v4()));
        let app_home = AppHome(root.clone());
        assert_eq!(StudioSettings::load(&app_home)?, StudioSettings::default());

        let expected = StudioSettings {
            theme: StudioThemePreference::Light,
            minimize_to_tray: false,
            delivery: DeliveryOptions {
                text_mode: TranscriptTextMode::IpaOnly,
                continuous: true,
                paste_on_close: false,
                quiet_secs: 7,
                ..DeliveryOptions::default()
            },
            listen_only_in_overlay: true,
            model_idle_unload_minutes: 30,
            keep_transcripts: true,
            private: true,
            mic_label: "Me".into(),
            system_label: "Them".into(),
            transcript_directory: TranscriptDirectory::Custom(root.clone()),
        };
        expected.save(&app_home)?;
        assert_eq!(StudioSettings::load(&app_home)?, expected);

        let mut session = SessionSettings::default();
        expected.apply_to(&mut session);
        assert!(session.listen_only_in_overlay);
        assert_eq!(session.model_idle_unload_minutes, 30);
        assert_eq!(StudioSettings::from_session(&session), expected);

        let _cleanup = fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn migrates_v1_and_v2_without_enabling_transcript_capture() -> Result<()> {
        let v1 = StudioSettings::decode(
            br#"{"schema_version":1,"listen_only_in_overlay":true,"model_idle_unload_minutes":15}"#,
        )?;
        assert!(v1.listen_only_in_overlay);
        assert_eq!(v1.model_idle_unload_minutes, 15);
        assert!(!v1.keep_transcripts);
        assert_eq!(v1.transcript_directory, TranscriptDirectory::Default);

        let v2 = StudioSettings::decode(
            br#"{"schema_version":2,"listen_only_in_overlay":false,"model_idle_unload_minutes":10,"keep_transcripts":true,"transcript_directory":"Default","private":true,"mic_label":"Speaker A"}"#,
        )?;
        assert!(v2.keep_transcripts);
        assert!(v2.private);
        assert_eq!(v2.mic_label, "Speaker A");
        let v3 = StudioSettings::decode(
            br#"{"schema_version":3,"delivery":{"continuous":true,"paste_on_close":false,"quiet_secs":7,"maximum_secs":10,"minimum_gap_secs":3},"listen_only_in_overlay":false,"model_idle_unload_minutes":10,"keep_transcripts":true,"transcript_directory":"Default","private":true}"#,
        )?;
        assert!(v3.private && v3.delivery.continuous && !v3.delivery.paste_on_close);
        for migrated in [v1, v2, v3] {
            assert_eq!(migrated.theme, StudioThemePreference::System);
            assert!(
                migrated.minimize_to_tray
                    && migrated.delivery.text_mode == TranscriptTextMode::Words
            );
        }
        Ok(())
    }

    #[test]
    fn v4_migrates_legacy_send_phonemes_and_persists_text_mode() -> Result<()> {
        let legacy_true = StudioSettings::decode(
            br#"{"schema_version":4,"minimize_to_tray":true,"delivery":{"send_phonemes":true,"paste_on_close":true,"continuous":false,"quiet_secs":5,"maximum_secs":20,"minimum_gap_secs":3},"listen_only_in_overlay":false,"model_idle_unload_minutes":15,"keep_transcripts":false,"transcript_directory":"Default","private":false}"#,
        )?;
        assert_eq!(
            legacy_true.delivery.text_mode,
            TranscriptTextMode::WordsAndIpa
        );

        let legacy_false = StudioSettings::decode(
            br#"{"schema_version":4,"minimize_to_tray":true,"delivery":{"send_phonemes":false,"paste_on_close":true,"continuous":false,"quiet_secs":5,"maximum_secs":20,"minimum_gap_secs":3},"listen_only_in_overlay":false,"model_idle_unload_minutes":15,"keep_transcripts":false,"transcript_directory":"Default","private":false}"#,
        )?;
        assert_eq!(legacy_false.delivery.text_mode, TranscriptTextMode::Words);

        let ipa_only = StudioSettings::decode(
            br#"{"schema_version":4,"minimize_to_tray":true,"delivery":{"text_mode":"ipa-only","paste_on_close":true,"continuous":false,"quiet_secs":5,"maximum_secs":20,"minimum_gap_secs":3},"listen_only_in_overlay":false,"model_idle_unload_minutes":15,"keep_transcripts":false,"transcript_directory":"Default","private":false}"#,
        )?;
        assert_eq!(ipa_only.delivery.text_mode, TranscriptTextMode::IpaOnly);
        assert_eq!(
            StudioSettings::decode(ipa_only.encode()?.as_bytes())?,
            ipa_only
        );

        let invalid = StudioSettings::decode(
            br#"{"schema_version":4,"minimize_to_tray":true,"delivery":{"text_mode":"invalid","paste_on_close":true,"continuous":false,"quiet_secs":5,"maximum_secs":20,"minimum_gap_secs":3},"listen_only_in_overlay":false,"model_idle_unload_minutes":15,"keep_transcripts":false,"transcript_directory":"Default","private":false}"#,
        );
        let _err = invalid.unwrap_err();
        Ok(())
    }

    #[test]
    fn v4_without_a_theme_follows_system_and_preserves_existing_choices() -> Result<()> {
        let original = r#"{"schema_version":4,"minimize_to_tray":false,"listen_only_in_overlay":true,"model_idle_unload_minutes":9,"keep_transcripts":false,"transcript_directory":"Default","private":true}"#;
        let saved = StudioSettings::decode(original.as_bytes())?;
        assert_eq!(saved.theme, StudioThemePreference::System);
        assert!(saved.private && saved.listen_only_in_overlay && !saved.minimize_to_tray);
        assert_eq!(StudioSettings::decode(saved.encode()?.as_bytes())?, saved);
        let unknown = original.replacen('{', r#"{"theme":"unknown","#, 1);
        let _rejection = StudioSettings::decode(unknown.as_bytes()).unwrap_err();
        Ok(())
    }

    #[test]
    fn rejects_unknown_schema_versions() {
        let error = StudioSettings::decode(
            br#"{"schema_version":99,"listen_only_in_overlay":true,"model_idle_unload_minutes":15}"#,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unsupported studio settings schema_version 99")
        );
    }
}
