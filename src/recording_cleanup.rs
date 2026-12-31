//! Remove only completed capture windows owned by the recording store.

use crate::domain::AssetKind;
use crate::domain::ClipStatus;
use crate::domain::Recording;
use crate::domain::RecordingId;
use crate::domain::RecordingStatus;
use crate::domain::TranscriptProvenance;
use crate::storage::RecordingStore;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use std::path::Path;

/// Discard only very short, exactly zero ADC buffers. Never use peak
/// thresholds or duration alone to discard a final or interrupted thought.
pub(crate) fn empty_mic_fragment(samples: &[f32], rate: u32) -> bool {
    rate > 0
        && samples.len() as u128 * 1000 <= u128::from(rate) * 120
        && samples.iter().all(|sample| *sample == 0.0)
}

// Saved is a durable audio state, not a processing acknowledgement. A
// crash, failed consumer or full queue deliberately leaves this marker.
// Caller syncs this handle with the other staged files before publication.
pub(crate) fn mark_pending(
    store: &RecordingStore,
    id: RecordingId,
) -> std::io::Result<std::fs::File> {
    std::fs::File::create_new(store.recording_dir(id).join(".capture-pending"))
}

pub(crate) fn acknowledge(store: &RecordingStore, id: RecordingId) -> Result<()> {
    std::fs::remove_file(store.recording_dir(id).join(".capture-pending"))?;
    Ok(())
}

pub(crate) fn is_completed_capture(store: &RecordingStore, recording: &Recording) -> bool {
    if !matches!(
        recording.source.kind,
        AssetKind::MicrophoneRecording | AssetKind::PlaybackRecording
    ) || recording.status != RecordingStatus::Saved
        || recording.failure.is_some()
        || recording
            .clips
            .iter()
            .any(|clip| !matches!(clip.status, ClipStatus::Transcribed | ClipStatus::NoSpeech))
        || recording
            .transcripts
            .iter()
            .any(|transcript| transcript.provenance != TranscriptProvenance::RawAsr)
    {
        return false;
    }

    // A zero-clip VAD plan means a successful no-speech result. Older phone
    // runs saved their output in phones.json instead of a transcript event.
    !recording.transcripts.is_empty()
        || (recording.clip_plan.is_some()
            && recording
                .clips
                .iter()
                .all(|c| c.status == ClipStatus::NoSpeech))
        || store
            .recording_dir(recording.id)
            .join("phones.json")
            .is_file()
}

/// An older saved sibling is not permission to remove a pending capture
/// or a user's new recovery artifacts. Unknown metadata is protected too.
pub(crate) fn protected_from_clean(store: &RecordingStore, id: RecordingId) -> bool {
    let dir = store.recording_dir(id);
    if dir.join(".capture-pending").try_exists().unwrap_or(true) {
        return true;
    }
    std::fs::read_dir(dir).map_or(true, |mut entries| {
        entries.any(|entry| {
            entry.map_or(true, |entry| {
                entry.file_name().to_string_lossy().starts_with("recovery-")
            })
        })
    })
}

pub(crate) fn remove_completed_capture(store: &RecordingStore, id: RecordingId) -> Result<()> {
    let recording = store
        .load_recording(id)
        .wrap_err_with(|| format!("failed to inspect recording {id} before cleanup"))?;
    ensure!(
        is_completed_capture(store, &recording),
        "recording {id} is not a completed capture transcription; it was retained"
    );

    // Refuse redirected UUID directories. The caller owns only children of
    // this store's recordings folder, even if a junction or symlink appears.
    let root = store.root().canonicalize()?;
    let expected = root.join("recordings").join(id.to_string());
    let actual = store.recording_dir(id).canonicalize()?;
    ensure!(
        actual == expected,
        "refusing cleanup of a redirected recording directory"
    );
    let source = Path::new(&recording.source.path);
    if let Ok(source) = source.canonicalize() {
        ensure!(
            source.starts_with(&actual),
            "refusing cleanup of a recording whose source is outside its directory"
        );
    }
    std::fs::remove_dir_all(&actual)
        .wrap_err_with(|| format!("failed to remove recording {id} at {}", actual.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ClipPlan;
    use crate::domain::ClipPlanKind;
    use crate::domain::SourceAsset;

    #[test]
    fn empty_vad_plan_is_complete_but_unprocessed_audio_is_not() {
        let store = RecordingStore::new(std::env::temp_dir());
        let id = RecordingId::new();
        let mut recording = Recording {
            id,
            source: SourceAsset::new(
                AssetKind::MicrophoneRecording,
                store.recording_dir(id).join("source/microphone.wav"),
            )
            .unwrap(),
            status: RecordingStatus::Saved,
            failure: None,
            clips: Vec::new(),
            transcripts: Vec::new(),
            clip_plan: None,
        };
        assert!(!is_completed_capture(&store, &recording));
        recording.clip_plan = Some(ClipPlan {
            kind: ClipPlanKind::VoiceActivity {
                weights_sha256: "0".repeat(64),
            },
            duration_us: 1_000_000,
            clips: Vec::new(),
        });
        assert!(is_completed_capture(&store, &recording));
        recording.status = RecordingStatus::Created;
        assert!(!is_completed_capture(&store, &recording));
    }
}
