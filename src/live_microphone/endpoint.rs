//! Streaming Silero endpointing. Preserve native-rate PCM; resample only detector input.
use crate::native_whisper::speech::DIRECTORY as SPEECH_MODEL_DIRECTORY;
use crate::native_whisper::speech::load_with_progress as load_speech_model_with_progress;
use crate::paths::WhisperModelDir;
use eyre::Context;
use eyre::Result;
use teamy_whisper_native::vad::Silero;
use teamy_whisper_native::vad::WINDOW;

pub(super) struct Detector {
    model: Silero,
    window: [f32; WINDOW],
    used: usize,
    phase: u32,
    sum: f64,
    endpoint: Endpoint,
    last_probability: Option<f32>,
}

#[derive(Default)]
struct Endpoint {
    confirmed_speech: usize,
    soft_speech: usize,
    silence: usize,
}

impl Endpoint {
    fn step(&mut self, probability: f32) -> bool {
        if probability >= 0.5 {
            self.confirmed_speech += 1;
            self.soft_speech += 1;
            self.silence = 0;
        } else if probability >= 0.35 {
            self.soft_speech += 1;
            self.silence = 0;
        } else if self.soft_speech > 0 {
            self.silence += 1;
        } else {
            self.silence = 0;
        }
        // 96ms of confirmed speech followed by 320ms of quiet.
        self.confirmed_speech >= 3 && self.silence >= 10
    }

    const fn should_buffer(&self) -> bool {
        self.soft_speech > 0
    }

    const fn has_speech(&self) -> bool {
        self.confirmed_speech > 0
    }

    /// Brief sub-96ms acoustic blip followed by 480ms of quiet.
    const fn is_stale_noise_blip(&self) -> bool {
        self.soft_speech > 0 && self.confirmed_speech < 3 && self.silence >= 15
    }
}

impl Detector {
    #[cfg(test)]
    pub(super) fn load(model_dir: &WhisperModelDir) -> Result<Option<Self>> {
        Self::load_with_progress(model_dir, &mut |_, _| {})
    }

    pub(super) fn load_with_progress(
        model_dir: &WhisperModelDir,
        on_progress: &mut dyn FnMut(f32, &'static str),
    ) -> Result<Option<Self>> {
        let path = model_dir.join(SPEECH_MODEL_DIRECTORY);
        if !path.exists() {
            tracing::info!("Selected model has no VAD; using fixed maximum windows.");
            return Ok(None);
        }
        let (model, _) = load_speech_model_with_progress(&path, on_progress)
            .wrap_err("loading live audio VAD")?;
        Ok(Some(Self::new(model)))
    }

    pub(super) fn new_stream(&self) -> Self {
        Self::new(self.model.new_stream())
    }

    fn new(model: Silero) -> Self {
        Self {
            model,
            window: [0.; WINDOW],
            used: 0,
            phase: 0,
            sum: 0.,
            endpoint: Endpoint::default(),
            last_probability: None,
        }
    }

    pub(super) const fn last_probability(&self) -> Option<f32> {
        self.last_probability
    }

    pub(super) const fn should_buffer_speech(&self) -> bool {
        self.endpoint.should_buffer()
    }

    pub(super) const fn has_speech(&self) -> bool {
        self.endpoint.has_speech()
    }

    pub(super) const fn is_stale_noise_blip(&self) -> bool {
        self.endpoint.is_stale_noise_blip()
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "bounded weighted PCM average fits f32"
    )]
    pub(super) fn push(&mut self, sample: f32, rate: u32) -> Result<bool> {
        // Area-weighted resampling with integer phase preserves timing across
        // arbitrary callback boundaries, including 44.1kHz devices.
        let mut remaining = 16000;
        let mut submit = false;
        while remaining > 0 {
            let count = remaining.min(rate - self.phase);
            self.sum += f64::from(sample.clamp(-1., 1.)) * f64::from(count);
            self.phase += count;
            remaining -= count;
            if self.phase == rate {
                self.window[self.used] = (self.sum / f64::from(rate)) as f32;
                self.used += 1;
                self.phase = 0;
                self.sum = 0.;
                if self.used == WINDOW {
                    let probability = self
                        .model
                        .step(&self.window)
                        .map_err(|error| eyre::eyre!(error.to_string()))?;
                    self.last_probability = Some(probability);
                    submit |= self.endpoint.step(probability);
                    self.used = 0;
                }
            }
        }
        Ok(submit)
    }

    pub(super) fn boundary(&mut self) {
        self.endpoint = Endpoint::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    #[test]
    fn submits_only_after_speech_and_a_sustained_pause() {
        let mut endpoint = Endpoint::default();
        for _ in 0..100 {
            assert!(!endpoint.step(0.));
        }
        for _ in 0..3 {
            assert!(!endpoint.step(0.9));
        }
        for _ in 0..9 {
            assert!(!endpoint.step(0.1));
        }
        assert!(!endpoint.step(0.9)); // brief pause must not split the utterance
        for _ in 0..9 {
            assert!(!endpoint.step(0.1));
        }
        assert!(endpoint.step(0.1));
    }

    #[test]
    fn brief_noise_blip_is_flagged_as_stale_without_endpointing() {
        let mut endpoint = Endpoint::default();
        assert!(!endpoint.should_buffer());
        assert!(!endpoint.step(0.4));
        assert!(endpoint.should_buffer());
        assert!(!endpoint.has_speech());
        for _ in 0..14 {
            assert!(!endpoint.step(0.05));
            assert!(!endpoint.is_stale_noise_blip());
        }
        assert!(!endpoint.step(0.05));
        assert!(endpoint.is_stale_noise_blip());
    }
    #[test]
    #[ignore = "requires TEST_MODEL with prepared Silero weights"]
    fn detector_resampling_preserves_time_for_microphone_rates() -> Result<()> {
        let model = WhisperModelDir::from(PathBuf::from(std::env::var("TEST_MODEL")?));
        let detector = Detector::load(&model)?.expect("fixture must include VAD");
        for rate in [8000, 16000, 44100, 48000] {
            let mut detector = detector.new_stream();
            for _ in 0..rate {
                assert!(!detector.push(0., rate)?);
            }
            assert_eq!(detector.used, 16000 % WINDOW);
            assert_eq!(detector.phase, 0);
            assert!(detector.sum.abs() < f64::EPSILON);
        }
        Ok(())
    }
}
