use super::ResidentWords;
use super::TranscriptionOptions;
use super::TranscriptionSession;
use super::WordClip;
use crate::domain::ClipPlanKind;
use crate::domain::TimeRange;
use crate::transcription::SpeechPlan;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use facet::Facet;
use teamy_cancellation::CancellationScope;

#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct WindowWords {
    pub duration_us: u64,
    pub plan: ClipPlanKind,
    pub clips: Vec<WordClip>,
}

impl WindowWords {
    /// Remote and local workers obey the same clip and text limits.
    pub(crate) fn validate(&self, samples: usize) -> Result<()> {
        ensure!(
            self.duration_us == u64::try_from(samples)? * 1_000_000 / 16_000,
            "mismatched capture duration"
        );
        ensure!(
            self.clips.len() <= 128,
            "too many speech clips in one window"
        );
        let mut last = 0;
        for clip in &self.clips {
            clip.range.validate()?;
            ensure!(
                last <= clip.range.start_us && clip.range.end_us <= self.duration_us,
                "invalid speech boundaries"
            );
            let ms = (clip.range.end_us - clip.range.start_us).div_ceil(1000);
            ensure!(
                clip.recognition.valid_for(&clip.text, ms),
                "invalid word timing"
            );
            last = clip.range.end_us;
        }
        ensure!(
            facet_json::to_string(self)?.len() <= 256 * 1024,
            "word result exceeds the live window budget"
        );
        Ok(())
    }
}

impl TranscriptionSession {
    /// Run the same VAD, clipping and resident engines as the file workflow.
    /// The caller owns durability. This operation never accepts a file name.
    pub(crate) fn recognize_pcm(
        &mut self,
        samples: &[f32],
        options: &TranscriptionOptions,
        cancellation: Option<&CancellationScope>,
    ) -> Result<WindowWords> {
        ensure!(
            (1..=480_000).contains(&samples.len()) && samples.iter().all(|s| s.is_finite()),
            "expected a finite 16 kHz window up to 30 seconds"
        );
        let mut stop = || cancellation.is_some_and(CancellationScope::is_cancelled);
        ensure!(!stop(), "word recognition cancelled");
        self.activate(options, true, None)?;
        let backend = self
            .backend
            .as_ref()
            .ok_or_else(|| eyre!("word engine unavailable"))?;
        let duration_us = u64::try_from(samples.len())? * 1_000_000 / 16_000;
        let speech = match backend {
            ResidentWords::Whisper(model) => model.plan_pcm(samples, &mut stop)?,
            #[cfg(feature = "tinyasr-cpu")]
            ResidentWords::Tiny(model) => model.plan_pcm(samples, &mut stop)?,
        };
        let (plan, ranges) = match speech {
            SpeechPlan::Unavailable => (
                ClipPlanKind::FixedDuration,
                vec![TimeRange::new(0, duration_us)?],
            ),
            SpeechPlan::Detected {
                ranges,
                weights_sha256,
            } => (ClipPlanKind::VoiceActivity { weights_sha256 }, ranges),
            SpeechPlan::Cancelled => return Err(eyre!("speech detection cancelled")),
        };
        let mut clips = Vec::new();
        for range in ranges {
            ensure!(!stop(), "word recognition cancelled");
            let start = usize::try_from(range.start_us * 16_000 / 1_000_000)?;
            let end = usize::try_from((range.end_us * 16_000).div_ceil(1_000_000))?;
            let audio = samples
                .get(start..end)
                .ok_or_else(|| eyre!("invalid speech boundaries"))?;
            let result = match backend {
                ResidentWords::Whisper(model) => model.decode_pcm(audio, &mut stop)?,
                #[cfg(feature = "tinyasr-cpu")]
                ResidentWords::Tiny(model) => model.decode_pcm(audio, &mut stop)?,
            };
            let recognition = self
                .backend()?
                .recognition_info(&result.words)
                .ok_or_else(|| eyre!("missing recognition provenance"))?;
            clips.push(WordClip {
                range,
                text: result.text,
                recognition,
            });
        }
        let result = WindowWords {
            duration_us,
            plan,
            clips,
        };
        result.validate(samples.len())?;
        Ok(result)
    }
}
