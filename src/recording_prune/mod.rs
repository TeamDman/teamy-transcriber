//! A dry run is read-only. A matching preview can only move complete
//! recording folders to a separate, same-library quarantine, never delete.
mod candidate;
mod library;
mod preview_item;
pub(crate) use preview_item::PreviewItem;
mod prune_report;
mod prune_request;

use crate::domain::RecordingId;
use crate::paths::AppHome;
use crate::storage::recording_access;
use candidate::Candidate;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
pub(crate) use library::Library;
pub(crate) use prune_report::PruneReport;
pub(crate) use prune_request::PruneRequest;
use sha2::Digest;
use sha2::Sha256;
use std::collections::BTreeSet;
use std::fs;
use std::fs::File;
use std::io::BufWriter;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use uuid::Uuid;

fn plain(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}

/// Shared with explicit retry. Never decode a linked file or a manifest path.
pub(crate) fn checked_file(path: &Path, limit: u64) -> Result<File> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        plain(&meta) && meta.is_file() && meta.len() <= limit,
        "not an owned file within the size limit"
    );
    let file = File::open(path)?;
    ensure!(
        candidate::one_link(&file)? && file.metadata()?.len() <= limit,
        "linked or oversized recording"
    );
    Ok(file)
}

pub(crate) fn checked_directory(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && plain(&meta),
        "refusing redirected recording storage"
    );
    Ok(())
}

fn ensure_directory(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        fs::create_dir(path)?;
    }
    checked_directory(path)
}

#[cfg(windows)]
pub(crate) fn playback_lease(wav: &Path) -> Result<Option<File>> {
    let Some(source) = wav.parent().filter(|p| p.ends_with("source")) else {
        return Ok(None);
    };
    let Some(dir) = source.parent() else {
        return Ok(None);
    };
    let journal = dir.join("events.ndjson");
    if !journal.try_exists()? {
        return Ok(None);
    }
    // The directory pin denies a move, without a mandatory Windows byte
    // range lock that would prevent transcript edits during playback.
    Ok(Some(recording_access::pin(dir)?))
}

// Bind undo to the exact bytes originally quarantined. Write and sync
// before the first rename so a partial batch is still recoverable.
fn write_receipts(path: &Path, captures: &[Candidate]) -> Result<()> {
    let mut out = BufWriter::new(File::create_new(path.join("receipts.v1"))?);
    for item in captures {
        out.write_all(&item.receipt())?;
    }
    out.flush()?;
    out.get_ref().sync_all()?;
    Ok(())
}

fn read_receipts(path: &Path) -> Result<BTreeSet<[u8; 32]>> {
    let file = candidate::owned_file(&path.join("receipts.v1"), &mut Sha256::new())?;
    let mut bytes = Vec::new();
    file.take(64 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        !bytes.is_empty() && bytes.len().is_multiple_of(32),
        "bad quarantine receipt"
    );
    Ok(bytes.as_chunks::<32>().0.iter().copied().collect())
}

// A cancelled or interrupted run is discoverable after restart without
// keeping an additional copy of any recording names or transcript text.
fn available_batches(root: &Path) -> Result<Vec<String>> {
    let mut batches = Vec::new();
    if !root.try_exists()? {
        return Ok(batches);
    }
    checked_directory(root)?;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let folder = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !Uuid::parse_str(&name).is_ok_and(|id| id.to_string() == name)
            || checked_directory(&folder).is_err()
        {
            continue;
        }
        if folder.join("receipts.v1").is_file()
            && fs::read_dir(&folder)?.flatten().any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|id| RecordingId::parse(id).is_ok())
            })
        {
            batches.push(name);
        }
    }
    batches.sort_unstable();
    Ok(batches)
}

fn missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

fn move_one(
    library: &Path,
    from: &Path,
    to: &Path,
    candidate: &Candidate,
    below_ms: u32,
) -> Result<bool> {
    let name = candidate.id.to_string();
    let source = from.join(&name);
    let destination = to.join(&name);
    for path in [library, from, to] {
        checked_directory(path)?;
    }
    let matches = |dir: &Path| {
        Candidate::inspect(library, dir, candidate.id, below_ms)
            .is_ok_and(|current| current == *candidate)
    };
    // Hold the reservation across the final source check, rename,
    // destination check and any rollback. No app writer can enter the gap.
    let Ok(_reservation) = recording_access::reserve_move(&source) else {
        return Ok(false);
    };
    if !missing(&destination) || !matches(&source) {
        return Ok(false);
    }
    // Older clients may still lock the journal. Fail closed on a busy file, and
    // check the complete capture again at the destination before reporting success.
    let Ok(lease) = File::open(source.join("events.ndjson")) else {
        return Ok(false);
    };
    if lease.try_lock().is_err() {
        return Ok(false);
    }
    // On Windows our own open descendant would also block the rename.
    #[cfg(windows)]
    drop(lease);
    if fs::rename(&source, &destination).is_err() {
        return Ok(false);
    }
    #[cfg(not(windows))]
    drop(lease);
    if matches(&destination) {
        return Ok(true);
    }
    ensure!(
        missing(&source) && fs::rename(&destination, &source).is_ok(),
        "capture {} changed during move; recover from {}",
        candidate.id,
        destination.display()
    );
    Ok(false)
}

