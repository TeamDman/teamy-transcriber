//! Preflight and no-clobber publication for batch sidecars.

use eyre::Context;
use eyre::Result;
use eyre::ensure;
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use teamy_cancellation::CancellationScope;

pub(super) struct BatchFile {
    pub(super) source: PathBuf,
    pub(super) output: PathBuf,
}

pub(super) fn canonical_source(source: &str) -> Result<PathBuf> {
    let path = Path::new(source).canonicalize().wrap_err_with(|| {
        format!("source file is unavailable: {source}; no recording was created for this file")
    })?;
    ensure!(
        path.is_file(),
        "source must be a file: {source}; no recording was created"
    );
    Ok(path)
}

#[cfg(windows)]
fn path_key(path: &Path) -> String {
    // Refuse case collisions on case-insensitive volumes before inference.
    path.to_string_lossy().to_lowercase()
}

#[cfg(not(windows))]
fn path_key(path: &Path) -> PathBuf {
    path.to_path_buf()
}

pub(super) fn plan(sources: &[String]) -> Result<Vec<BatchFile>> {
    let mut destinations = HashSet::new();
    sources
        .iter()
        .map(|source| {
            let input = canonical_source(source)?;
            // The sidecar belongs beside the input *as named by the caller*. The
            // canonical input is used for recovery even if that was a symlink.
            let requested = Path::new(source);
            let parent = canonical_parent(requested)?;
            let mut name = requested
                .file_name()
                .ok_or_else(|| eyre::eyre!("source has no filename: {source}"))?
                .to_os_string();
            name.push(".transcript.txt");
            let output = parent.join(name);
            ensure!(
                destinations.insert(path_key(&output)),
                "multiple inputs would write the same transcript: {}",
                output.display()
            );
            match fs::symlink_metadata(&output) {
                Ok(_) => {
                    eyre::bail!(
                        "transcript already exists; no files were processed: {}",
                        output.display()
                    );
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).wrap_err_with(|| {
                        format!("checking transcript path {}", output.display())
                    });
                }
            }
            Ok(BatchFile {
                source: input,
                output,
            })
        })
        .collect()
}

pub(super) fn canonical_parent(path: &Path) -> Result<PathBuf> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()
        .wrap_err("output parent directory is unavailable")
}

pub(super) fn publish_new(
    output: &Path,
    text: &str,
    cancellation: &CancellationScope,
) -> Result<()> {
    let parent = output
        .parent()
        .ok_or_else(|| eyre::eyre!("missing output parent directory"))?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".teamy-transcript-")
        .tempfile_in(parent)
        .wrap_err("creating temporary transcript beside its destination")?;
    temporary
        .write_all(text.as_bytes())
        .wrap_err("writing transcript")?;
    temporary
        .as_file()
        .sync_all()
        .wrap_err("syncing transcript")?;
    cancellation.bail_if_cancelled()?;
    temporary
        .persist_noclobber(output)
        .map_err(|error| error.error)
        .wrap_err_with(|| {
            format!(
                "publishing transcript without overwriting {}",
                output.display()
            )
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use teamy_cancellation::CancellationToken;

    #[test]
    fn names_batch_sidecars_without_dropping_the_media_extension() -> Result<()> {
        let root = tempfile::tempdir()?;
        let a = root.path().join("spoken clip.wav");
        let b = root.path().join("spoken clip.mp4");
        fs::write(&a, b"audio")?;
        fs::write(&b, b"video")?;
        let inputs = [a.display().to_string(), b.display().to_string()];
        let jobs = plan(&inputs)?;
        assert_eq!(
            jobs[0].output.file_name().unwrap(),
            "spoken clip.wav.transcript.txt"
        );
        assert_eq!(
            jobs[1].output.file_name().unwrap(),
            "spoken clip.mp4.transcript.txt"
        );
        assert_eq!(jobs[0].source, a.canonicalize()?);
        assert!(plan(&[inputs[0].clone(), inputs[0].clone()]).is_err());
        Ok(())
    }

    #[test]
    fn output_that_appears_after_preflight_is_preserved() -> Result<()> {
        let root = tempfile::tempdir()?;
        let destination = root.path().join("clip.wav.transcript.txt");
        fs::write(&destination, b"other application")?;
        CancellationToken::new().with_scope(|scope| -> Result<()> {
            let failure = publish_new(&destination, "new transcript", &scope).unwrap_err();
            assert!(failure.to_string().contains("without overwriting"));
            assert_eq!(fs::read(&destination)?, b"other application");
            assert_eq!(fs::read_dir(root.path())?.count(), 1);
            Ok(())
        })
    }

    #[test]
    fn cancelled_output_is_not_published() -> Result<()> {
        let root = tempfile::tempdir()?;
        let destination = root.path().join("clip.wav.transcript.txt");
        CancellationToken::new().with_scope(|scope| -> Result<()> {
            scope.request_cancel("fixture cancellation");
            assert!(publish_new(&destination, "unfinished transcript", &scope).is_err());
            assert!(!destination.exists());
            assert_eq!(fs::read_dir(root.path())?.count(), 0);
            Ok(())
        })
    }
}
