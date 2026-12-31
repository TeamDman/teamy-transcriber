use super::*;
use crate::transcription::BackendCapabilities;
use crate::transcription::FakeTranscriptionBackend;
use crate::transcription::TranscriptionResult;
use std::cell::RefCell;

#[derive(Clone, Copy)]
enum Mode {
    Normal,
    FailAfterFirst,
    OutOfOrder,
    Omit,
    Speech,
    Silence,
    CancelPlanning,
    EmptyFirst,
    EmptyAll,
}

struct Backend {
    mode: Mode,
    calls: RefCell<Vec<usize>>,
    block_manifest: Option<PathBuf>,
}
impl Backend {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            calls: RefCell::new(Vec::new()),
            block_manifest: None,
        }
    }
}
impl TranscriptionBackend for Backend {
    fn detect_speech(
        &self,
        _audio: &Path,
        _should_stop: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<SpeechPlan, TranscriptionError> {
        Ok(match self.mode {
            Mode::Speech => SpeechPlan::Detected {
                ranges: vec![
                    TimeRange::new(300_000, 1_300_000).unwrap(),
                    TimeRange::new(2_200_000, 3_100_000).unwrap(),
                ],
                weights_sha256: "0".repeat(64),
            },
            Mode::Silence => SpeechPlan::Detected {
                ranges: Vec::new(),
                weights_sha256: "0".repeat(64),
            },
            Mode::CancelPlanning => SpeechPlan::Cancelled,
            _ => SpeechPlan::Unavailable,
        })
    }
    fn recognition_info(
        &self,
        words: &[crate::speech::TimedWord],
    ) -> Option<crate::speech::RecognitionInfo> {
        matches!(self.mode, Mode::EmptyFirst | Mode::EmptyAll).then(|| {
            crate::speech::RecognitionInfo::new(crate::speech::SpeechEngine::Tinyasr, None, words)
        })
    }

    fn capabilities(&self) -> BackendCapabilities {
        FakeTranscriptionBackend::default().capabilities()
    }
    fn transcribe(
        &self,
        request: &TranscriptionRequest,
    ) -> std::result::Result<TranscriptionResult, TranscriptionError> {
        FakeTranscriptionBackend::default().transcribe(request)
    }
    fn batch_capacity(&self) -> usize {
        3
    }
    fn transcribe_batch(
        &self,
        requests: &[TranscriptionRequest],
        should_stop: &mut dyn FnMut() -> bool,
        on_complete: &mut dyn FnMut(
            usize,
            TranscriptionResult,
        ) -> std::result::Result<(), TranscriptionError>,
    ) -> std::result::Result<bool, TranscriptionError> {
        self.calls.borrow_mut().push(requests.len());
        if let Some(path) = &self.block_manifest {
            std::fs::create_dir(path).unwrap();
        }
        for (index, request) in requests.iter().enumerate() {
            if should_stop() {
                return Ok(true);
            }
            match self.mode {
                Mode::FailAfterFirst if index == 1 => {
                    return Err(TranscriptionError::Inference(
                        "injected inference failure".into(),
                    ));
                }
                Mode::Omit => return Ok(false),
                _ => {}
            }
            on_complete(
                if matches!(self.mode, Mode::OutOfOrder) {
                    index + 1
                } else {
                    index
                },
                if matches!(self.mode, Mode::EmptyAll)
                    || (matches!(self.mode, Mode::EmptyFirst) && index == 0)
                {
                    TranscriptionResult {
                        provenance: TranscriptProvenance::RawAsr,
                        text: String::new(),
                        words: Vec::new(),
                    }
                } else {
                    self.transcribe(request)?
                },
            )?;
        }
        Ok(should_stop())
    }
}

struct Fixture {
    root: PathBuf,
    store: RecordingStore,
    id: RecordingId,
}
impl Fixture {
    fn new() -> Result<Self> {
        let root = std::env::temp_dir().join(format!("transcriber-batch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let wav = root.join("source.wav");
        let mut writer = hound::WavWriter::create(
            &wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        for _ in 0..64_000 {
            writer.write_sample(1000i16)?;
        }
        writer.finalize()?;
        let store = RecordingStore::new(root.join("home"));
        let id = create_recording(&store, AssetKind::AudioFile, wav)?;
        prepare_recording(&store, id)?;
        Ok(Self { root, store, id })
    }
    fn run(
        &self,
        backend: &dyn TranscriptionBackend,
        stop: Option<&CancellationScope>,
        progress: Option<&mut dyn FnMut(usize, usize)>,
    ) -> Result<TranscriptionReport> {
        transcribe_recording_inner(
            &self.store,
            self.id,
            Some(1_000_000),
            AudioProfile::Original,
            stop,
            progress,
            backend,
            false,
        )
    }
    fn statuses(&self) -> Result<Vec<ClipStatus>> {
        Ok(self
            .store
            .load_recording(self.id)?
            .clips
            .iter()
            .map(|c| c.status)
            .collect())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // Only this fixture's freshly-created UUID directory is removed.
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn empty_detection_does_not_cancel_following_speech_or_create_blank_versions() -> Result<()> {
    let f = Fixture::new()?;
    let backend = Backend::new(Mode::EmptyFirst);
    let mut progress = Vec::new();
    let report = f.run(&backend, None, Some(&mut |done, _| progress.push(done)))?;
    assert_eq!(progress, [0, 1, 2, 3, 4]);
    assert!(!report.cancelled && !report.no_speech);
    assert_eq!(report.chunks.len(), 2);
    assert_eq!(
        f.statuses()?,
        [
            ClipStatus::NoSpeech,
            ClipStatus::Transcribed,
            ClipStatus::Transcribed,
            ClipStatus::NoSpeech
        ]
    );
    let edited = report.chunks[0].clip_id;
    commit_transcript_edit(&f.store, f.id, edited, "synthetic edit".into())?;
    let resumed = transcribe_recording_inner(
        &f.store,
        f.id,
        None,
        AudioProfile::Original,
        None,
        None,
        &backend,
        true,
    )?;
    assert_eq!(resumed.chunks.len(), 2);
    assert_eq!(resumed.chunks[0].text, "synthetic edit");
    // Completed no-speech detections were not queued again.
    assert_eq!(*backend.calls.borrow(), [3, 1]);
    let report = f.run(&Backend::new(Mode::EmptyAll), None, None)?;
    assert!(report.no_speech && report.chunks.is_empty() && !report.cancelled);
    let saved = f.store.load_recording(f.id)?;
    assert_eq!(saved.transcripts.len(), 3);
    assert_eq!(saved.clips[1].status, ClipStatus::Edited);
    assert!(saved.transcripts.iter().all(|v| !v.text.is_empty()));
    Ok(())
}

#[test]
fn cancellation_persists_a_prefix_and_restores_previous_edits() -> Result<()> {
    let f = Fixture::new()?;
    let backend = Backend::new(Mode::Normal);
    let partial = CancellationToken::new().with_scope(|stop| {
        let mut progress = |completed, _| {
            if completed == 1 {
                assert_eq!(f.store.load_recording(f.id).unwrap().transcripts.len(), 1);
                stop.request_cancel("test cancellation");
            }
        };
        f.run(&backend, Some(&stop), Some(&mut progress))
    })?;
    assert!(partial.cancelled);
    assert_eq!(partial.chunks.len(), 1);
    assert_eq!(
        f.statuses()?,
        [
            ClipStatus::Transcribed,
            ClipStatus::Pending,
            ClipStatus::Pending,
            ClipStatus::Pending
        ]
    );
    assert_eq!(*backend.calls.borrow(), [3]);
    let resumed = f.run(&backend, None, None)?;
    assert!(!resumed.cancelled);
    assert_eq!(resumed.chunks.len(), 4);
    assert_eq!(*backend.calls.borrow(), [3, 3, 1]);
    let edited = resumed.chunks[2].clip_id;
    commit_transcript_edit(&f.store, f.id, edited, "preserved user edit".into())?;
    let cancelled = CancellationToken::new().with_scope(|stop| {
        let mut progress = |completed, _| {
            if completed == 1 {
                stop.request_cancel("test cancellation");
            }
        };
        f.run(&backend, Some(&stop), Some(&mut progress))
    })?;
    assert!(cancelled.cancelled);
    assert_eq!(
        f.statuses()?,
        [
            ClipStatus::Transcribed,
            ClipStatus::Transcribed,
            ClipStatus::Edited,
            ClipStatus::Transcribed
        ]
    );
    let reloaded = f.store.load_recording(f.id)?;
    assert_eq!(
        reloaded
            .transcripts
            .iter()
            .rev()
            .find(|t| t.clip_id == edited)
            .unwrap()
            .text,
        "preserved user edit"
    );
    assert!(reloaded.clips.iter().all(|c| c.failure.is_none()));
    Ok(())
}

#[test]
fn batch_failure_keeps_completed_work_and_clears_processing() -> Result<()> {
    let f = Fixture::new()?;
    let error = f
        .run(&Backend::new(Mode::FailAfterFirst), None, None)
        .unwrap_err();
    assert!(format!("{error:?}").contains("injected inference failure"));
    assert_eq!(
        f.statuses()?,
        [
            ClipStatus::Transcribed,
            ClipStatus::Failed,
            ClipStatus::Failed,
            ClipStatus::Pending
        ]
    );
    assert_eq!(f.store.load_recording(f.id)?.transcripts.len(), 1);
    assert_eq!(
        f.run(&Backend::new(Mode::Normal), None, None)?.chunks.len(),
        4
    );
    Ok(())
}

#[test]
fn resume_reuses_completed_and_edited_clips_and_only_infers_unfinished_clips() -> Result<()> {
    let f = Fixture::new()?;
    let _ = f
        .run(&Backend::new(Mode::FailAfterFirst), None, None)
        .unwrap_err();
    let saved = f.store.load_recording(f.id)?;
    let first = saved.transcripts[0].clone();
    let edited_id = commit_transcript_edit(&f.store, f.id, first.clip_id, "saved edit".into())?;
    let backend = Backend::new(Mode::Normal);
    let resume = || {
        transcribe_recording_inner(
            &f.store,
            f.id,
            Some(1_000_000),
            AudioProfile::Original,
            None,
            None,
            &backend,
            true,
        )
    };
    let result = resume()?;
    assert_eq!(result.chunks.len(), 4);
    assert_eq!(result.chunks[0].transcript_id, edited_id);
    assert_eq!(result.chunks[0].text, "saved edit");
    assert_eq!(*backend.calls.borrow(), [2, 1]);
    assert_eq!(f.store.load_recording(f.id)?.transcripts.len(), 5);
    backend.calls.borrow_mut().clear();
    let repeated = resume()?;
    assert!(backend.calls.borrow().is_empty());
    assert_eq!(repeated.chunks[0].transcript_id, edited_id);
    assert_eq!(f.store.load_recording(f.id)?.transcripts.len(), 5);
    Ok(())
}

#[test]
fn invalid_completion_sequences_never_commit_another_clips_text() -> Result<()> {
    for mode in [Mode::OutOfOrder, Mode::Omit] {
        let f = Fixture::new()?;
        let _ = f.run(&Backend::new(mode), None, None).unwrap_err();
        assert_eq!(f.store.load_recording(f.id)?.transcripts.len(), 0);
        assert!(!f.statuses()?.contains(&ClipStatus::Processing));
    }
    Ok(())
}

#[test]
fn pre_cancel_and_audio_preparation_failure_leave_no_processing_clips() -> Result<()> {
    let f = Fixture::new()?;
    let backend = Backend::new(Mode::Normal);
    let report = CancellationToken::new().with_scope(|stop| {
        stop.request_cancel("test cancellation");
        f.run(&backend, Some(&stop), None)
    })?;
    assert!(report.cancelled);
    assert!(backend.calls.borrow().is_empty());
    assert_eq!(f.statuses()?.len(), 0);
    // A file where derived audio's directory belongs makes preparation fail.
    std::fs::write(
        f.store.recording_dir(f.id).join("audio").join("clips"),
        "blocked",
    )?;
    let _ = f.run(&backend, None, None).unwrap_err();
    assert!(backend.calls.borrow().is_empty());
    assert_eq!(
        f.statuses()?,
        [
            ClipStatus::Failed,
            ClipStatus::Pending,
            ClipStatus::Pending,
            ClipStatus::Pending
        ]
    );
    Ok(())
}

#[test]
fn manifest_failure_after_event_append_does_not_duplicate_event_sequences() -> Result<()> {
    let f = Fixture::new()?;
    let blocked = f.store.recording_dir(f.id).join("manifest.json.tmp");
    let backend = Backend {
        mode: Mode::Normal,
        calls: RefCell::new(Vec::new()),
        block_manifest: Some(blocked.clone()),
    };
    let error = f.run(&backend, None, None).unwrap_err();
    assert!(error.to_string().contains("failed to save clip lifecycle"));
    // The commit and both cleanup events reached the receipt before their
    // manifest writes failed. Every sequence must still replay exactly once.
    assert_eq!(f.store.load_recording(f.id)?.transcripts.len(), 1);
    assert_eq!(
        f.statuses()?,
        [
            ClipStatus::Transcribed,
            ClipStatus::Failed,
            ClipStatus::Failed,
            ClipStatus::Pending
        ]
    );
    std::fs::remove_dir(blocked)?;
    assert_eq!(
        f.run(&Backend::new(Mode::Normal), None, None)?.chunks.len(),
        4
    );
    Ok(())
}

#[test]
fn speech_plans_keep_source_offsets_and_existing_edits_across_detector_changes() -> Result<()> {
    let f = Fixture::new()?;
    let backend = Backend::new(Mode::Speech);
    let run = |backend: &dyn TranscriptionBackend| {
        transcribe_recording_inner(
            &f.store,
            f.id,
            None,
            AudioProfile::Original,
            None,
            None,
            backend,
            false,
        )
    };
    let speech = run(&backend)?;
    assert!(!speech.cancelled && !speech.no_speech);
    assert_eq!(speech.chunks.len(), 2);
    assert_eq!(
        speech.chunks[0].source_range,
        TimeRange::new(300_000, 1_300_000)?
    );
    let id = speech.chunks[0].clip_id;
    commit_transcript_edit(&f.store, f.id, id, "user words".into())?;
    // Switching to a detector that says silence must not replace saved ranges.
    let repeated = run(&Backend::new(Mode::Silence))?;
    assert_eq!(repeated.chunks.len(), 2);
    assert_eq!(repeated.chunks[0].clip_id, id);
    assert!(
        f.store
            .load_recording(f.id)?
            .transcripts
            .iter()
            .any(|t| t.text == "user words")
    );
    // Deleting every clip must not silently resurrect the original recording.
    for clip in &speech.chunks {
        delete_clip(&f.store, f.id, clip.clip_id)?;
    }
    let deleted = run(&backend)?;
    assert!(deleted.chunks.is_empty() && !deleted.no_speech);
    Ok(())
}

#[test]
fn complete_plan_survives_manifest_failure_without_duplicate_clips() -> Result<()> {
    let f = Fixture::new()?;
    let blocked = f.store.recording_dir(f.id).join("manifest.json.tmp");
    std::fs::create_dir(&blocked)?;
    let backend = Backend::new(Mode::Normal);
    let _ = f.run(&backend, None, None).unwrap_err();
    assert!(backend.calls.borrow().is_empty());
    let saved = f.store.load_recording(f.id)?;
    assert_eq!(saved.clips.len(), 4);
    assert!(saved.clips.iter().all(|c| c.status == ClipStatus::Pending));
    assert_eq!(saved.clip_plan.as_ref().unwrap().clips.len(), 4);
    std::fs::remove_dir(&blocked)?;
    let resumed = f.run(&backend, None, None)?;
    assert!(
        resumed
            .chunks
            .iter()
            .map(|c| c.clip_id)
            .eq(saved.clips.iter().map(|c| c.id))
    );
    assert_eq!(f.store.load_recording(f.id)?.clips.len(), 4);
    Ok(())
}

#[test]
fn silence_and_cancelled_planning_do_not_invoke_asr_or_leave_partial_plans() -> Result<()> {
    for (mode, no_speech, cancelled) in [
        (Mode::Silence, true, false),
        (Mode::CancelPlanning, false, true),
    ] {
        let f = Fixture::new()?;
        let backend = Backend::new(mode);
        let report = transcribe_recording_inner(
            &f.store,
            f.id,
            None,
            AudioProfile::Original,
            None,
            None,
            &backend,
            false,
        )?;
        assert_eq!(report.no_speech, no_speech);
        assert_eq!(report.cancelled, cancelled);
        assert!(report.chunks.is_empty() && backend.calls.borrow().is_empty());
        let recording = f.store.load_recording(f.id)?;
        assert!(recording.clips.is_empty() && recording.transcripts.is_empty());
        assert_eq!(recording.clip_plan.is_some(), no_speech);
    }
    Ok(())
}