fn collect_candidates(
    library: &Path,
    from: &Path,
    receipts: Option<&BTreeSet<[u8; 32]>>,
    report: &mut PruneReport,
    cancel: &impl Fn() -> bool,
    progress: &mut impl FnMut(usize),
) -> Result<Vec<Candidate>> {
    let below_ms = report.below_ms.unwrap_or(60_000);
    let mut candidates = Vec::new();
    for item in fs::read_dir(from)? {
        if cancel() {
            report.cancelled = true;
            return Ok(Vec::new());
        }
        let item = item?;
        let name = item.file_name();
        let Some(id) = name.to_str().and_then(|name| RecordingId::parse(name).ok()) else {
            continue;
        };
        if name != std::ffi::OsStr::new(&id.to_string()) {
            continue;
        }
        report.inspected += 1;
        if report.inspected.is_multiple_of(64) {
            progress(report.inspected);
        }
        match Candidate::inspect(library, &item.path(), id, below_ms) {
            Ok(candidate) => {
                if receipts.is_some_and(|set| !set.contains(&candidate.receipt())) {
                    report.protected += 1;
                    continue;
                }
                if candidate.non_silent {
                    report.non_silent += 1;
                    if !report.include_untranscribed {
                        report.protected += 1;
                        continue;
                    }
                }
                report.eligible_bytes += candidate.size;
                candidates.push(candidate);
            }
            Err(_) => report.protected += 1,
        }
    }
    progress(report.inspected);
    report.eligible = candidates.len();
    candidates.sort_unstable_by_key(|candidate| candidate.id);

    Ok(candidates)
}

fn selection_id(
    root: &Path,
    report: &PruneReport,
    below_ms: u32,
    candidates: &[Candidate],
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"teamy-prune-v1");
    digest.update(root.as_os_str().as_encoded_bytes());
    digest.update([
        u8::from(report.include_untranscribed),
        u8::from(report.private),
    ]);
    digest.update(below_ms.to_le_bytes());
    for candidate in candidates {
        digest.update(candidate.id.to_string());
        digest.update(candidate.digest);
    }
    format!("{:x}", digest.finalize())
}

impl PruneRequest {
    fn start_report(
        &self,
        scope: Library,
        below_ms: Option<u32>,
        include: bool,
        quarantine: &Path,
    ) -> Result<PruneReport> {
        Ok(PruneReport {
            action: match self {
                Self::Preview { .. } => "preview",
                Self::Quarantine { .. } => "quarantine",
                Self::Restore(_) => "restore",
            }
            .into(),
            private: scope == Library::Private,
            below_ms,
            include_untranscribed: include,
            available_batches: if matches!(self, Self::Preview { .. }) {
                available_batches(quarantine)?
            } else {
                Vec::new()
            },
            ..PruneReport::default()
        })
    }

    pub(crate) fn run(
        &self,
        app: &AppHome,
        scope: Library,
        cancel: impl Fn() -> bool,
        mut progress: impl FnMut(usize),
    ) -> Result<PruneReport> {
        let root = scope.home(app)?;
        let library = root.join("recordings");
        let quarantine = root.join("recording-quarantine");
        let (below_ms, include, restoring) = match self {
            Self::Preview {
                below_ms,
                include_untranscribed,
            }
            | Self::Quarantine {
                below_ms,
                include_untranscribed,
                ..
            } => (*below_ms, *include_untranscribed, None),
            Self::Restore(id) => (60_000, true, Some(*id)),
        };
        ensure!(below_ms > 0, "threshold must be positive");
        let mut report = self.start_report(
            scope,
            restoring.is_none().then_some(below_ms),
            include,
            &quarantine,
        )?;
        let from = if let Some(id) = restoring {
            checked_directory(&quarantine)?;
            quarantine.join(id.to_string())
        } else {
            if !library.try_exists()? {
                ensure!(
                    matches!(self, Self::Preview { .. }),
                    "library missing; preview again"
                );
                return Ok(report);
            }
            library.clone()
        };
        checked_directory(&from)?;
        let receipts = restoring.map(|_| read_receipts(&from)).transpose()?;
        let candidates = collect_candidates(
            &library,
            &from,
            receipts.as_ref(),
            &mut report,
            &cancel,
            &mut progress,
        )?;
        if report.cancelled {
            return Ok(report);
        }
        let (to, batch) = match self {
            Self::Preview { .. } => {
                report.sample = candidates.iter().take(32).map(PreviewItem::from).collect();
                report.preview_id = Some(selection_id(&root, &report, below_ms, &candidates));
                return Ok(report);
            }
            Self::Quarantine { preview, .. } => {
                ensure!(
                    preview == &selection_id(&root, &report, below_ms, &candidates),
                    "this library, selection or threshold changed; run a fresh preview"
                );
                if candidates.is_empty() {
                    return Ok(report);
                }
                ensure_directory(&quarantine)?;
                let id = Uuid::new_v4();
                let folder = quarantine.join(id.to_string());
                fs::create_dir(&folder)?;
                write_receipts(&folder, &candidates)?;
                (folder, id)
            }
            Self::Restore(batch) => {
                ensure_directory(&library)?;
                (library.clone(), *batch)
            }
        };
        report.batch_id = Some(batch.to_string());
        for candidate in candidates {
            if cancel() {
                report.cancelled = true;
                break;
            }
            if let Some(parent) = quarantine.parent() {
                checked_directory(parent)?;
            }
            checked_directory(&quarantine)?;
            match move_one(&library, &from, &to, &candidate, below_ms) {
                Ok(true) => report.moved += 1,
                Ok(false) => report.skipped += 1,
                Err(error) => {
                    return Err(eyre!(
                        "batch {batch} stopped after {} moves: {error}",
                        report.moved
                    ));
                }
            }
            progress(report.inspected + report.moved + report.skipped);
        }
        Ok(report)
    }
}
