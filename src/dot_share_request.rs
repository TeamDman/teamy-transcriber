//! An empty, expiring rendezvous marker. It can ask the local Studio UI to
//! show a prompt, but contains no text and conveys no authority to arm or send.

use crate::paths::AppHome;
use facet::Facet;
use std::fs::File;
use std::fs::{self};
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

const TTL: Duration = Duration::from_secs(30);

#[derive(Debug, Facet)]
#[repr(u8)]
pub enum ShareRequest {
    Requested,
    AlreadyPending,
    StudioHomeUnavailable,
}

fn marker(home: &AppHome) -> PathBuf {
    home.file_path("dot-share-request")
}

enum MarkerStatus {
    Missing,
    Fresh,
    StaleOrInvalid,
}

fn inspect_marker(path: &Path) -> MarkerStatus {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return MarkerStatus::Missing,
        Err(_) => return MarkerStatus::StaleOrInvalid,
    };
    if !metadata.is_file() || metadata.len() != 0 {
        return MarkerStatus::StaleOrInvalid;
    }
    let fresh = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age < TTL);
    if fresh {
        MarkerStatus::Fresh
    } else {
        MarkerStatus::StaleOrInvalid
    }
}

pub(crate) fn queue(home: &AppHome) -> eyre::Result<ShareRequest> {
    if !home.as_ref().is_dir() {
        return Ok(ShareRequest::StudioHomeUnavailable);
    }
    let path = marker(home);
    if matches!(inspect_marker(&path), MarkerStatus::StaleOrInvalid) {
        let _removed = fs::remove_file(&path);
    }
    match File::options().write(true).create_new(true).open(&path) {
        Ok(_) => Ok(ShareRequest::Requested),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(ShareRequest::AlreadyPending),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn peek(home: &AppHome) -> bool {
    let path = marker(home);
    match inspect_marker(&path) {
        MarkerStatus::Fresh => true,
        MarkerStatus::StaleOrInvalid => {
            let _removed = fs::remove_file(&path);
            false
        }
        MarkerStatus::Missing => false,
    }
}

pub(crate) fn take(home: &AppHome) -> bool {
    let path = marker(home);
    match inspect_marker(&path) {
        MarkerStatus::Fresh => fs::remove_file(&path).is_ok(),
        MarkerStatus::StaleOrInvalid => {
            let _removed = fs::remove_file(&path);
            false
        }
        MarkerStatus::Missing => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use uuid::Uuid;

    #[test]
    fn pending_request_is_bounded_empty_and_consumed_once() -> eyre::Result<()> {
        let home = AppHome(env::temp_dir().join(format!("teamy-request-{}", Uuid::new_v4())));
        assert!(matches!(queue(&home)?, ShareRequest::StudioHomeUnavailable));
        fs::create_dir(home.as_ref())?;
        assert!(matches!(queue(&home)?, ShareRequest::Requested));
        assert_eq!(fs::metadata(marker(&home))?.len(), 0);
        assert!(peek(&home));
        assert!(matches!(queue(&home)?, ShareRequest::AlreadyPending));
        assert!(take(&home));
        assert!(!take(&home));
        // A corrupted non-empty marker file does not permanently wedge future requests.
        fs::write(marker(&home), b"unexpected")?;
        assert!(!take(&home));
        assert!(matches!(queue(&home)?, ShareRequest::Requested));
        assert!(take(&home));
        fs::remove_dir(home.as_ref())?;
        Ok(())
    }
}
