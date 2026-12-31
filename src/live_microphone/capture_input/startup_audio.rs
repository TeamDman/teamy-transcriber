//! A single reader takes ownership at the hotkey. Model setup never owns
//! the device. The worker drains the same bounded queue, including on stop.
use super::CaptureInput;
use super::LiveAudioSource;
use super::LiveTelemetrySink;
use super::SampleSink;
use super::SharedVadLevel;
use crate::daemon::CapturedAudioChunk;
use crate::live_microphone::Activation;
use crate::live_microphone::recovery::CapturePlan;
use crate::live_microphone::recovery::MAX_RATE;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::sync_channel;
use std::thread::JoinHandle;
use teamy_cancellation::CancellationScope;

const PACKETS: usize = 4096;
const SAMPLES: usize = 2_097_152;

struct StartupAudio {
    input: Receiver<CapturedAudioChunk>,
    worker: Option<JoinHandle<Result<()>>>,
    activation: Arc<Activation>,
    fallback: CapturePlan,
    samples: Arc<AtomicUsize>,
    packets: Arc<AtomicUsize>,
}

impl CaptureInput<'static> {
    pub(crate) fn start_at_hotkey(
        self,
        activation: Arc<Activation>,
        telemetry: LiveTelemetrySink,
        fallback: CapturePlan,
    ) -> Result<Self> {
        ensure!(
            self.source == LiveAudioSource::Microphone,
            "expected microphone"
        );
        let (tx, rx) = sync_channel(PACKETS);
        let samples = Arc::new(AtomicUsize::new(0));
        let packets = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&samples);
        let slots = Arc::clone(&packets);
        let clock = Arc::clone(&activation);
        let level = SharedVadLevel::default();
        let vad = level.clone();
        let worker = std::thread::Builder::new()
            .name("studio-dictation-input".into())
            .spawn(move || {
                // Scope admission must still run when F23 is released before
                // this worker is scheduled. An acquired shared lease can
                // already contain the only packet of a short utterance.
                let input = super::CancellationToken::new();
                input.with_scope(|scope| {
                    let linked = input.clone();
                    let _guard = clock.input_stop.register_listener(move |_| {
                        linked.request_cancel("dictation input closed");
                    });
                    let mut deliver = |pcm: &[f32], rate, at| {
                        if pcm.is_empty() {
                            return Ok(());
                        }
                        ensure!(
                            (1..=MAX_RATE).contains(&rate),
                            "unsupported microphone rate"
                        );
                        // Also protect a direct device whose first driver
                        // packet spans the boundary. Shared input has already
                        // applied the same cut before its waveform meter.
                        let skip = super::pre_trigger_frames(Some(clock.boundary), at, rate);
                        if skip >= pcm.len() {
                            return Ok(());
                        }
                        let pcm = &pcm[skip..];
                        let at = at + crate::live_microphone::sample_span_delta(skip, rate)?;
                        let used = count.fetch_add(pcm.len(), Ordering::AcqRel) + pcm.len();
                        let items = slots.fetch_add(1, Ordering::AcqRel) + 1;
                        if used > SAMPLES || items > PACKETS {
                            clock.pressure.store(true, Ordering::Release);
                            return Err(eyre!(
                                "microphone startup queue full. A packet could not be admitted"
                            ));
                        }
                        tx.try_send(CapturedAudioChunk {
                            samples: Arc::from(pcm),
                            sample_rate: rate,
                            captured_at: at,
                        })
                        .map_err(|_dropped| {
                            eyre!("microphone startup queue stopped accepting packets")
                        })?;
                        clock.mark(&clock.first_packet);
                        clock.peak_samples.fetch_max(used, Ordering::Relaxed);
                        if used >= SAMPLES * 3 / 4 || items >= PACKETS * 3 / 4 {
                            clock.pressure.store(true, Ordering::Release);
                            clock.input_stop.request_cancel(
                                "dictation audio buffer reached its high-water mark",
                            );
                        }
                        Ok(())
                    };
                    let result = (self.capture)(&scope, &mut deliver, Some(&telemetry), Some(&vad));
                    clock.input_stop.request_cancel("dictation input ended");
                    result
                })
            })?;
        let reader = StartupAudio {
            input: rx,
            worker: Some(worker),
            activation,
            fallback,
            samples,
            packets,
        };
        let mut wrapped = Self::from_capture(
            LiveAudioSource::Microphone,
            Box::new(move |scope, sink, _, _| reader.drain(scope, sink)),
        );
        wrapped.early_vad = Some(level);
        Ok(wrapped)
    }
}

impl StartupAudio {
    fn drain(mut self, scope: &CancellationScope, sink: &mut SampleSink<'_>) -> Result<()> {
        let stop = self.activation.input_stop.clone();
        let _guard = scope.register_listener(move |_| {
            stop.request_cancel("dictation session stopped");
        });
        if scope.is_cancelled() {
            self.activation
                .input_stop
                .request_cancel("session already stopped");
        }
        while let Ok(packet) = self.input.recv() {
            self.samples
                .fetch_sub(packet.samples.len(), Ordering::AcqRel);
            self.packets.fetch_sub(1, Ordering::AcqRel);
            self.activation.mark(&self.activation.consumed);
            sink(&packet.samples, packet.sample_rate, packet.captured_at)?;
        }
        let result = self.join();
        // Stop switchable playback only after the admitted microphone tail
        // has been handed to the normal recorder and can be finalized.
        scope.request_cancel("dictation microphone drained");
        result?;
        ensure!(
            !self.activation.pressure.load(Ordering::Acquire),
            "dictation paused at the startup memory limit. Admitted audio was drained"
        );
        Ok(())
    }

    fn join(&mut self) -> Result<()> {
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_panic| eyre!("dictation input worker panicked"))??;
        }
        Ok(())
    }

    // If startup fails before the recorder can run, keep the authorized
    // post-hotkey audio with the original library and explicit retry gate.
    fn rescue(&self) -> Result<()> {
        if !(self.fallback.words || self.fallback.phones || self.fallback.keep) {
            return Ok(());
        }
        let mut packets = self.input.try_iter().peekable();
        while let Some(first) = packets.next() {
            let rate = first.sample_rate;
            let mut pcm = first.samples.to_vec();
            let max = usize::try_from(rate)? * 30;
            while packets
                .peek()
                .is_some_and(|p| p.sample_rate == rate && pcm.len() + p.samples.len() <= max)
            {
                if let Some(next) = packets.next() {
                    pcm.extend_from_slice(&next.samples);
                }
            }
            self.fallback
                .admit(LiveAudioSource::Microphone, first.captured_at, rate, pcm)?;
        }
        Ok(())
    }
}

impl Drop for StartupAudio {
    fn drop(&mut self) {
        if self.worker.is_some() {
            self.activation
                .input_stop
                .request_cancel("dictation input released");
            if let Err(error) = self.join() {
                tracing::warn!(%error,"Input stopped during setup");
            }
            if let Err(error) = self.rescue() {
                tracing::error!(%error,"Could not retain all interrupted startup packets");
            }
        }
    }
}
