use super::*;
use crate::history::TranscriptFolder;
use crate::live_microphone::StudioTranscriptFile;
use crate::recording_prune::checked_directory;
use crate::recording_prune::checked_file;
use chrono::DateTime;
use chrono::Utc;
use std::fs;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
use windows::Win32::System::SystemServices::IO_REPARSE_TAG_SYMLINK;

#[test]
fn cloud_filter_tags_do_not_admit_redirections_or_unknown_providers() {
    for variant in 0..16 {
        assert!(cloud_file(IO_REPARSE_TAG_CLOUD | variant << 12));
    }
    assert!(cloud_file(IO_REPARSE_TAG_ONEDRIVE));
    assert!(cloud_file(IO_REPARSE_TAG_FILE_PLACEHOLDER));
    for tag in [
        0,
        IO_REPARSE_TAG_SYMLINK,
        IO_REPARSE_TAG_MOUNT_POINT,
        0x9000_7fff,
    ] {
        assert!(!cloud_file(tag));
    }
}

#[test]
fn cloud_filter_after_create_keeps_both_journals_visible_and_writable() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let folder = TranscriptFolder::fixture(dir.to_owned());
    let now = DateTime::<Utc>::UNIX_EPOCH;
    let mut session =
        StudioTranscriptFile::create_in_dir(dir, now, ["Mic".into(), "Guest".into()])?;
    // Exercise both real metadata queries on an ordinary temporary volume.
    let plain = folder.list()?.remove(0).plain.unwrap();
    assert_ne!(
        attributes(dir)?.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0,
        0
    );
    assert_eq!(
        attributes(&plain)?.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0,
        0
    );
    // Simulate a provider tagging open files between creation and the next write.
    FIXTURE_TAG.set(Some(IO_REPARSE_TAG_CLOUD));
    checked_directory(dir)?;
    session.write_chunk(now, 200, None, ["t"], ["synthetic"], Some(1))?;
    FIXTURE_TAG.set(Some(IO_REPARSE_TAG_CLOUD | IO_REPARSE_TAG_CLOUD_MASK));
    session.finish()?;
    let mut items = folder.list()?;
    assert_eq!(items.len(), 1);
    let item = items.remove(0);
    assert_eq!(item.state, "Closed");
    let preview = folder.select(&item.id)?;
    assert!(preview.text.contains("synthetic"));
    assert!(preview.journal.contains("synthetic"));

    FIXTURE_TAG.set(Some(IO_REPARSE_TAG_MOUNT_POINT));
    let _denied = checked_directory(dir).unwrap_err();
    let _denied = checked_file(&plain, u64::MAX).unwrap_err();
    assert_eq!(folder.list()?.len(), 0);
    let _denied = folder.select(&item.id).unwrap_err();

    FIXTURE_TAG.set(Some(IO_REPARSE_TAG_CLOUD));
    fs::hard_link(&plain, dir.join("another-link"))?;
    let _linked = checked_file(&plain, u64::MAX).unwrap_err();
    FIXTURE_TAG.set(None);
    Ok(())
}
