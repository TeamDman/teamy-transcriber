//! Preserve a Hugging Face snapshot identity across model preparation.
//! A revision is lineage metadata, not a signature for arbitrary local packages.
use eyre::Result;
use sha2::Digest;
use sha2::Sha256;
use std::fs::File;
use std::io::Read;
use std::path::Path;

const ORIGIN: &str = "source-revision.txt";
const SMALL: &str = "973afd24965f72e36ca33b3055d56a652f456b4d";

fn revision_id(name: &str) -> Option<String> {
    (name.len() == 40 && name.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| name.to_ascii_lowercase())
}

pub(crate) fn snapshot_revision(dir: &Path) -> Option<String> {
    if dir
        .parent()
        .is_some_and(|folder| folder.ends_with("snapshots"))
        && let Some(rev) = dir
            .file_name()
            .and_then(|v| v.to_str())
            .and_then(revision_id)
    {
        return Some(rev);
    }
    let mut value = String::new();
    let path = dir.join(ORIGIN);
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 42 {
        return None;
    }
    let file = File::open(path).ok()?;
    file.take(42).read_to_string(&mut value).ok()?;
    revision_id(value.trim())
}

/// Only run at explicit preparation time. A manually downloaded snapshot
/// lacks the cache layout. Identify the tested small package from its exact
/// files. Do not guess a revision from architecture, file size or folder name.
fn official_small(output: &Path) -> Result<bool> {
    for (name, length, digest) in [
        (
            "config.json",
            1967,
            "e6a2b489da1b5aed65a8eb8d1e7466fa867ad5643a8bc138ba708bd56b2875c4",
        ),
        (
            "generation_config.json",
            3868,
            "71565b8ef50d0bf7a1193ed4bbed195b94e70c18894d81bba2f1233dcec3ab53",
        ),
        (
            "tokenizer.json",
            2_480_466,
            "27fc476bfe7f17299480be2273fc0608e4d5a99aba2ab5dec5374b4482d1a566",
        ),
        (
            "model.safetensors",
            966_995_080,
            "1d7734884874f1a1513ed9aa760a4f8e97aaa02fd6d93a3a85d27b2ae9ca596b",
        ),
    ] {
        let file = output.join(name);
        if !file.try_exists()? || file.metadata()?.len() != length {
            return Ok(false);
        }
        let mut hash = Sha256::new();
        let mut reader = File::open(file)?;
        let mut buffer = vec![0; 256 * 1024];
        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        if format!("{:x}", hash.finalize()) != digest {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn record_origin(source: &Path, output: &Path) -> Result<()> {
    if let Some(revision) = snapshot_revision(source) {
        std::fs::write(output.join(ORIGIN), revision)?;
    } else if official_small(output)? {
        std::fs::write(output.join(ORIGIN), SMALL)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_replaced_whisper_package_is_never_a_silent_switch() -> Result<()> {
        use crate::paths::AppHome;
        use crate::paths::CacheHome;
        use crate::speech::Profile;
        use crate::speech::Selection;
        use crate::speech::SpeechEngine;
        let tmp = tempfile::tempdir()?;
        let home = AppHome(tmp.path().join("app"));
        let cache = CacheHome(tmp.path().join("cache"));
        let model = tmp.path().join("local");
        std::fs::create_dir(&model)?;
        std::fs::write(model.join(ORIGIN), SMALL)?;
        let stored = Selection {
            whisper_dir: Some(model.display().to_string()),
            whisper_revision: Some(SMALL.to_owned()),
            ..Selection::default()
        };
        let selected = Profile::from_settings(&home, &cache, &stored, SpeechEngine::Whisper, None)?;
        assert_eq!(selected.revision().as_deref(), Some(SMALL));
        std::fs::write(model.join(ORIGIN), "a".repeat(40))?;
        assert!(
            selected
                .validate()
                .unwrap_err()
                .to_string()
                .contains("revision changed")
        );
        std::fs::remove_file(model.join(ORIGIN))?;
        assert!(
            selected
                .validate()
                .unwrap_err()
                .to_string()
                .contains("revision changed")
        );
        Ok(())
    }

    #[test]
    fn revision_survives_copy_but_is_never_guessed_from_a_local_name() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let local = root.join("small");
        std::fs::create_dir(&local)?;
        record_origin(&root.join(SMALL), &local)?;
        assert_eq!(snapshot_revision(&local), None);
        record_origin(&root.join("snapshots").join(SMALL), &local)?;
        assert_eq!(snapshot_revision(&local).as_deref(), Some(SMALL));
        std::fs::write(local.join(ORIGIN), "invalid")?;
        assert_eq!(snapshot_revision(&local), None);
        Ok(())
    }
}
