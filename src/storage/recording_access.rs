//! Cross-process coordination on the recording *directory*. There is no
//! guard file to clean up, and the event journal stays readable/writable.
use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(windows)]
pub(crate) fn pin(directory: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
    use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
    use windows::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
    // Omit FILE_SHARE_DELETE. Windows checks sharing in *both* directions,
    // so this also fails if a move has already reserved DELETE access.
    File::options()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(directory)
}

#[cfg(windows)]
pub(crate) fn reserve_move(directory: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::DELETE;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    use windows::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
    use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
    use windows::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
    // Allow fs::rename's own DELETE handle, without admitting a new app pin.
    // No open descendant needs to survive a Windows directory rename.
    File::options()
        .access_mode(DELETE.0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .open(directory)
}

#[cfg(not(windows))]
pub(crate) fn pin(directory: &Path) -> io::Result<File> {
    let file = File::open(directory)?;
    file.try_lock_shared()?;
    Ok(file)
}

#[cfg(not(windows))]
pub(crate) fn reserve_move(directory: &Path) -> io::Result<File> {
    let file = File::open(directory)?;
    file.try_lock()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::AppState;
    use crate::domain::AssetKind;
    use crate::domain::ClipId;
    use crate::domain::Command;
    use crate::domain::RecordingId;
    use crate::domain::SourceAsset;
    use crate::domain::TimeRange;
    use crate::storage::RecordingStore;
    use eyre::Result;

    #[test]
    fn writers_and_playback_coexist_but_the_mover_cannot_overlap_either() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = RecordingStore::new(root.path());
        let id = RecordingId::new();
        let dir = store.recording_dir(id);
        let wav = dir.join("source/microphone.wav");
        std::fs::create_dir_all(dir.join("source"))?;
        let mut state = AppState::new();
        let source = SourceAsset::new(AssetKind::MicrophoneRecording, &wav)?;
        for command in [
            Command::CreateRecording {
                recording_id: id,
                source,
            },
            Command::StartRecording { recording_id: id },
            Command::CompleteRecording { recording_id: id },
        ] {
            store.apply_command(&mut state, command)?;
        }
        let add_clip = || -> Result<Command> {
            Ok(Command::AddClip {
                recording_id: id,
                clip_id: ClipId::new(),
                source_range: TimeRange::new(0, 1_000)?,
            })
        };
        let writer = store.pin(id)?;
        reserve_move(&dir).unwrap_err();
        drop(writer);
        let reservation = reserve_move(&dir)?;
        store.apply_command(&mut state, add_clip()?).unwrap_err();
        let moved = root.path().join("quarantine");
        std::fs::rename(&dir, &moved)?;
        store.apply_command(&mut state, add_clip()?).unwrap_err();
        assert!(
            !dir.exists(),
            "a stale writer recreated the quarantined recording"
        );
        pin(&moved).unwrap_err();
        std::fs::rename(&moved, &dir)?;
        drop(reservation);
        #[cfg(windows)]
        let playing =
            crate::recording_prune::playback_lease(&wav)?.expect("capture playback lease");
        #[cfg(not(windows))]
        let playing = pin(&dir)?;
        reserve_move(&dir).unwrap_err();
        store.apply_command(&mut state, add_clip()?)?;
        assert_eq!(store.load_recording(id)?.clips.len(), 1);
        drop(playing);
        drop(reserve_move(&dir)?);
        Ok(())
    }
}
