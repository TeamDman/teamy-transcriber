//! Save destination for paired live transcript journals.

use crate::live_microphone::StudioTranscriptPaths;
use crate::paths::AppHome;
use chrono::DateTime;
use chrono::Utc;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use std::fs;
use std::fs::File;
use std::path::PathBuf;

/// A default location or a selected folder, with no custom-without-path mode.
#[derive(Clone, Debug, Default, Eq, Facet, PartialEq)]
#[repr(u8)]
pub enum TranscriptDirectory {
    #[default]
    Default,
    Custom(PathBuf),
}

impl TranscriptDirectory {
    /// Ensure the configured transcript directory exists and is usable.
    ///
    /// # Errors
    ///
    /// Returns an error if the default folder cannot be created or if a custom
    /// directory is not an existing absolute path.
    pub fn ensure_available(&self, app_home: &AppHome) -> Result<PathBuf> {
        match self {
            Self::Default => {
                let path = app_home.file_path("transcripts");
                fs::create_dir_all(&path)
                    .wrap_err_with(|| format!("creating transcript folder {}", path.display()))?;
                Ok(path)
            }
            Self::Custom(path) => {
                ensure!(
                    path.is_absolute() && path.is_dir(),
                    "custom transcript folder is unavailable: {}",
                    path.display()
                );
                Ok(path.clone())
            }
        }
    }

    /// Atomically create a paired `{YYYYMMDDTHHMMSSZ}.plain.txt` and
    /// `{YYYYMMDDTHHMMSSZ}.detailed.ndjson` file set inside the target directory
    /// for `started_at`.
    ///
    /// Uses [`File::create_new`] so existing files are never overwritten,
    /// appending `-2`, `-3`, ... on same-second collisions.
    ///
    /// # Errors
    ///
    /// Returns an error if the target directory is unavailable or files cannot be created.
    pub fn create_pair_at(
        &self,
        app_home: &AppHome,
        started_at: DateTime<Utc>,
    ) -> Result<(StudioTranscriptPaths, File, File)> {
        let dir = self.ensure_available(app_home)?;
        StudioTranscriptPaths::create_pair_in_dir(&dir, started_at)
    }

    /// Atomically create a paired transcript file set for the current UTC timestamp.
    ///
    /// # Errors
    ///
    /// Returns an error if the target directory is unavailable or files cannot be created.
    pub fn create_pair(&self, app_home: &AppHome) -> Result<(StudioTranscriptPaths, File, File)> {
        self.create_pair_at(app_home, Utc::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use uuid::Uuid;

    #[test]
    fn default_is_created_and_same_second_pairs_get_clean_collision_suffixes() -> Result<()> {
        let root = env::temp_dir().join(format!("studio-transcripts-{}", Uuid::new_v4()));
        let app_home = AppHome(root.clone());
        let ts: DateTime<Utc> = "2026-12-23T07:10:00Z".parse()?;

        let (first, plain1, detailed1) =
            TranscriptDirectory::Default.create_pair_at(&app_home, ts)?;
        drop((plain1, detailed1));
        let (second, plain2, detailed2) =
            TranscriptDirectory::Default.create_pair_at(&app_home, ts)?;
        drop((plain2, detailed2));

        let directory = root.join("transcripts");
        assert!(directory.is_dir());
        assert_eq!(first.plain, directory.join("20261223T071000Z.plain.txt"));
        assert_eq!(
            first.detailed,
            directory.join("20261223T071000Z.detailed.ndjson")
        );
        assert_eq!(second.plain, directory.join("20261223T071000Z-2.plain.txt"));
        assert_eq!(
            second.detailed,
            directory.join("20261223T071000Z-2.detailed.ndjson")
        );

        // Pre-creating only one sibling (-3.detailed.ndjson) must skip -3 cleanly
        // without overwriting it or leaving a stray -3.plain.txt behind.
        let orphan_detailed = directory.join("20261223T071000Z-3.detailed.ndjson");
        fs::write(&orphan_detailed, "keep me\n")?;
        let (third, plain3, detailed3) =
            TranscriptDirectory::Default.create_pair_at(&app_home, ts)?;
        drop((plain3, detailed3));
        assert_eq!(third.plain, directory.join("20261223T071000Z-4.plain.txt"));
        assert_eq!(
            third.detailed,
            directory.join("20261223T071000Z-4.detailed.ndjson")
        );
        assert!(!directory.join("20261223T071000Z-3.plain.txt").exists());
        assert_eq!(fs::read_to_string(&orphan_detailed)?, "keep me\n");

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn missing_custom_folder_is_not_created_or_replaced_with_default() {
        let root = env::temp_dir().join(format!("studio-transcripts-{}", Uuid::new_v4()));
        let app_home = AppHome(root.clone());
        let custom = root.join("unavailable");
        let _error = TranscriptDirectory::Custom(custom.clone())
            .create_pair(&app_home)
            .unwrap_err();
        assert!(!custom.exists());
        assert!(!root.exists());
    }
}
