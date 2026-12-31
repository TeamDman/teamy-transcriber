//! Shared, offline word-recognizer selection. Nothing here opens capture or arms a sender.
mod artifact;
mod engine;
mod inventory;
mod package_status;
mod profile;
mod recognition_info;
mod selection;
mod timed_word;
mod whisper_revision;
mod word_offset;
mod word_slot;
pub use recognition_info::RecognitionInfo;
pub(crate) use whisper_revision::record_origin;
pub(crate) use whisper_revision::snapshot_revision;
pub use word_offset::WordOffset;
pub(crate) use word_slot::WordSlot;
#[cfg(feature = "tinyasr-cpu")]
mod comparison;
#[cfg(feature = "tinyasr-cpu")]
mod draft;
#[cfg(feature = "tinyasr-cpu")]
mod preview;
#[cfg(feature = "tinyasr-cpu")]
pub(crate) mod tiny;
use crate::paths::AppHome;
use crate::paths::CacheHome;
#[cfg(feature = "tinyasr-cpu")]
pub use comparison::Comparison;
#[cfg(feature = "tinyasr-cpu")]
pub(crate) use comparison::compare;
#[cfg(feature = "tinyasr-cpu")]
pub(crate) use comparison::validate_comparison;
pub use engine::SpeechEngine;
use eyre::Result;
use eyre::ensure;
pub use inventory::Inventory;
pub use package_status::PackageStatus;
#[cfg(feature = "tinyasr-cpu")]
pub(crate) use preview::Preview;
pub(crate) use profile::Profile;
pub(crate) use selection::Selection;
pub use timed_word::TimedWord;

/// Keep the opt-in measurement output local to each test thread.
#[cfg(all(test, feature = "tinyasr-cpu"))]
pub(crate) fn qualification_trace() -> tracing::subscriber::DefaultGuard {
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("speech_measure=info")
        .with_writer(std::io::stderr)
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_level(false)
        .finish();
    tracing::subscriber::set_default(subscriber)
}

pub(crate) fn inventory(home: &AppHome, cache: &CacheHome) -> Result<Inventory> {
    let selection = Selection::read(home)?;
    Ok(describe(home, cache, &selection, None))
}

fn describe(
    home: &AppHome,
    cache: &CacheHome,
    selection: &Selection,
    check: Option<&Profile>,
) -> Inventory {
    // A corrupt legacy Whisper selection is a diagnostic for Whisper.
    // A separately pinned CPU package must still be inspectable and selectable.
    let packages = [SpeechEngine::Whisper, SpeechEngine::Tinyasr]
        .into_iter()
        .map(|engine| {
            if let Some(candidate) = check.filter(|p| p.engine == engine) {
                return candidate.status();
            }
            match Profile::from_settings(home, cache, selection, engine, None) {
                Ok(profile) => profile.status(),
                Err(error) => PackageStatus {
                    engine,
                    package: engine.label().into(),
                    revision: None,
                    source_revision: None,
                    directory: String::new(),
                    language: selection.language.clone(),
                    device: "unresolved".into(),
                    requested_device: if engine == SpeechEngine::Tinyasr {
                        "cpu"
                    } else {
                        "auto"
                    }
                    .into(),
                    built_in: engine.compiled(),
                    available: false,
                    vad_present: false,
                    error: Some(format!("{error:#}")),
                },
            }
        })
        .collect();
    Inventory {
        schema_version: selection.schema_version,
        selected: selection.engine,
        saved: false,
        packages,
    }
}

/// Validate before changing durable state. No change to existing listeners, capture or CUDA context.
pub(crate) fn configure(
    home: &AppHome,
    cache: &CacheHome,
    engine: SpeechEngine,
    directory: Option<&str>,
    device: Option<&str>,
    revision: Option<&str>,
    save: bool,
) -> Result<Inventory> {
    let previous = Selection::read(home)?;
    let mut profile = Profile::from_settings(home, cache, &previous, engine, directory)?;
    if let Some(device) = device {
        match engine {
            SpeechEngine::Tinyasr => ensure!(device == "cpu", "TinyASR uses --device cpu"),
            SpeechEngine::Whisper => {
                profile.cuda_device = if device == "auto" {
                    None
                } else {
                    Some(
                        device
                            .strip_prefix("cuda:")
                            .ok_or_else(|| eyre::eyre!("Whisper uses cuda:<ordinal> or auto"))?
                            .parse()?,
                    )
                }
            }
        }
    }
    profile.dir = profile
        .dir
        .canonicalize()
        .map_err(|e| eyre::eyre!("{} model folder: {e}", engine.label()))?;
    let mut inventory = describe(home, cache, &previous, Some(&profile));
    let chosen = inventory
        .packages
        .iter()
        .find(|p| p.engine == engine)
        .ok_or_else(|| eyre::eyre!("model missing"))?;
    if let Some(expected) = revision {
        ensure!(
            chosen.revision.as_deref() == Some(expected),
            "model revision mismatch or unknown revision"
        );
    }
    if let Some(error) = &chosen.error {
        eyre::bail!("{error}");
    }
    if save {
        let mut settings = previous.clone();
        settings.engine = engine;
        let path = profile
            .dir
            .to_str()
            .ok_or_else(|| eyre::eyre!("model folder is not UTF-8"))?
            .to_owned();
        match engine {
            SpeechEngine::Whisper => {
                settings.whisper_dir = Some(path);
                settings.whisper_revision.clone_from(&chosen.revision);
                settings.cuda_device = profile.cuda_device;
            }
            SpeechEngine::Tinyasr => settings.tinyasr_dir = Some(path),
        }
        settings.save(home, &previous)?;
        inventory.selected = engine;
        inventory.saved = true;
    }
    Ok(inventory)
}
