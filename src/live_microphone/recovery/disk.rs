//! Disk effects on a new capture, never on a user's previously saved recording.
//! Publish the source, original three events and pending marker together. Later
//! a complete lifecycle suffix replaces the log atomically, then its manifest.
//! A retry after a manifest failure replays the new log without appending again.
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
use std::fs;
use std::io::Write;
use std::path::Path;

pub(super) fn publish(path: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().ok_or_else(|| eyre!("missing parent"))?)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    if replace {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}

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
    let asset = SourceAsset::new(kind, dest.join(&relative))?;
    stage.apply_command(
        &mut acquisition,
        Command::CreateRecording {
            recording_id: id,
            source: asset,
        },
    )?;
    stage.apply_command(
        &mut acquisition,
        Command::StartRecording { recording_id: id },
    )?;
    let mut file = fs::File::create_new(&path)?;
    let mut wav = hound::WavWriter::new(
        std::io::BufWriter::new(&mut file),
        hound::WavSpec {
            channels: 1,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )?;
    for part in samples.chunks(4096) {
        for &sample in part {
            wav.write_sample(sample)?;
        }
        fault.check("source-write")?;
    }
    fault.check("source-finalize")?;
    wav.finalize()?;
    file.sync_all()?;
    drop(file);
    crate::recording_cleanup::mark_pending(&stage, id)?;
    stage.apply_command(
        &mut acquisition,
        Command::CompleteRecording { recording_id: id },
    )?;
    for p in [
        stage.events_path(id),
        stage.manifest_path(id),
        staged.join(".capture-pending"),
    ] {
        fs::File::options().write(true).open(p)?.sync_all()?;
    }
    let hashes = [
        digest(&path)?,
        digest(&stage.events_path(id))?,
        digest(&stage.manifest_path(id))?,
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

    fn validate(&mut self, row: &PendingCapture) -> Result<()> {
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
        ensure!(
            Some(digest(&row.store.events_path(row.id))?) == self.events_hash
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
        Ok(())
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
        self.validate(row)?;
        let mut errors = Vec::new();
        // A phone output, a prepared WAV and the word event log are separate
        // effects. ENOSPC on one must not discard a successful sibling.
        if let Some(phones) = &results.phones
            && self.phones.is_none()
        {
            let outcome = (|| -> Result<()> {
                row.fault.check("phones.json")?;
                let body = facet_json::to_string_pretty(phones.as_ref())?;
                publish(&dir.join("phones.json"), body.as_bytes(), false)?;
                self.phones = Some(Sha256::digest(body.as_bytes()).into());
                Ok(())
            })();
            if let Err(e) = outcome {
                errors.push(format!("phones.json: {e:#}"));
            }
        }
        if (row.words || row.phones) && self.normalized.is_none() {
            let outcome = (|| -> Result<()> {
                row.fault.check("normalize")?;
                let audio = dir.join("audio");
                fs::create_dir_all(&audio)?;
                check_dir(&dir, &audio, Path::new("audio"))?;
                let path = audio.join("normalized-16khz-mono.wav");
                let tmp = tempfile::NamedTempFile::new_in(&audio)?;
                crate::media::write_normalized_wav(tmp.path(), &row.pcm()?)?;
                tmp.as_file().sync_all()?;
                let hash = digest(tmp.path())?;
                tmp.persist_noclobber(&path)?;
                self.normalized = Some(hash);
                Ok(())
            })();
            if let Err(e) = outcome {
                errors.push(format!("normalized WAV: {e:#}"));
            }
        }
        if let Some(words) = &results.words
            && self.manifest.is_none()
            && let Err(e) = self.lifecycle(row, words)
        {
            errors.push(format!("clip lifecycle: {e:#}"));
        }
        ensure!(errors.is_empty(), "{}", errors.join(" / "));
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

    fn lifecycle(&mut self, row: &PendingCapture, words: &WindowWords) -> Result<()> {
        let id = row.id;
        let mut state = row.store.load_state(id)?;
        if !self.word_events {
            let path = row.store.events_path(id);
            let mut bytes = fs::read(&path)?;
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
            let mut append = |cmd| -> Result<()> {
                bytes.extend_from_slice(facet_json::to_string(&state.execute(cmd)?)?.as_bytes());
                bytes.push(b'\n');
                Ok(())
            };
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
            row.fault.check("lifecycle-append")?;
            ensure!(
                Some(digest(&path)?) == self.events_hash,
                "capture journal was edited"
            );
            publish(&path, &bytes, true)?;
            self.events_hash = Some(Sha256::digest(&bytes).into());
            self.word_events = true;
        }
        row.fault.check("manifest")?;
        let recording = state
            .recording(id)
            .ok_or_else(|| eyre!("missing live recording"))?;
        let path = row.store.manifest_path(id);
        ensure!(
            Some(digest(&path)?) == self.initial_manifest,
            "capture manifest changed"
        );
        let body = RecordingStore::manifest_bytes(recording)?;
        publish(&path, &body, true)?;
        self.manifest = Some(Sha256::digest(&body).into());
        Ok(())
    }
}
