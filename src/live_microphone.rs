//! Persist bounded audio windows, transcribe concurrently, and drain on capture stop.
use crate::capture::LiveAudioSource;
use crate::domain::AppState;
use crate::domain::AssetKind;
use crate::domain::Command;
use crate::domain::RecordingId;
use crate::domain::SourceAsset;
use crate::media::AudioProfile;
use crate::paths::PhoneModelDir;
#[cfg(test)]
use crate::paths::PhoneModelDirSelection;
use crate::paths::WhisperModelDir;
use crate::storage::RecordingStore;
use crate::transcript::TranscriptSpeaker;
use crate::workflow::TranscriptionOptions;
use crate::workflow::TranscriptionSession;
use crate::workflow::prepare_recording;
use chrono::DateTime;
use chrono::TimeDelta;
use chrono::Utc;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
#[cfg(test)]
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::mpsc::channel;
use teamy_cancellation::CancellationScope;
use teamy_whisper_native::CudaDeviceIndex;

mod capture_input;
mod endpoint;
mod saved_window;
mod transcript_file;
mod transcript_output;
mod transcript_stream;
mod transcript_text;
mod transcription_options;

pub(crate) use capture_input::CaptureInput;
use saved_window::SavedWindow;
use transcript_file::TranscriptFile;
use transcript_output::TranscriptOutput;
use transcript_stream::TranscriptStream;
use transcript_text::TranscriptText;
pub(crate) use transcription_options::LiveTranscriptionOptions;

pub(crate) enum Recognition {
    Words,
    Phonemes(PhoneModelDir),
    WordsAndPhonemes(PhoneModelDir),
}

impl Recognition {
    pub(crate) fn includes_words(&self) -> bool {
        matches!(self, Self::Words | Self::WordsAndPhonemes(_))
    }

    pub(crate) fn includes_phonemes(&self) -> bool {
        self.phone_model_dir().is_some()
    }

    fn phone_model_dir(&self) -> Option<&PhoneModelDir> {
        match self {
            Self::Words => None,
            Self::Phonemes(path) | Self::WordsAndPhonemes(path) => Some(path),
        }
    }
}

pub(crate) fn transcribe(
    store: &RecordingStore,
    model_dir: &WhisperModelDir,
    recognition: &Recognition,
    options: &LiveTranscriptionOptions,
    cancellation: &CancellationScope,
    captures: Vec<CaptureInput<'_>>,
    output: &mut (dyn Write + Send),
) -> Result<()> {
    let show_source = captures.len() > 1;
    // Both sources use this session and the same resident phone model.
    let mut session = TranscriptionSession::default();
    let phone_model = recognition
        .phone_model_dir()
        .map(|path| path.load(CudaDeviceIndex::FIRST))
        .transpose()
        .map_err(|error| eyre::eyre!("{error:#}"))?;
    let detector = endpoint::Detector::load(model_dir)?;
    let mut transcript_file = options
        .transcript_file
        .as_deref()
        .map(TranscriptFile::create)
        .transpose()?;
    let (phoneme_stream, word_stream) =
        if recognition.includes_words() && recognition.includes_phonemes() {
            (TranscriptStream::Phonemes, TranscriptStream::Words)
        } else {
            (TranscriptStream::Unnumbered, TranscriptStream::Unnumbered)
        };
    // Capture stops on cancellation while recognition drains saved windows.
    TranscriptOutput::run(output, options.inactivity, cancellation, |output| {
        pipeline(store, options, detector.as_ref(), cancellation, captures, |window| {
            let id = window.id;
            let speaker = show_source.then(|| TranscriptSpeaker::from(window.source));
            let mut emit = |stream, text: &str, elapsed: TimeDelta| -> Result<()> {
                if show_source && text.trim().is_empty() {
                    return Ok(());
                }
                if speaker.is_some() || transcript_file.is_some() {
                    let started_at = window.started_at
                        .checked_add_signed(elapsed)
                        .ok_or_else(|| eyre::eyre!("transcript timestamp exceeds the supported range"))?;
                    if let Some(file) = &mut transcript_file {
                        file.write_entry(started_at, speaker, stream, text)?;
                    }
                    if let Some(speaker) = speaker {
                        output.write_sourced_line(started_at, speaker, stream, TranscriptText::new(text))?;
                        return Ok(());
                    }
                }
                output.write_line(stream, TranscriptText::new(text))?;
                Ok(())
            };
            let run = (|| -> Result<()> {
                let audio = prepare_recording(store, id)?;
                if let Some(model) = &phone_model {
                    let chunks = crate::phone_runtime::recognize_wav(model, &audio.normalized_path, None)?;
                    std::fs::write(
                        store.recording_dir(id).join("phones.json"),
                        facet_json::to_string_pretty(&chunks)?,
                    )?;
                    for chunk in chunks {
                        if !chunk.ipa.is_empty() {
                            emit(phoneme_stream, &chunk.ipa, TimeDelta::milliseconds(i64::try_from(chunk.start_ms)?))?;
                        }
                    }
                }
                if recognition.includes_words() {
                    let report = session.transcribe(
                        store,
                        id,
                        TranscriptionOptions {
                            cuda: options.cuda,
                            model_dir: model_dir.to_path_buf(),
                            max_decode_tokens: 448,
                            chunk_duration_us: None,
                            profile: AudioProfile::Original,
                        },
                        None,
                        None,
                    )?;
                    for chunk in report.chunks {
                        let text = chunk.text.trim();
                        if options.inactivity.is_none() || !text.is_empty() {
                            emit(word_stream, text, TimeDelta::microseconds(i64::try_from(chunk.source_range.start_us)?))?;
                        }
                    }
                }
                output.finish_chunk();
                Ok(())
            })();
            run.wrap_err_with(|| match recognition {
                Recognition::Words => recovery(id),
                Recognition::Phonemes(_) => format!("Phone recording {id} retained. Retry with teamy-transcriber phones <saved-source-wav> --model-dir <phone-model-folder>."),
                Recognition::WordsAndPhonemes(_) => format!("{} To retry phones, use teamy-transcriber phones <saved-source-wav> --model-dir <phone-model-folder>.", recovery(id)),
            })
        }).wrap_err("live transcription stopped; failed or unprocessed windows remain available through recording list")
    })
}

