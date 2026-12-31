use super::checked_directory;
use crate::paths::AppHome;
use eyre::Result;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Library {
    Regular,
    Private,
}

impl Library {
    pub(super) fn home(self, app: &AppHome) -> Result<PathBuf> {
        let mut root = app.to_path_buf();
        if root.try_exists()? {
            checked_directory(&root)?;
        }
        if self == Self::Private {
            root.push("private");
            if root.try_exists()? {
                checked_directory(&root)?;
            }
        }
        Ok(root)
    }
}
