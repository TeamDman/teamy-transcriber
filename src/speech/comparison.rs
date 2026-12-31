use super::TimedWord;
use super::artifact::TINY_REV;
use super::artifact::TINY_SOURCE;
use super::draft::Draft;
use super::tiny::TinyModel;
use super::tiny::text;
use super::tiny::timed;
use crate::transcription::read_normalized_wav;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use std::path::Path;
use std::time::Instant;
use teamy_cancellation::CancellationScope;
use tinyasr::Options;
use tinyasr::Session;

/// Isolated offline diagnostic. No recording manifest, journal, sidecar, clipboard or delivery.
#[derive(Clone, Debug, Facet, PartialEq, Eq)]
pub struct Comparison {
    pub revision: String,
    pub source_revision: String,
    pub audio_ms: u64,
    pub glossary_phrases: usize,
    pub load_ms: u64,
    /// The actual Studio first pass on the first <=30 seconds before padding or a final decode.
    pub preview_text: String,
    pub preview_audio_ms: u64,
    pub preview_ms: u64,
    pub first_preview_audio_ms: Option<u64>,
    pub preview_updates: usize,
    pub streaming_ms: u64,
    pub first_partial_audio_ms: Option<u64>,
    pub first_partial_compute_ms: Option<u64>,
    pub partial_updates: usize,
    pub corrected_updates: usize,
    pub last_preview: String,
    pub streaming_text: String,
    pub streaming_words: Vec<TimedWord>,
    pub file_ms: u64,
    pub final_text: String,
    pub final_words: Vec<TimedWord>,
}

pub(crate) fn validate_comparison(audio: &Path, glossary: Option<&str>) -> Result<()> {
    let meta = audio.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 6_000_000,
        "comparison requires a regular WAV up to 90 seconds"
    );
    let wav = hound::WavReader::open(audio)?;
    ensure!(
        wav.spec().sample_rate == 16_000
            && wav.spec().channels == 1
            && wav.duration() <= 90 * 16_000,
        "comparison requires a 16 kHz mono WAV up to 90 seconds"
    );
    if let Some(value) = glossary {
        ensure!(
            value.len() <= 1024
                && value.split(',').count() <= 32
                && value.split(',').all(|s| !s.trim().is_empty()
                    && s.len() <= 100
                    && !s.chars().any(char::is_control)),
            "choose 1 to 32 short comma-separated phrases"
        );
    }
    Ok(())
}

fn comparison_samples(audio: &Path) -> Result<Vec<f32>> {
    let mut samples = read_normalized_wav(audio)?;
    ensure!(
        !samples.is_empty()
            && samples.len() <= 90 * 16_000
            && samples.iter().all(|x| x.is_finite()),
        "empty, oversized or invalid comparison WAV"
    );
    for sample in &mut samples {
        *sample = sample.clamp(-1.0, 1.0);
    }
    Ok(samples)
}

pub(crate) fn compare(
    model: &TinyModel,
    load_ms: u64,
    audio: &Path,
    glossary: Option<&str>,
    cancel: &CancellationScope,
) -> Result<Comparison> {
    validate_comparison(audio, glossary)?;
    cancel.bail_if_cancelled()?;
    let samples = comparison_samples(audio)?;
    let started = Instant::now();
    let preview = &samples[..samples.len().min(30 * 16_000)];
    let mut preview_text = String::new();
    let mut preview_updates = 0;
    let mut first_preview_audio_ms = None;
    {
        let mut decode = model
            .models
            .live_preview("en")
            .map_err(|e| eyre::eyre!("{e}"))?;
        for (i, block) in preview.chunks(512).enumerate() {
            cancel.bail_if_cancelled()?;
            if let Some(text) = decode(block)
                && !text.is_empty()
                && text != preview_text
            {
                first_preview_audio_ms.get_or_insert(u64::try_from((i * 512 + block.len()) / 16)?);
                preview_text = text;
                preview_updates += 1;
            }
        }
    }
    let preview_ms = u64::try_from(started.elapsed().as_millis())?;
    let mut last_preview = String::new();
    let mut partial_updates = 0;
    let mut corrected_updates = 0;
    let mut first_partial_audio_ms = None;
    let mut first_partial_compute_ms = None;
    let mut draft = Draft::default();
    let started = Instant::now();
    let mut session = Session::new(
        &model.models,
        "en",
        Options {
            low_cpu: true,
            ..Options::default()
        },
    )
    .map_err(|e| eyre::eyre!("{e}"))?;
    let phrases = glossary
        .into_iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .collect::<Vec<_>>();
    session.set_context_phrases(&phrases, tinyasr::DEFAULT_CONTEXT_SCORE);
    for (i, block) in samples.chunks(512).enumerate() {
        cancel.bail_if_cancelled()?;
        for event in session.push(block) {
            let partial = matches!(event, tinyasr::Event::Partial { .. });
            draft.apply(event);
            if partial {
                let update = draft.current();
                if !update.is_empty() && update != last_preview {
                    first_partial_audio_ms
                        .get_or_insert(u64::try_from((i * 512 + block.len()) / 16)?);
                    first_partial_compute_ms
                        .get_or_insert(u64::try_from(started.elapsed().as_millis())?);
                    partial_updates += 1;
                    if !update.starts_with(&last_preview) {
                        corrected_updates += 1;
                    }
                    last_preview = update;
                }
            }
        }
    }
    for event in session.finish() {
        draft.apply(event);
    }
    let streaming_ms = u64::try_from(started.elapsed().as_millis())?;
    let started = Instant::now();
    let words = model
        .decode(&samples, &mut || cancel.is_cancelled())?
        .ok_or_else(|| eyre::eyre!("comparison cancelled"))?;
    Ok(Comparison {
        revision: TINY_REV.into(),
        source_revision: TINY_SOURCE.into(),
        glossary_phrases: phrases.len(),
        audio_ms: u64::try_from(samples.len() / 16)?,
        load_ms,
        preview_text,
        preview_audio_ms: u64::try_from(preview.len() / 16)?,
        preview_ms,
        first_preview_audio_ms,
        preview_updates,
        streaming_ms,
        first_partial_audio_ms,
        first_partial_compute_ms,
        partial_updates,
        corrected_updates,
        last_preview,
        streaming_text: text(&draft.committed),
        streaming_words: timed(&draft.committed, samples.len()),
        file_ms: u64::try_from(started.elapsed().as_millis())?,
        final_text: text(&words),
        final_words: timed(&words, samples.len()),
    })
}