fn recovery(id: RecordingId) -> String {
    format!(
        "Recording {id} was retained. Retry: teamy-transcriber transcribe --resume {id} --keep-recording"
    )
}

fn pipeline(
    store: &RecordingStore,
    options: &LiveTranscriptionOptions,
    detector: Option<&endpoint::Detector>,
    cancellation: &CancellationScope,
    captures: Vec<CaptureInput<'_>>,
    mut consume: impl FnMut(SavedWindow) -> Result<()>,
) -> Result<()> {
    // Each source saves its own windows. A single consumer owns recognition and
    // drains saved audio from both sources even after capture is cancelled.
    let (sender, receiver) = channel();
    std::thread::scope(|scope| {
        let producers: Vec<_> = captures
            .into_iter()
            .map(|input| {
                let mut recorder = WindowRecorder {
                    source: input.source,
                    store,
                    options,
                    sender: sender.clone(),
                    detector: detector.map(endpoint::Detector::new_stream),
                    rate: None,
                    samples: Vec::new(),
                    started_at: None,
                    next_packet_at: None,
                };
                let source = input.source.name();
                scope.spawn(move || {
                    if cancellation.is_cancelled() {
                        return Ok(());
                    }
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        let device_result =
                            (input.capture)(cancellation, &mut |samples, rate, started_at| {
                                recorder.push(samples, rate, started_at)
                            });
                        // Flush already accepted audio even when capture reports an error.
                        let flushed = recorder.finish();
                        device_result.and(flushed)
                    }))
                    .map_err(|_panic| eyre::eyre!("{source} capture thread panicked"))
                    .flatten()
                    .wrap_err_with(|| format!("{source} capture failed"));
                    if let Err(error) = &result {
                        cancellation.request_cancel(error.to_string());
                    }
                    result
                })
            })
            .collect();
        drop(sender);
        let consumed = catch_unwind(AssertUnwindSafe(|| {
            for window in &receiver {
                consume(window)?;
                let id = window.id;
                if !options.keep_recording {
                    crate::recording_cleanup::remove_completed_capture(store, id).wrap_err_with(|| {
                        format!("output was emitted but cleanup of recording {id} failed; the recording was retained")
                    })?;
                }
            }
            Ok(())
        }))
        .map_err(|_panic| eyre::eyre!("live transcription consumer panicked"))
        .flatten();
        if let Err(error) = &consumed {
            cancellation.request_cancel(error.to_string());
        }
        drop(receiver);
        producers.into_iter().fold(consumed, |result, producer| {
            let producer_result = producer
                .join()
                .map_err(|_panic| eyre::eyre!("live capture thread panicked"))
                .flatten();
            result.and(producer_result)
        })
    })
}

