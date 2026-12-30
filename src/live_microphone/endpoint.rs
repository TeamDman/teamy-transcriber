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

    pub(super) fn push(&mut self, sample: f32, rate: u32) -> Result<bool> {
        let model = &mut self.model;
        let last_probability = &mut self.last_probability;
        let endpoint = &mut self.endpoint;
        advance_resampler(
            &mut self.window,
            &mut self.used,
            &mut self.phase,
            &mut self.sum,
            sample,
            rate,
            |window| {
                let probability = model
                    .step(window)
                    .map_err(|error| eyre::eyre!(error.to_string()))?;
                *last_probability = Some(probability);
                Ok(endpoint.step(probability))
            },
        )
    }

    pub(super) fn boundary(&mut self) {
        self.endpoint = Endpoint::default();
    }

    /// Reset resampler accumulators and endpoint counters when switching capture streams or sample rates.
    pub(super) fn reset_stream(&mut self) {
        self.window = [0.0; WINDOW];
        self.used = 0;
        self.phase = 0;
        self.sum = 0.0;
        self.endpoint = Endpoint::default();
        self.last_probability = None;
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "bounded weighted PCM average fits f32"
)]
fn advance_resampler(
    window: &mut [f32; WINDOW],
    used: &mut usize,
    phase: &mut u32,
    sum: &mut f64,
    sample: f32,
    rate: u32,
    mut on_window: impl FnMut(&[f32; WINDOW]) -> Result<bool>,
) -> Result<bool> {
    eyre::ensure!(rate > 0, "VAD sample rate must be non-zero");
    if *phase >= rate {
        // Recover safely if a caller switches to a lower sample rate without resetting first.
        *phase = 0;
        *sum = 0.0;
    }
    let clean_sample = if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    // Area-weighted resampling with integer phase preserves timing across
    // arbitrary callback boundaries, including 44.1kHz devices.
    let mut remaining = 16_000_u32;
    let mut submit = false;
    while remaining > 0 {
        let count = remaining.min(rate - *phase);
        *sum += f64::from(clean_sample) * f64::from(count);
        *phase += count;
        remaining -= count;
        if *phase == rate {
            window[*used] = (*sum / f64::from(rate)) as f32;
            *used += 1;
            *phase = 0;
            *sum = 0.0;
            if *used == WINDOW {
                submit |= on_window(window)?;
                *used = 0;
            }
        }
    }
    Ok(submit)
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
    fn resampler_handles_sample_rate_drop_without_u32_underflow() -> Result<()> {
        let mut window = [0.0; WINDOW];
        let mut used = 0;
        let mut phase = 0;
        let mut sum = 0.0;
        let mut completed = 0_usize;

        // Leave phase at 32_000 on a 48_000 Hz stream (2 samples * 16_000).
        advance_resampler(
            &mut window,
            &mut used,
            &mut phase,
            &mut sum,
            0.5,
            48_000,
            |_| {
                completed += 1;
                Ok(false)
            },
        )?;
        advance_resampler(
            &mut window,
            &mut used,
            &mut phase,
            &mut sum,
            0.5,
            48_000,
            |_| {
                completed += 1;
                Ok(false)
            },
        )?;
        assert_eq!(phase, 32_000);

        // Switching directly to a 16_000 Hz or 44_100 Hz stream must not underflow `rate - phase`.
        for _ in 0..WINDOW {
            advance_resampler(
                &mut window,
                &mut used,
                &mut phase,
                &mut sum,
                0.25,
                16_000,
                |buf| {
                    assert!(buf.iter().all(|s| s.is_finite()));
                    completed += 1;
                    Ok(false)
                },
            )?;
        }
        assert!(completed >= 1);
        let _ = advance_resampler(&mut window, &mut used, &mut phase, &mut sum, 0.0, 0, |_| {
            Ok(false)
        })
        .unwrap_err();
        Ok(())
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
