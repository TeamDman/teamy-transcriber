//! Shared by capture and explicit, local-only retries. Each stream owns
//! its successful result before the next model is called.
use super::Arc;
use super::BacklogJobKind;
use super::CancellationToken;
use super::InferencePriority;
use super::Instant;
use super::LiveConsumerBackend;
use super::LiveTelemetryEvent;
use super::LiveTelemetrySink;
use super::ModelComponent;
use super::ModelLoadStage;
use super::PhoneChunk;
use super::PhoneModelDir;
use super::PriorityInferenceScheduler;
use super::RecordingId;
use super::Result;
use super::SharedModelHost;
use super::TranscriptionOptions;
use super::elapsed_millis;
use super::recovery::PendingCapture;
use super::recovery::Results;
use super::telemetry;
use crate::workflow::WindowWords;

pub(crate) fn recognize_shared(
    scheduler: Arc<PriorityInferenceScheduler<SharedModelHost>>,
    row: &PendingCapture,
    options: Option<TranscriptionOptions>,
    phone_dir: Option<&PhoneModelDir>,
) -> Results {
    let mut backend = LiveConsumerBackend::Shared(scheduler);
    let mut result = Results::default();
    backend.recognize_window(row, &mut result, options, phone_dir, None);
    result
}

impl LiveConsumerBackend {
    pub(super) fn words_pcm(
        &mut self,
        id: RecordingId,
        pcm: Arc<[f32]>,
        options: TranscriptionOptions,
    ) -> Result<WindowWords> {
        match self {
            Self::Remote(client) => client.words_pcm(id, &pcm),
            Self::Local(models) => {
                if let Some(error) = &models.word_error {
                    return Err(eyre::eyre!("{error}"));
                }
                models.session.recognize_pcm(&pcm, &options, None)
            }
            Self::Shared(scheduler) => {
                let (_, rx) = scheduler.submit(
                    InferencePriority::Live,
                    BacklogJobKind::LiveUtterance,
                    "Studio words",
                    CancellationToken::new(),
                    move |host, scope| host.window_words(&options, &pcm, scope),
                )?;
                rx.recv()
                    .map_err(|_error| eyre::eyre!("word recognition owner stopped"))?
            }
        }
    }

    pub(super) fn phones_pcm(
        &self,
        id: RecordingId,
        pcm: Arc<[f32]>,
        dir: &PhoneModelDir,
    ) -> Result<Vec<PhoneChunk>> {
        match self {
            Self::Remote(client) => client.phones_pcm(id, &pcm),
            Self::Local(models) => models
                .phone_model
                .as_ref()
                .ok_or_else(|| {
                    eyre::eyre!(
                        "{}",
                        models
                            .phone_error
                            .as_deref()
                            .unwrap_or("phone model could not be loaded")
                    )
                })?
                .recognize(pcm),
            Self::Shared(scheduler) => {
                let dir = dir.clone();
                let (_, rx) = scheduler.submit(
                    InferencePriority::Live,
                    BacklogJobKind::LiveUtterance,
                    "Studio phonemes",
                    CancellationToken::new(),
                    move |host, scope| host.window_phones(&dir, pcm, scope),
                )?;
                rx.recv()
                    .map_err(|_error| eyre::eyre!("phoneme recognition owner stopped"))?
            }
        }
    }

    pub(super) fn recognize_window(
        &mut self,
        row: &PendingCapture,
        result: &mut Results,
        options: Option<TranscriptionOptions>,
        phone_dir: Option<&PhoneModelDir>,
        telemetry: Option<&LiveTelemetrySink>,
    ) -> (Option<u64>, Option<u64>) {
        let mut word_ms = None;
        let mut phone_ms = None;
        let id = row.id;
        let model = |component, stage| {
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::ModelStage { component, stage },
            );
        };
        let provisional = |result: &Results| {
            row.publish(result);
            let (words, phones) = result.text();
            let text = if phones.is_empty() {
                words
            } else if words.is_empty() {
                format!("/{phones}/")
            } else {
                format!("{words}  /{phones}/")
            };
            telemetry::emit(
                telemetry,
                LiveTelemetryEvent::WindowRecognized {
                    source: row.source,
                    recording_id: id,
                    text,
                },
            );
        };
        let pcm = match row.pcm() {
            Ok(pcm) => pcm,
            Err(e) => {
                if row.words && result.words.is_none() {
                    result.word_error = Some(e.to_string());
                }
                if row.phones && result.phones.is_none() {
                    result.phone_error = Some(e.to_string());
                }
                return (None, None);
            }
        };
        if row.words && result.words.is_none() {
            model(
                ModelComponent::Whisper,
                ModelLoadStage::Transcribing { recording_id: id },
            );
            let clock = Instant::now();
            let outcome = options
                .ok_or_else(|| eyre::eyre!("word model unavailable"))
                .and_then(|options| self.words_pcm(id, Arc::clone(&pcm), options));
            word_ms = Some(elapsed_millis(clock.elapsed()));
            result.set_words(outcome, pcm.len());
            model(
                ModelComponent::Whisper,
                result
                    .word_error
                    .clone()
                    .map_or(ModelLoadStage::Idle, ModelLoadStage::Failed),
            );
            provisional(result);
        }
        if row.phones && result.phones.is_none() {
            model(
                ModelComponent::Phone,
                ModelLoadStage::Transcribing { recording_id: id },
            );
            let clock = Instant::now();
            let outcome = phone_dir
                .ok_or_else(|| eyre::eyre!("phone model unavailable"))
                .and_then(|dir| self.phones_pcm(id, pcm, dir));
            phone_ms = Some(elapsed_millis(clock.elapsed()));
            result.set_phones(outcome);
            model(
                ModelComponent::Phone,
                result
                    .phone_error
                    .clone()
                    .map_or(ModelLoadStage::Idle, ModelLoadStage::Failed),
            );
            provisional(result);
        }
        (word_ms, phone_ms)
    }
}