struct WindowRecorder<'a> {
    source: LiveAudioSource,
    store: &'a RecordingStore,
    options: &'a LiveTranscriptionOptions,
    sender: Sender<SavedWindow>,
    rate: Option<u32>,
    samples: Vec<f32>,
    detector: Option<endpoint::Detector>,
    started_at: Option<DateTime<Utc>>,
    next_packet_at: Option<DateTime<Utc>>,
}

impl WindowRecorder<'_> {
    fn push(&mut self, samples: &[f32], rate: u32, packet_at: DateTime<Utc>) -> Result<()> {
        ensure!(
            rate > 0 && samples.iter().all(|sample| sample.is_finite()),
            "invalid live capture PCM"
        );
        ensure!(
            *self.rate.get_or_insert(rate) == rate,
            "audio sample rate changed during capture"
        );
        let size = usize::try_from(u64::from(rate) * self.options.chunk_ms.get() / 1000)?;
        ensure!(size > 0, "audio window is empty");
        if samples.is_empty() {
            return Ok(());
        }
        // A disconnected audio interval has no samples to map to timestamps.
        // Split across such gaps while tolerating small differences in device clocks.
        if self
            .next_packet_at
            .is_some_and(|expected| (packet_at - expected).abs() >= TimeDelta::milliseconds(50))
        {
            self.finish()?;
        }
        self.next_packet_at = Some(packet_sample_time(packet_at, samples.len(), rate)?);
        for (index, &sample) in samples.iter().enumerate() {
            if self.samples.is_empty() {
                self.started_at = Some(packet_sample_time(packet_at, index, rate)?);
            }
            self.samples.push(sample);
            let endpoint = match self.detector.as_mut() {
                Some(detector) => detector.push(sample, rate)?,
                None => false,
            };
            if endpoint || self.samples.len() == size {
                self.finish()?;
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        if self.samples.is_empty() {
            return Ok(());
        }
        if let Some(detector) = &mut self.detector {
            detector.boundary();
        }
        let samples = std::mem::take(&mut self.samples);
        let started_at = self
            .started_at
            .take()
            .ok_or_else(|| eyre::eyre!("missing audio window start time"))?;
        let id = RecordingId::new();
        let source = self.source;
        let path = self
            .store
            .recording_dir(id)
            .join(format!("source/{}.wav", source.name()));
        let kind = match source {
            LiveAudioSource::Microphone => AssetKind::MicrophoneRecording,
            LiveAudioSource::Playback => AssetKind::PlaybackRecording,
        };
        let mut state = AppState::new();
        let saved: Result<()> = (|| {
            self.store.apply_command(
                &mut state,
                Command::CreateRecording {
                    recording_id: id,
                    source: SourceAsset::new(kind, &path)?,
                },
            )?;
            self.store
                .apply_command(&mut state, Command::StartRecording { recording_id: id })?;
            std::fs::create_dir_all(
                path.parent()
                    .ok_or_else(|| eyre::eyre!("missing capture directory"))?,
            )?;
            let mut writer = hound::WavWriter::create(
                &path,
                hound::WavSpec {
                    channels: 1,
                    sample_rate: self
                        .rate
                        .ok_or_else(|| eyre::eyre!("missing capture sample rate"))?,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                },
            )?;
            for sample in samples {
                writer.write_sample(sample)?;
            }
            writer.finalize()?;
            self.store
                .apply_command(&mut state, Command::CompleteRecording { recording_id: id })?;
            Ok(())
        })();
        saved.wrap_err_with(|| recovery(id))?;
        self.sender
            .send(SavedWindow {
                id,
                started_at,
                source,
            })
            .wrap_err_with(|| {
                format!(
                    "transcription consumer stopped before accepting saved audio; {}",
                    recovery(id)
                )
            })?;
        Ok(())
    }
}

fn packet_sample_time(
    packet_at: DateTime<Utc>,
    sample_index: usize,
    rate: u32,
) -> Result<DateTime<Utc>> {
    let nanos = (sample_index as u128) * 1_000_000_000 / u128::from(rate);
    packet_at
        .checked_add_signed(TimeDelta::nanoseconds(i64::try_from(nanos)?))
        .ok_or_else(|| eyre::eyre!("packet time exceeds the supported range"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::microphone_chunk_milliseconds::MicrophoneChunkMilliseconds;
    use crate::native_whisper::cuda::CudaWhisperOptions;
    use crate::paths::AppHome;
    use std::io::Error;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::Duration;
    use std::time::Instant;
    use teamy_cancellation::CancellationToken;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("live-microphone-{}", uuid::Uuid::new_v4())))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn pipeline_options(keep_recording: bool) -> LiveTranscriptionOptions {
        LiveTranscriptionOptions {
            cuda: CudaWhisperOptions::default(),
            chunk_ms: MicrophoneChunkMilliseconds::try_from(500).unwrap(),
            keep_recording,
            inactivity: None,
            transcript_file: None,
        }
    }

    #[test]
    fn consumes_before_stop_and_drains_final_partial_window_in_order() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let (done, visible) = mpsc::channel();
        let stopped = &AtomicBool::new(false);
        let mut lengths = Vec::new();
        let mut starts = Vec::new();
        let start = Utc::now();
        CancellationToken::new().with_scope(|cancellation| {
            pipeline(
                &store,
                &pipeline_options(true),
                None,
                &cancellation,
                vec![CaptureInput::new(
                    LiveAudioSource::Microphone,
                    move |cancellation, sink| {
                        sink(&vec![0.; 1200], 1000, start)?;
                        visible.recv_timeout(Duration::from_secs(5))?;
                        ensure!(cancellation.is_cancelled());
                        stopped.store(true, Ordering::Relaxed);
                        Ok(())
                    },
                )],
                |window| {
                    let recording = store.load_recording(window.id)?;
                    lengths.push(hound::WavReader::open(recording.source.path)?.duration());
                    starts.push((window.started_at - start).num_milliseconds());
                    if lengths.len() == 1 {
                        ensure!(
                            !stopped.load(Ordering::Relaxed),
                            "output waited for capture to stop"
                        );
                        cancellation.request_cancel("Ctrl+C");
                        done.send(())?;
                    }
                    Ok(())
                },
            )
        })?;
        assert_eq!(lengths, [500, 500, 200]);
        assert_eq!(starts, [0, 500, 1000]);
        assert_eq!(store.list_recordings()?.len(), 3);
        Ok(())
    }

    #[test]
    fn consumer_failure_stops_and_joins_capture_and_retains_tail() {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let joined = AtomicBool::new(false);
        let error = CancellationToken::new()
            .with_scope(|cancellation| {
                pipeline(
                    &store,
                    &pipeline_options(false),
                    None,
                    &cancellation,
                    vec![CaptureInput::new(
                        LiveAudioSource::Microphone,
                        |cancellation, sink| {
                            sink(&vec![0.; 700], 1000, Utc::now())?;
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while !cancellation.is_cancelled() && Instant::now() < deadline {
                                std::thread::sleep(Duration::from_millis(1));
                            }
                            ensure!(cancellation.is_cancelled());
                            joined.store(true, Ordering::Relaxed);
                            Ok(())
                        },
                    )],
                    |_| Err(eyre::eyre!("broken stdout")),
                )
            })
            .unwrap_err();
        assert!(error.to_string().contains("broken stdout"));
        assert!(joined.load(Ordering::Relaxed));
        assert_eq!(store.list_recordings().unwrap().len(), 2);
    }

    #[test]
    fn playback_gap_starts_a_new_window_at_the_next_packet_time() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let first = Utc::now();
        let second = first + TimeDelta::seconds(2);
        let mut starts = Vec::new();
        CancellationToken::new().with_scope(|cancellation| {
            pipeline(
                &store,
                &pipeline_options(true),
                None,
                &cancellation,
                vec![CaptureInput::new(LiveAudioSource::Playback, |_, sink| {
                    sink(&[0.; 100], 1000, first)?;
                    sink(&[0.; 100], 1000, second)
                })],
                |window| {
                    let recording = store.load_recording(window.id)?;
                    assert_eq!(recording.source.kind, AssetKind::PlaybackRecording);
                    assert_eq!(
                        hound::WavReader::open(recording.source.path)?.duration(),
                        100
                    );
                    starts.push(window.started_at);
                    Ok(())
                },
            )
        })?;
        assert_eq!(starts, [first, second]);
        Ok(())
    }

    #[test]
    fn capture_both_sources_drains_distinct_windows_on_cancel() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let start = Utc::now();
        let mut windows = Vec::new();
        CancellationToken::new().with_scope(|cancellation| {
            let captures = [
                (LiveAudioSource::Microphone, 1000, 0.25_f32),
                (LiveAudioSource::Playback, 2000, -0.5_f32),
            ]
            .into_iter()
            .map(|(source, rate, value)| {
                CaptureInput::new(source, move |cancellation, sink| {
                    sink(&vec![value; usize::try_from(rate * 3 / 5)?], rate, start)?;
                    wait_for_capture_stop(cancellation)
                })
            })
            .collect();
            pipeline(
                &store,
                &pipeline_options(true),
                None,
                &cancellation,
                captures,
                |window| {
                    let asset = store.load_recording(window.id)?.source;
                    let mut audio = hound::WavReader::open(asset.path)?;
                    let spec = audio.spec();
                    let pcm = audio.samples::<f32>().collect::<Result<Vec<_>, _>>()?;
                    let (expected_kind, expected_pcm): (AssetKind, f32) = match window.source {
                        LiveAudioSource::Microphone => (AssetKind::MicrophoneRecording, 0.25),
                        LiveAudioSource::Playback => (AssetKind::PlaybackRecording, -0.5),
                    };
                    assert_eq!(asset.kind, expected_kind);
                    assert!(
                        pcm.iter()
                            .all(|value| value.to_bits() == expected_pcm.to_bits())
                    );
                    windows.push((
                        window.source.name(),
                        spec.sample_rate,
                        pcm.len(),
                        window.started_at,
                    ));
                    if windows.len() == 2 {
                        cancellation.request_cancel("simulated Ctrl+C");
                    }
                    Ok(())
                },
            )
        })?;
        windows.sort_unstable();
        let tail = start + TimeDelta::milliseconds(500);
        assert_eq!(
            windows,
            [
                ("microphone", 1000, 100, tail),
                ("microphone", 1000, 500, start),
                ("playback", 2000, 200, tail),
                ("playback", 2000, 1000, start),
            ]
        );
        Ok(())
    }

    #[test]
    fn capture_failure_stops_peer_and_drains_its_accepted_audio() {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let (ready, wait) = mpsc::channel();
        let mut saved_kinds = Vec::new();
        let error = CancellationToken::new()
            .with_scope(|cancellation| {
                pipeline(
                    &store,
                    &pipeline_options(true),
                    None,
                    &cancellation,
                    vec![
                        CaptureInput::new(
                            LiveAudioSource::Microphone,
                            move |cancellation, sink| {
                                sink(&[0.5; 100], 1000, Utc::now())?;
                                ready.send(())?;
                                wait_for_capture_stop(cancellation)
                            },
                        ),
                        CaptureInput::new(LiveAudioSource::Playback, move |_, _| {
                            wait.recv_timeout(Duration::from_secs(5))?;
                            eyre::bail!("fixture device disconnected");
                        }),
                    ],
                    |window| {
                        saved_kinds.push(store.load_recording(window.id)?.source.kind);
                        Ok(())
                    },
                )
            })
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("playback capture failed: fixture device disconnected")
        );
        assert_eq!(saved_kinds, [AssetKind::MicrophoneRecording]);
    }

    fn wait_for_capture_stop(cancellation: &CancellationScope) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cancellation.is_cancelled() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        ensure!(cancellation.is_cancelled(), "capture did not stop");
        Ok(())
    }

    #[test]
    fn successful_output_removes_completed_windows() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let mut emitted = Vec::new();
        CancellationToken::new().with_scope(|cancellation| {
            pipeline(
                &store,
                &pipeline_options(false),
                None,
                &cancellation,
                vec![CaptureInput::new(LiveAudioSource::Microphone, |_, sink| {
                    sink(&vec![0.; 700], 1000, Utc::now())
                })],
                |window| {
                    let id = window.id;
                    ensure!(store.recording_dir(id).is_dir());
                    std::fs::write(store.recording_dir(id).join("phones.json"), "[]")?;
                    writeln!(&mut emitted, "recognized")?;
                    emitted.flush()?;
                    Ok(())
                },
            )
        })?;
        assert_eq!(std::str::from_utf8(&emitted)?, "recognized\nrecognized\n");
        assert!(store.list_recordings()?.is_empty());
        Ok(())
    }

    #[test]
    fn slow_consumer_drains_all_saved_windows() -> Result<()> {
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let (done, blocked) = mpsc::channel();
        let mut waited = false;
        let mut consumed = 0;
        CancellationToken::new().with_scope(|cancellation| {
            pipeline(
                &store,
                &pipeline_options(true),
                None,
                &cancellation,
                vec![CaptureInput::new(LiveAudioSource::Microphone, |_, sink| {
                    sink(&vec![0.; 10000], 1000, Utc::now())?;
                    done.send(())?;
                    Ok(())
                })],
                |_| {
                    if !waited {
                        blocked.recv_timeout(Duration::from_secs(5))?;
                        waited = true;
                    }
                    consumed += 1;
                    Ok(())
                },
            )
        })?;
        assert_eq!(consumed, 20);
        assert_eq!(store.list_recordings()?.len(), 20);
        Ok(())
    }

    fn speech_samples() -> Result<(Vec<f32>, u32)> {
        let mut reader = hound::WavReader::open(std::env::var("TEST_WAV")?)?;
        let spec = reader.spec();
        ensure!(spec.channels == 1);
        let count = spec.sample_rate as usize * 3;
        let mut samples: Vec<f32> = if spec.sample_format == hound::SampleFormat::Float {
            reader
                .samples::<f32>()
                .take(count)
                .collect::<Result<_, _>>()?
        } else {
            ensure!(spec.bits_per_sample == 16);
            reader
                .samples::<i16>()
                .take(count)
                .map(|sample| sample.map(|value| f32::from(value) / 32768.0))
                .collect::<Result<_, _>>()?
        };
        ensure!(samples.len() == count);
        samples.extend(std::iter::repeat_n(0., spec.sample_rate as usize));
        Ok((samples, spec.sample_rate))
    }

    #[test]
    #[ignore = "requires CUDA, PHONE_TEST_MODEL, TEST_MODEL and a speech TEST_WAV"]
    fn combined_capture_transcribes_both_sources_with_words_and_phonemes() -> Result<()> {
        let fixture = Fixture::new();
        std::fs::create_dir(&fixture.0)?;
        let store = RecordingStore::new(&fixture.0);
        let model = WhisperModelDir::from(PathBuf::from(std::env::var("TEST_MODEL")?));
        let phone_model = PhoneModelDir::resolve(
            &AppHome(fixture.0.clone()),
            Some(&std::env::var("PHONE_TEST_MODEL")?),
        )?;
        let (samples, rate) = speech_samples()?;
        let samples = samples.as_slice();
        let start = Utc::now();
        let journal = fixture.0.join("combined.jsonl");
        let mut output = Vec::new();
        CancellationToken::new().with_scope(|cancellation| {
            transcribe(
                &store,
                &model,
                &Recognition::WordsAndPhonemes(phone_model),
                &LiveTranscriptionOptions {
                    chunk_ms: MicrophoneChunkMilliseconds::default(),
                    transcript_file: Some(journal.clone()),
                    ..pipeline_options(false)
                },
                &cancellation,
                vec![
                    CaptureInput::new(LiveAudioSource::Microphone, |_, sink| {
                        sink(samples, rate, start)
                    }),
                    CaptureInput::new(LiveAudioSource::Playback, |_, sink| {
                        sink(samples, rate, start + TimeDelta::seconds(1))
                    }),
                ],
                &mut output,
            )
        })?;
        let output = String::from_utf8(output)?;
        let journal = std::fs::read_to_string(journal)?;
        let entries = journal
            .lines()
            .map(facet_json::from_str::<crate::transcript::TranscriptEntry>)
            .collect::<Result<Vec<_>, _>>()?;
        for prefix in ["Mic: 1| ", "Mic: 2| ", "Playback: 1| ", "Playback: 2| "] {
            let entry = entries
                .iter()
                .find(|entry| entry.text.starts_with(prefix))
                .ok_or_else(|| eyre::eyre!("missing {prefix} in combined transcript"))?;
            assert!(output.lines().any(|line| line.ends_with(&entry.text)));
        }
        assert_eq!(store.list_recordings()?.len(), 0);
        Ok(())
    }

    #[test]
    #[ignore = "requires CUDA, TEST_MODEL and a speech TEST_WAV"]
    fn speech_is_flushed_before_stop_and_tail_is_drained() -> Result<()> {
        struct Output {
            bytes: Vec<u8>,
            visible: mpsc::Sender<()>,
            sent: bool,
        }
        impl Write for Output {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                if !self.sent {
                    self.visible.send(()).map_err(Error::other)?;
                    self.sent = true;
                }
                Ok(())
            }
        }
        let fixture = Fixture::new();
        std::fs::create_dir(&fixture.0)?;
        let store = RecordingStore::new(&fixture.0);
        let model = WhisperModelDir::from(PathBuf::from(std::env::var("TEST_MODEL")?));
        let (samples, rate) = speech_samples()?;
        let (visible, wait) = mpsc::channel();
        let mut output = Output {
            bytes: Vec::new(),
            visible,
            sent: false,
        };
        CancellationToken::new().with_scope(|cancellation| {
            transcribe(
                &store,
                &model,
                &Recognition::Words,
                &LiveTranscriptionOptions {
                    chunk_ms: MicrophoneChunkMilliseconds::default(),
                    transcript_file: Some(fixture.0.join("speech.jsonl")),
                    ..pipeline_options(false)
                },
                &cancellation,
                vec![CaptureInput::new(
                    LiveAudioSource::Microphone,
                    move |cancellation, sink| {
                        let start = Utc::now();
                        sink(&samples, rate, start)?;
                        // Capture cannot finish until actual inference has printed text.
                        wait.recv_timeout(Duration::from_mins(2))?;
                        sink(
                            &samples[..rate as usize / 2],
                            rate,
                            packet_sample_time(start, samples.len(), rate)?,
                        )?;
                        cancellation.request_cancel("simulated Ctrl+C after live output");
                        ensure!(cancellation.is_cancelled());
                        Ok(())
                    },
                )],
                &mut output,
            )
        })?;
        ensure!(!std::str::from_utf8(&output.bytes)?.trim().is_empty());
        let journal = std::fs::read_to_string(fixture.0.join("speech.jsonl"))?;
        assert!(journal.lines().next().is_some());
        for line in journal.lines() {
            let entry: crate::transcript::TranscriptEntry = facet_json::from_str(line)?;
            assert!(std::str::from_utf8(&output.bytes)?.contains(&entry.text));
        }
        assert!(store.list_recordings()?.is_empty());
        Ok(())
    }
    #[test]
    #[ignore = "requires CUDA, PHONE_TEST_MODEL, TEST_MODEL for VAD and TEST_WAV"]
    fn phones_are_flushed_before_stop_and_tail_is_drained() -> Result<()> {
        struct Output {
            bytes: Vec<u8>,
            visible: mpsc::Sender<()>,
            sent: bool,
        }
        impl Write for Output {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                if !self.sent {
                    self.visible.send(()).map_err(Error::other)?;
                    self.sent = true;
                }
                Ok(())
            }
        }
        let fixture = Fixture::new();
        let store = RecordingStore::new(&fixture.0);
        let model = PhoneModelDir::resolve(
            &AppHome(fixture.0.clone()),
            Some(&std::env::var("PHONE_TEST_MODEL")?),
        )?;
        let vad = WhisperModelDir::from(PathBuf::from(std::env::var("TEST_MODEL")?));
        let (samples, rate) = speech_samples()?;
        let (visible, wait) = mpsc::channel();
        let mut output = Output {
            bytes: Vec::new(),
            visible,
            sent: false,
        };
        CancellationToken::new().with_scope(|cancellation| {
            transcribe(
                &store,
                &vad,
                &Recognition::Phonemes(model),
                &LiveTranscriptionOptions {
                    chunk_ms: MicrophoneChunkMilliseconds::default(),
                    ..pipeline_options(false)
                },
                &cancellation,
                vec![CaptureInput::new(
                    LiveAudioSource::Microphone,
                    move |cancellation, sink| {
                        let start = Utc::now();
                        sink(&samples, rate, start)?;
                        // Capture cannot finish until actual inference has printed text.
                        wait.recv_timeout(Duration::from_mins(2))?;
                        sink(
                            &samples[..rate as usize / 2],
                            rate,
                            packet_sample_time(start, samples.len(), rate)?,
                        )?;
                        cancellation.request_cancel("simulated Ctrl+C after live output");
                        ensure!(cancellation.is_cancelled());
                        Ok(())
                    },
                )],
                &mut output,
            )
        })?;
        ensure!(!std::str::from_utf8(&output.bytes)?.trim().is_empty());
        assert!(store.list_recordings()?.is_empty());
        Ok(())
    }
}
