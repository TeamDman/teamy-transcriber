//! Bridge local capture on a synchronous worker to one connection-owned
//! daemon reservation. Only bounded PCM from regular captures goes to a
//! verified local endpoint. No device commands or transcript paths.
#[cfg(all(test, windows))]
mod synthetic_windows;

use super::DaemonClient;
use super::DaemonEndpoint;
use super::DaemonRequest;
use super::DaemonResponse;
use crate::domain::RecordingId;
use crate::live_microphone::Recognition;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::paths::WhisperModelDir;
use crate::phone_runtime::PhoneChunk;
use crate::speech::SpeechEngine;
use eyre::Result;
use eyre::eyre;
use std::sync::mpsc::SyncSender;
use std::sync::mpsc::sync_channel;
use std::thread::JoinHandle;
use std::time::Duration;
use teamy_cancellation::CancellationScope;
use tokio::sync::mpsc;

type Job = (DaemonRequest, SyncSender<Result<DaemonResponse>>);

pub(crate) struct WindowClient {
    tx: Option<mpsc::Sender<Job>>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for WindowClient {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::warn!("Window IPC worker panicked during shutdown.");
        }
    }
}

impl WindowClient {
    pub(crate) fn registered(home: &AppHome, recognition: &Recognition) -> Result<bool> {
        Ok(!recognition.is_monitor_only()
            && !DaemonClient::is_daemon_disabled()
            && DaemonEndpoint::load(home)?.is_some())
    }

