//! Paired human-readable (`.plain.txt`) and machine-readable (`.detailed.ndjson`) paths.

use chrono::DateTime;
use chrono::Utc;
use eyre::Context;
use eyre::Result;
use eyre::bail;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

/// Paired file paths allocated for one Studio transcript session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StudioTranscriptPaths {
    pub plain: PathBuf,
    pub detailed: PathBuf,
}

impl StudioTranscriptPaths {
    /// Atomically allocate and create a paired `{YYYYMMDDTHHMMSSZ}.plain.txt` and
    /// `{YYYYMMDDTHHMMSSZ}.detailed.ndjson` file set inside `dir`.
    ///
    /// Uses [`File::create_new`] so existing files are never overwritten. When either
    /// sibling already exists for `started_at`, appends `-2`, `-3`, ... before the
    /// extensions until both sibling paths are atomically created together.
    ///
    /// # Errors
    ///
    /// Returns an error if either file cannot be created due to an I/O error other
    /// than a name collision.
    pub fn create_pair_in_dir(dir: &Path, started_at: DateTime<Utc>) -> Result<(Self, File, File)> {
        let base = started_at.format("%Y%m%dT%H%M%SZ").to_string();
        for attempt in 1_u32.. {
            let stem = if attempt == 1 {
                base.clone()
            } else {
                format!("{base}-{attempt}")
            };
            let paths = Self {
                plain: dir.join(format!("{stem}.plain.txt")),
                detailed: dir.join(format!("{stem}.detailed.ndjson")),
            };
            let plain_file = match File::create_new(&paths.plain) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(error).wrap_err_with(|| {
                        format!(
                            "could not create new plain transcript {}",
                            paths.plain.display()
                        )
                    });
                }
            };
            // Open `.detailed.ndjson` with append semantics (`FILE_APPEND_DATA` on Windows /
            // `O_APPEND` on Unix) so out-of-band delivery cursor appends cannot overwrite
            // utterances written concurrently by `StudioTranscriptFile`.
            match OpenOptions::new()
                .append(true)
                .create_new(true)
                .open(&paths.detailed)
            {
                Ok(detailed_file) => return Ok((paths, plain_file, detailed_file)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    drop(plain_file);
                    let _cleanup = fs::remove_file(&paths.plain);
                }
                Err(error) => {
                    drop(plain_file);
                    let _cleanup = fs::remove_file(&paths.plain);
                    return Err(error).wrap_err_with(|| {
                        format!(
                            "could not create new detailed transcript {}",
                            paths.detailed.display()
                        )
                    });
                }
            }
        }
        bail!("exhausted collision suffixes for transcript timestamp {base}");
    }
}
