use super::recovery::Fault;
use crate::recording_prune::checked_file;
use eyre::Result;
use eyre::ensure;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::path::Path;

/// Serializes receipt writers with the paired journal in this process.
/// OS append remains in force for the detailed file.
pub(super) static APPEND: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A displaced or multiply linked journal must never receive private speech.
/// On Windows pin the directory entry until the active writer is dropped.
/// Detailed delivery receipts still append through a second handle.
pub(super) fn create(path: &Path, append: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(!append)
        .append(append)
        .create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
        options.share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
    };
    options.open(path)
}

#[cfg(windows)]
fn identity(file: &File) -> Result<(u32, u32, u32)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION;
    use windows::Win32::Storage::FileSystem::GetFileInformationByHandle;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrowed file owns this handle for the duration of the query.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &raw mut info) }?;
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

#[cfg(unix)]
fn identity(file: &File) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let info = file.metadata()?;
    Ok((info.dev(), info.ino()))
}

fn verify_target(file: &File, path: &Path) -> Result<()> {
    let current = checked_file(path, u64::MAX)?;
    #[cfg(any(windows, unix))]
    ensure!(
        identity(file)? == identity(&current)?,
        "transcript destination was replaced"
    );
    #[cfg(not(any(windows, unix)))]
    let _ = (file, current);
    Ok(())
}

/// The offset belongs to one immutable queued row. Keep it until *both*
/// projections are acknowledged, including when sync fails after a full write.
#[derive(Default)]
pub(super) struct AppendCursor {
    offset: Option<u64>,
    confirmed_through: u64,
}

impl AppendCursor {
    pub(super) fn commit(&mut self) {
        self.offset = None;
    }

    pub(super) fn write(
        &mut self,
        (file, path): (&mut File, &Path),
        text: &str,
        fault: &Fault,
        stage: &'static str,
        sync: &'static str,
    ) -> Result<()> {
        let _guard = APPEND
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        verify_target(file, path)?;
        let len = file.metadata()?.len();
        ensure!(
            len >= self.confirmed_through,
            "a previous transcript row was truncated outside Studio"
        );
        if self.offset.is_none() && len > self.confirmed_through {
            // Another writer may append a complete receipt. Never splice a
            // new row into its partial event or acknowledge a corrupt line.
            let mut tail = [0];
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut tail)?;
            ensure!(tail == *b"\n", "another transcript write is incomplete");
        }
        let offset = *self.offset.get_or_insert(len);
        let data = text.as_bytes();
        ensure!(len >= offset, "the transcript was truncated outside Studio");
        let written = usize::try_from((len - offset).min(data.len() as u64))?;
        if written > 0 {
            let mut prefix = vec![0; written];
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut prefix)?;
            ensure!(
                prefix == data[..written],
                "the pending transcript tail changed. Refusing to overwrite it"
            );
        }
        if written < data.len() {
            ensure!(
                file.seek(SeekFrom::End(0))? == len,
                "the pending transcript moved"
            );
            let remaining = &data[written..];
            if let Err(error) = fault.check(stage) {
                file.write_all(&remaining[..remaining.len() / 2])?;
                return Err(error.into());
            }
            file.write_all(remaining)?;
        }
        file.flush()?;
        fault.check(sync)?;
        file.sync_data()?;
        verify_target(file, path)?;
        self.confirmed_through = offset + data.len() as u64;
        ensure!(
            file.metadata()?.len() >= self.confirmed_through,
            "transcript changed while saving"
        );
        Ok(())
    }
}
