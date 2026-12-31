use eyre::Result;
use std::fs::File;
use std::fs::Metadata;
use std::os::windows::fs::MetadataExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TAG_INFO;
use windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
use windows::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::FileAttributeTagInfo;
use windows::Win32::Storage::FileSystem::GetFileInformationByHandleEx;
use windows::Win32::System::SystemServices::IO_REPARSE_TAG_CLOUD;
use windows::Win32::System::SystemServices::IO_REPARSE_TAG_CLOUD_MASK;
use windows::Win32::System::SystemServices::IO_REPARSE_TAG_FILE_PLACEHOLDER;
use windows::Win32::System::SystemServices::IO_REPARSE_TAG_ONEDRIVE;

fn cloud_file(tag: u32) -> bool {
    // Includes CLOUD_1 through CLOUD_F. Do not allow unknown filter tags,
    // mount points, junctions or symbolic links even if they look regular.
    tag & !IO_REPARSE_TAG_CLOUD_MASK == IO_REPARSE_TAG_CLOUD
        || matches!(
            tag,
            IO_REPARSE_TAG_ONEDRIVE | IO_REPARSE_TAG_FILE_PLACEHOLDER
        )
}

fn attributes(path: &Path) -> Result<FILE_ATTRIBUTE_TAG_INFO> {
    // Read only metadata on the entry itself, including for directories.
    // File owns this non-following handle for the whole query.
    let file = File::options()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)?;
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    let size = u32::try_from(size_of_val(&info))?;
    // SAFETY: file remains open, and the output has the exact SDK type and size.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            size,
        )
    }?;
    Ok(info)
}

#[cfg(test)]
thread_local! {
    // Only this test thread can simulate the provider changing a tag.
    static FIXTURE_TAG: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

pub(super) fn direct(path: &Path, meta: &Metadata) -> Result<bool> {
    let flags = meta.file_attributes();
    #[cfg(test)]
    let flags = if FIXTURE_TAG.get().is_some() {
        flags | FILE_ATTRIBUTE_REPARSE_POINT.0
    } else {
        flags
    };
    if flags & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
        return Ok(true);
    }
    let info = attributes(path)?;
    #[cfg(test)]
    let info = FIXTURE_TAG
        .get()
        .map_or(info, |tag| FILE_ATTRIBUTE_TAG_INFO {
            FileAttributes: flags,
            ReparseTag: tag,
        });
    Ok(info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 && cloud_file(info.ReparseTag))
}

#[cfg(test)]
mod tests;
