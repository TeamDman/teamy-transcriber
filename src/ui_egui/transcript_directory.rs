//! Save destination for live transcript journals.

use crate::paths::AppHome;
use eyre::Context;
use eyre::Result;
use facet::Facet;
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
                std::fs::create_dir_all(&path)
                    .wrap_err_with(|| format!("creating transcript folder {}", path.display()))?;
                Ok(path)
            }
            Self::Custom(path) => {
                eyre::ensure!(
                    path.is_absolute() && path.is_dir(),
                    "custom transcript folder is unavailable: {}",
                    path.display()
                );
                Ok(path.clone())
            }
        }
    }

    /// Allocate a unique timestamped transcript journal path inside the target directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the target directory is unavailable.
    pub fn allocate_path(&self, app_home: &AppHome) -> Result<PathBuf> {
        Ok(self.ensure_available(app_home)?.join(format!(
            "transcript-{}-{}.txt",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
            uuid::Uuid::new_v4(),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_created_and_session_paths_are_distinct() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("studio-transcripts-{}", uuid::Uuid::new_v4()));
        let app_home = AppHome(root.clone());
        let first = TranscriptDirectory::Default.allocate_path(&app_home)?;
        let second = TranscriptDirectory::Default.allocate_path(&app_home)?;
        let directory = root.join("transcripts");
        assert!(directory.is_dir());
        assert_eq!(first.parent(), Some(directory.as_path()));
        assert_eq!(second.parent(), Some(directory.as_path()));
        assert_ne!(first, second);
        std::fs::remove_dir(directory)?;
        std::fs::remove_dir(root)?;
        Ok(())
    }

    #[test]
    fn missing_custom_folder_is_not_created_or_replaced_with_default() {
        let root =
            std::env::temp_dir().join(format!("studio-transcripts-{}", uuid::Uuid::new_v4()));
        let app_home = AppHome(root.clone());
        let custom = root.join("unavailable");
        let _error = TranscriptDirectory::Custom(custom.clone())
            .allocate_path(&app_home)
            .unwrap_err();
        assert!(!custom.exists());
        assert!(!root.exists());
    }
}