    /// An explicit CLI workload may start the normal daemon. Studio connects
    /// only to a host that is already running for its own regular store.
    pub(crate) fn connect(
        home: &AppHome,
        start: Option<&CacheHome>,
        engine: SpeechEngine,
        dir: &WhisperModelDir,
        recognition: &Recognition,
        cuda: CudaWhisperOptions,
        cancellation: &CancellationScope,
    ) -> Result<Option<Self>> {
        cancellation.bail_if_cancelled()?;
        if recognition.is_monitor_only()
            || DaemonClient::is_daemon_disabled()
            || (start.is_none() && DaemonEndpoint::load(home)?.is_none())
        {
            return Ok(None);
        }
        let words = recognition.includes_words();
        let open = DaemonRequest::OpenWindowStream {
            engine: words.then_some(engine),
            cuda: (words && engine == SpeechEngine::Whisper).then(|| cuda.into()),
            model_dir: words.then(|| DaemonClient::caller_path(dir)).transpose()?,
            phone_model_dir: recognition
                .phone_model_dir()
                .map(|path| DaemonClient::caller_path(path.to_path_buf()))
                .transpose()?,
        };
        let home = home.clone();
        let cache = start.cloned();
        let (ready, started) = sync_channel(1);
        let (tx, mut rx) = mpsc::channel::<Job>(1);
        let cancel = cancellation.clone();
        let worker = std::thread::Builder::new()
            .name("live-window-client".into())
            .spawn(move || {
                let result = DaemonClient::block_on(async {
                    let setup = async {
                        let client = match cache {
                            Some(cache) => DaemonClient::connect_for_workload(&home, &cache).await?,
                            None => DaemonClient::connect_if_running(&home).await?,
                        };
                        let Some(mut client) = client else {
                            eyre::ensure!(
                                DaemonEndpoint::load(&home)?.is_none(),
                                "resident daemon is unavailable; retry after it starts or finishes"
                            );
                            return Ok(None);
                        };
                        client.require_speech_selection()?;
                        eyre::ensure!(client.window_pcm, "a current local PCM-capable daemon is required. Finish active work before updating the owner");
                        match client.request_once(&open).await? {
                            DaemonResponse::Ack { .. } => Ok(Some(client)),
                            DaemonResponse::Error { message } => Err(eyre!("{message}")),
                            _ => Err(eyre!("unexpected daemon window reservation response")),
                        }
                    };
                    let connected = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(eyre!("window reservation cancelled")),
                        result = setup => result?,
                    };
                    let Some(mut client) = connected else {
                        let _ = ready.send(Ok(false));
                        return Ok(());
                    };
                    if ready.send(Ok(true)).is_ok() {
                        Self::process_windows(&mut client, &mut rx, &cancel).await?;
                    }
                    Ok(())
                });
                if let Err(error) = result {
                    let _ = ready.try_send(Err(error));
                }
            })?;
        let client = Self {
            tx: Some(tx),
            worker: Some(worker),
        };
        if started.recv()?? {
            Ok(Some(client))
        } else {
            Ok(None)
        }
    }

    async fn process_windows(
        client: &mut DaemonClient,
        rx: &mut mpsc::Receiver<Job>,
        cancel: &CancellationScope,
    ) -> Result<()> {
        // Stop is also the normal way to finish dictation. Give submitted
        // windows a bounded drain, then leave incomplete recordings recoverable.
        let drain = async {
            cancel.cancelled().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        };
        tokio::pin!(drain);
        while let Some((request, response)) = rx.recv().await {
            let outcome = tokio::select! {
                biased;
                () = &mut drain => Err(eyre!("window drain cancelled; unfinished recordings retained")),
                result = client.request_once(&request) => result,
            };
            let failed = outcome.is_err();
            if response.send(outcome).is_err() || failed {
                return Ok(());
            }
        }
        // The reply is sent only after both the reservation and active-count
        // pin are gone. EOF remains a fallback if either process disappears.
        let released = tokio::time::timeout(
            Duration::from_secs(2),
            client.request_once(&DaemonRequest::CloseWindowStream),
        )
        .await;
        if !matches!(released, Ok(Ok(DaemonResponse::Ack { .. }))) {
            tracing::warn!(
                "Window release not confirmed. Check daemon status before switching models."
            );
        }
        Ok(())
    }

    fn ask(&self, request: DaemonRequest) -> Result<DaemonResponse> {
        let (tx, rx) = sync_channel(1);
        self.tx
            .as_ref()
            .ok_or_else(|| eyre!("window stream closed"))?
            .try_send((request, tx))
            .map_err(|error| eyre!("window stream unavailable: {error}"))?;
        match rx.recv()?? {
            DaemonResponse::Error { message } => Err(eyre!("{message}")),
            reply => Ok(reply),
        }
    }

    pub(crate) fn words_pcm(
        &self,
        id: RecordingId,
        pcm: &[f32],
    ) -> Result<crate::workflow::WindowWords> {
        match self.ask(DaemonRequest::RecognizeWindow {
            recording_id: id,
            phonemes: false,
            audio: super::PcmFrame::encode(pcm)?,
        })? {
            DaemonResponse::DecodedWords {
                recording_id,
                result,
            } if recording_id == id => {
                result.validate(pcm.len())?;
                Ok(result)
            }
            _ => Err(eyre!("missing word result for this window")),
        }
    }

    pub(crate) fn phones_pcm(&self, id: RecordingId, pcm: &[f32]) -> Result<Vec<PhoneChunk>> {
        match self.ask(DaemonRequest::RecognizeWindow {
            recording_id: id,
            phonemes: true,
            audio: super::PcmFrame::encode(pcm)?,
        })? {
            DaemonResponse::WindowPhonemes {
                recording_id,
                chunks,
            } if recording_id == id => Ok(chunks),
            _ => Err(eyre!("missing phoneme result for this window")),
        }
    }

    #[cfg(all(test, feature = "tinyasr-cpu"))]
    pub(crate) fn words(&self, id: RecordingId) -> Result<Vec<(u64, String)>> {
        match self.ask(DaemonRequest::WindowWords { recording_id: id })? {
            DaemonResponse::RecordingResult { report }
                if report.recording_id == id.to_string() && !report.cancelled =>
            {
                Ok(report
                    .chunks
                    .into_iter()
                    .map(|c| (c.start_us, c.text))
                    .collect())
            }
            _ => Err(eyre!("missing or cancelled word result for this window")),
        }
    }
}
