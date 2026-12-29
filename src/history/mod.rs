//! A shallow index over one configured folder. Only bounded journal tails are
//! inspected for lifecycle status. Listing returns metadata, never speech.
//! Selectors and stored links cannot supply arbitrary paths.
mod entry;
mod preview;
#[cfg(test)]
mod tests;
mod transcript_folder;

pub(crate) use entry::Entry;
use eyre::Result;
use eyre::ensure;
pub(crate) use preview::Preview;
use std::fs;
use std::fs::File;
use std::io::Read;
use std::path::Path;
pub(crate) use transcript_folder::TranscriptFolder;

fn regular(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Avoid following junctions, symbolic links and other reparse points.
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_file()
}

/// Revalidate a direct sibling immediately before reading or opening it.
pub(crate) fn checked(root: &Path, path: &Path) -> Result<()> {
    ensure!(
        path.parent() == Some(root) && regular(path),
        "Missing or unsafe transcript file"
    );
    ensure!(
        path.canonicalize()?.parent() == Some(root.canonicalize()?.as_path()),
        "Transcript left its folder"
    );
    Ok(())
}

fn read(root: &Path, path: &Path, max: u64) -> Result<(String, bool)> {
    checked(root, path)?;
    let mut buf = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut buf)?;
    let cut = buf.len() as u64 > max;
    if cut {
        buf.pop();
    }
    Ok((
        String::from_utf8_lossy(&buf)
            .trim_start_matches('\u{feff}')
            .to_owned(),
        cut,
    ))
}
