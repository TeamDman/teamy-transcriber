//! Disk effects on a new capture, never on a user's previously saved recording.
//! Publish the source, original three events and pending marker together. Later
//! a complete lifecycle suffix replaces the log atomically, then its manifest.
//! A retry after a manifest failure replays the new log without appending again.
mod sidecar;
mod wav;
use super::CaptureReceipt;
use super::Fault;
use super::PendingCapture;
use super::Results;
use super::SavePhase;
use crate::capture::LiveAudioSource;
use crate::domain::AppState;
use crate::domain::AssetKind;
use crate::domain::ClipId;
use crate::domain::ClipPlan;
use crate::domain::Command;
use crate::domain::PlannedClip;
use crate::domain::RecordingId;
use crate::domain::SourceAsset;
use crate::domain::TranscriptId;
use crate::recording_prune::checked_directory;
use crate::recording_prune::checked_file;
use crate::storage::RecordingStore;
use crate::workflow::WindowWords;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use sha2::Digest;
use sha2::Sha256;
pub(super) use sidecar::publish_new;
use std::fs;
use std::io::Read;
use std::io::Write;
use std::path::Path;

pub(super) fn digest(path: &Path) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut file = checked_file(path, 32 * 1024 * 1024)?;
    std::io::copy(&mut file, &mut hash)?;
    Ok(hash.finalize().into())
}

/// Restore a missing, previously acknowledged sidecar from the retained
/// result. Never replace another writer's version, even if the name matches.
pub(super) fn recheck(path: &Path, receipt: &mut Option<[u8; 32]>) -> Result<()> {
    if let Some(expected) = *receipt {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => *receipt = None,
            Err(e) => return Err(e.into()),
            Ok(_) => {
                ensure!(
                    digest(path)? == expected,
                    "a pending file changed. No files were replaced"
                );
            }
        }
    }
    Ok(())
}

fn check_dir(root: &Path, path: &Path, suffix: &Path) -> Result<()> {
    checked_directory(root)?;
    checked_directory(path)?;
    ensure!(
        path.canonicalize()? == root.canonicalize()?.join(suffix),
        "redirected capture directory"
    );
    Ok(())
}

/// Keep the original handle for the publication barrier.
fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<fs::File> {
    let mut file = fs::File::create_new(path)?;
    file.write_all(bytes)?;
    Ok(file)
}

fn append_event(state: &mut AppState, events: &mut Vec<u8>, command: Command) -> Result<()> {
    let event = state.execute(command)?;
    facet_json::to_writer_std(&mut *events, &event)?;
    events.push(b'\n');
    Ok(())
}

pub(in crate::live_microphone) fn stage_source(
    store: &RecordingStore,
    id: RecordingId,
    source: LiveAudioSource,
    samples: &[f32],
    rate: u32,
    fault: &Fault,
) -> Result<[[u8; 32]; 3]> {
    fault.check("source-create")?;
    let dest = store.recording_dir(id);
    let parent = store.root().join("recordings");
    fs::create_dir_all(&parent)?;
    check_dir(store.root(), &parent, Path::new("recordings"))?;
    let workspace = tempfile::Builder::new()
        .prefix(".capture-")
        .tempdir_in(store.root())?;
    let stage = RecordingStore::new(workspace.path());
    let staged = stage.recording_dir(id);
    fs::create_dir_all(staged.join("source"))?;
    let relative = format!("source/{}.wav", source.name());
    let path = staged.join(&relative);
    let kind = match source {
        LiveAudioSource::Microphone => AssetKind::MicrophoneRecording,
        LiveAudioSource::Playback => AssetKind::PlaybackRecording,
    };
    let mut acquisition = AppState::new();
    let mut events = Vec::new();
    let asset = SourceAsset::new(kind, dest.join(&relative))?;
    append_event(
        &mut acquisition,
        &mut events,
        Command::CreateRecording {
            recording_id: id,
            source: asset,
        },
    )?;
    append_event(
        &mut acquisition,
        &mut events,
        Command::StartRecording { recording_id: id },
    )?;
    let mut source_file = fs::File::create_new(&path)?;
    let hash = wav::write(&mut source_file, samples, rate, Some(fault))?;
    append_event(
        &mut acquisition,
        &mut events,
        Command::CompleteRecording { recording_id: id },
    )?;

    // Only the closed snapshot is observable after rename. Intermediate
    // manifests caused extra writes and renames without adding durability.
    let recording = acquisition
        .recording(id)
        .ok_or_else(|| eyre!("missing acquired recording"))?;
    let manifest = RecordingStore::manifest_bytes(recording)?;
    fault.check("source-events")?;
    let events_file = write_new(&stage.events_path(id), &events)?;
    fault.check("source-manifest")?;
    let manifest_file = write_new(&stage.manifest_path(id), &manifest)?;
    fault.check("source-marker")?;
    let marker = crate::recording_cleanup::mark_pending(&stage, id)?;
    // Submit every write before waiting for durable storage. Never publish
    // a partial checkpoint, even if the last of the four flushes fails.
    for (file, point) in [
        (source_file, "source-sync"),
        (events_file, "source-events-sync"),
        (manifest_file, "source-manifest-sync"),
        (marker, "source-marker-sync"),
    ] {
        fault.check(point)?;
        file.sync_all()?;
    }
    // Preserve the final single-link and type checks on the staged paths.
    for file in [path, stage.events_path(id), stage.manifest_path(id)] {
        checked_file(&file, 32 * 1024 * 1024)?;
    }
    let hashes = [
        hash,
        Sha256::digest(&events).into(),
        Sha256::digest(&manifest).into(),
    ];
    ensure!(!dest.try_exists()?, "capture ID already in use");
    fs::rename(staged, dest)?;
    Ok(hashes)
}

