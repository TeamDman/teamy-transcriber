//! A Cloud Files placeholder describes this item. A name surrogate
//! redirects access elsewhere. Never infer which one from attribute 0x400.
use eyre::Result;
use std::fs::Metadata;
use std::path::Path;

#[cfg(windows)]
mod windows_tags;

/// Call with the result of `symlink_metadata`, never the resolved target.
/// The caller still checks type, link count, identity and folder boundaries.
pub(crate) fn direct(path: &Path, meta: &Metadata) -> Result<bool> {
    if meta.file_type().is_symlink() {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        windows_tags::direct(path, meta)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(true)
    }
}
