use super::backlog_job_kind::BacklogJobKind;
use super::inference_priority::InferencePriority;
use super::priority_inference_scheduler::PriorityInferenceScheduler;
use super::shared_model_host::SharedModelHost;
#[cfg(feature = "tinyasr-cpu")]
use crate::speech::tiny::TinyModel;
use crate::workflow::TranscriptionOptions;
use eyre::Result;
use std::sync::Arc;
use teamy_cancellation::CancellationToken;

/// Keeps the active engine stable through capture, detector and final drain.
/// No microphone acquisition, implicit default change, or network connection.
pub(crate) struct LiveWordLease {
    _owner: Option<Arc<std::fs::File>>,
    pub options: Arc<TranscriptionOptions>,
    #[cfg(feature = "tinyasr-cpu")]
    pub tiny: Option<Arc<TinyModel>>,
}

impl LiveWordLease {
    pub(crate) fn acquire(
        scheduler: &PriorityInferenceScheduler<SharedModelHost>,
        options: TranscriptionOptions,
        cancellation: CancellationToken,
    ) -> Result<Self> {
        let (_, rx) = scheduler.submit(
            InferencePriority::Live,
            BacklogJobKind::LiveUtterance,
            "Reserve live word engine",
            cancellation,
            move |host, scope| {
                scope.bail_if_cancelled()?;
                let owner = host.reserve_owner()?;
                let options = host.reserve_words(options)?;
                // Share these immutable weights with every independent VAD/preview state.
                // Native Whisper retains its existing asynchronous warmup.
                #[cfg(feature = "tinyasr-cpu")]
                let tiny = if options.engine == crate::speech::SpeechEngine::Tinyasr {
                    host.warm_up_words(&options, None)?;
                    Some(
                        host.tiny_model()
                            .ok_or_else(|| eyre::eyre!("TinyASR model unavailable"))?,
                    )
                } else {
                    None
                };
                Ok(Self {
                    _owner: owner,
                    options,
                    #[cfg(feature = "tinyasr-cpu")]
                    tiny,
                })
            },
        )?;
        rx.recv().map_err(|error| {
            eyre::eyre!("inference worker stopped while reserving the word model: {error}")
        })?
    }
}