impl CaptureReceipt {
    pub(super) fn save_source(&mut self, row: &PendingCapture) -> Result<()> {
        if self.source_hash.is_some() || self.phase == SavePhase::Released {
            return Ok(());
        }
        let [source, events, initial] = stage_source(
            &row.store,
            row.id,
            row.source,
            &row.samples,
            row.rate,
            &row.fault,
        )?;
        self.source = true;
        self.source_hash = Some(source);
        self.events_hash = Some(events);
        self.initial_manifest = Some(initial);
        Ok(())
    }

    fn validate(&mut self, row: &PendingCapture) -> Result<Vec<u8>> {
        self.source = false;
        let dir = row.store.recording_dir(row.id);
        check_dir(
            row.store.root(),
            &dir,
            &Path::new("recordings").join(row.id.to_string()),
        )?;
        checked_directory(&dir.join("source"))?;
        let source = dir.join(format!("source/{}.wav", row.source.name()));
        let _marker = checked_file(&dir.join(".capture-pending"), 0)?;
        ensure!(
            Some(digest(&source)?) == self.source_hash,
            "pending recording audio changed. No files were replaced"
        );
        self.source = true;
        // A different worker may have staged the audio during inference.
        // Always revalidate, and reuse exactly these verified event bytes for replay.
        let mut events = Vec::new();
        checked_file(&row.store.events_path(row.id), 32 * 1024 * 1024)?
            .take(32 * 1024 * 1024 + 1)
            .read_to_end(&mut events)?;
        ensure!(
            Some(Sha256::digest(&events).into()) == self.events_hash
                && Some(digest(&row.store.manifest_path(row.id))?)
                    == self.manifest.or(self.initial_manifest),
            "pending capture receipts changed. No files were replaced"
        );
        recheck(&dir.join("phones.json"), &mut self.phones)?;
        if self.normalized.is_some() {
            let audio = dir.join("audio");
            if audio.try_exists()? {
                checked_directory(&audio)?;
            }
            recheck(
                &audio.join("normalized-16khz-mono.wav"),
                &mut self.normalized,
            )?;
        }
        Ok(events)
    }

    pub(super) fn save(
        &mut self,
        row: &PendingCapture,
        results: &Results,
        journal_done: bool,
    ) -> Result<()> {
        if self.phase == SavePhase::Released {
            return Ok(());
        }
        if self.phase == SavePhase::Releasing {
            return self.release_temporary(row);
        }
        if row.retained {
            return self.save_retained(row, results);
        }
        // No retention requested and no capture was ever published. There
        // is nothing on disk to clean up once the selected outputs succeeded.
        if self.source_hash.is_none() && !row.keep_source() && !results.failed() && journal_done {
            self.phase = SavePhase::Released;
            self.issue = None;
            return Ok(());
        }
        self.save_source(row)?;
        let store = &row.store;
        let id = row.id;
        let dir = store.recording_dir(id);
        let pin = store.pin(id)?;
        let events = self.validate(row)?;
        self.save_outputs(&dir, row, results, events)?;
        self.issue = None;
        if !results.failed() && journal_done {
            if row.keep_source() {
                crate::recording_cleanup::acknowledge(store, id)?;
            } else {
                drop(pin);
                return self.release_temporary(row);
            }
            self.phase = SavePhase::Released;
        }
        Ok(())
    }

    fn word_snapshot(
        &self,
        row: &PendingCapture,
        words: &WindowWords,
        mut bytes: Vec<u8>,
    ) -> Result<(Option<Vec<u8>>, AppState)> {
        let id = row.id;
        let mut state = RecordingStore::replay(id, bytes.as_slice())?;
        if self.word_events {
            // A previous attempt already published these events.
            return Ok((None, state));
        }
        let plan = ClipPlan {
            duration_us: words.duration_us,
            kind: words.plan.clone(),
            clips: words
                .clips
                .iter()
                .map(|clip| PlannedClip {
                    id: ClipId::new(),
                    source_range: clip.range,
                })
                .collect(),
        };
        let mut append = |cmd| append_event(&mut state, &mut bytes, cmd);
        append(Command::PlanClips {
            recording_id: id,
            plan: plan.clone(),
        })?;
        for (planned, result) in plan.clips.iter().zip(&words.clips) {
            let clip_id = planned.id;
            append(Command::BeginTranscription {
                recording_id: id,
                clip_id,
            })?;
            if result.text.trim().is_empty() {
                append(Command::CompleteWithoutSpeech {
                    recording_id: id,
                    clip_id,
                    recognition: result.recognition.clone(),
                })?;
            } else {
                append(Command::CommitRecognition {
                    recording_id: id,
                    clip_id,
                    transcript_id: TranscriptId::new(),
                    text: result.text.clone(),
                    recognition: result.recognition.clone(),
                })?;
            }
        }
        Ok((Some(bytes), state))
    }
}
