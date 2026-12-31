use super::Entry;
use super::Preview;
use crate::composition::MESSAGE_SUFFIX;
use crate::paths::AppHome;
use crate::ui_egui::studio_settings::StudioSettings;
use crate::ui_egui::transcript_directory::TranscriptDirectory;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TranscriptFolder {
    pub path: PathBuf,
    private_root: Option<PathBuf>,
    create_default: bool,
}

impl TranscriptFolder {
    pub fn configured(home: &AppHome) -> Result<Self> {
        let settings = StudioSettings::load(home)?;
        Self::resolve(home, &settings.transcript_directory, settings.private)
    }

    pub fn resolve(home: &AppHome, directory: &TranscriptDirectory, private: bool) -> Result<Self> {
        ensure!(!private, "Private mode uses the separate Private library");
        let path = match directory {
            TranscriptDirectory::Default => home.file_path("transcripts"),
            TranscriptDirectory::Custom(path) => path.clone(),
        };
        let private_root = home.join("private");
        ensure!(
            path.is_absolute()
                && !path.starts_with(&private_root)
                && !path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
            "Choose an absolute non-private transcript folder"
        );
        Ok(Self {
            path,
            private_root: Some(private_root),
            create_default: matches!(directory, TranscriptDirectory::Default),
        })
    }

    pub fn fixture(path: PathBuf) -> Self {
        Self {
            path,
            private_root: None,
            create_default: false,
        }
    }

    /// Check actual directory identity on the I/O worker, including aliases and
    /// junctions. Never create a missing custom directory or fall back elsewhere.
    pub fn validate(&self, writing: bool) -> Result<()> {
        if self.create_default && writing {
            fs::create_dir_all(&self.path)?;
        }
        if self.create_default && !writing && !self.path.try_exists()? {
            return Ok(());
        }
        ensure!(
            self.path.is_dir(),
            "Configured transcript folder unavailable"
        );
        if let Some(private) = &self.private_root
            && private.try_exists()?
        {
            let real = self.path.canonicalize()?;
            let excluded = private.canonicalize()?;
            ensure!(
                !real.starts_with(&excluded),
                "Use the Private library for private sessions"
            );
            #[cfg(windows)]
            ensure!(
                !real
                    .ancestors()
                    .any(|a| a.as_os_str().eq_ignore_ascii_case(excluded.as_os_str())),
                "Use the Private library for private sessions"
            );
        }
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<Entry>> {
        self.index(None)
    }

    fn index(&self, requested: Option<&str>) -> Result<Vec<Entry>> {
        self.validate(false)?;
        let dir = match fs::read_dir(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            other => other?,
        };
        let mut rows = BTreeMap::<String, Entry>::new();
        for item in dir {
            let item = item?;
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            let path = item.path();
            let id = if let Some(stem) = name
                .strip_suffix(".plain.txt")
                .or_else(|| name.strip_suffix(".detailed.ndjson"))
            {
                if stem.is_empty() || stem.contains(':') {
                    continue;
                }
                stem.to_owned()
            } else if let Some(stem) = name.strip_suffix(MESSAGE_SUFFIX) {
                if Uuid::parse_str(stem).is_err() {
                    continue;
                }
                format!("message:{stem}")
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    matches!(ext.to_ascii_lowercase().as_str(), "txt" | "ndjson" | "md")
                })
            {
                format!("file:{name}")
            } else {
                continue;
            };
            if requested.is_some_and(|wanted| id != wanted) {
                continue;
            }
            match super::regular(&path) {
                Ok(true) => {}
                Err(error) if requested.is_some() => return Err(error),
                Ok(false) | Err(_) => continue,
            }
            let row = rows.entry(id.clone()).or_insert_with(|| Entry {
                id,
                ..Entry::default()
            });
            if row.record(&path).is_err() {
                row.state = "Unavailable".into();
            }
            if name.ends_with(MESSAGE_SUFFIX) {
                row.message = Some(path);
            } else if name.to_ascii_lowercase().ends_with(".ndjson") {
                row.detailed = Some(path);
            } else {
                row.plain = Some(path);
            }
        }
        let mut entries: Vec<_> = rows.into_values().collect();
        for row in &mut entries {
            if row.state.is_empty() {
                row.state = row.classify(&self.path).unwrap_or("Unavailable").into();
            }
        }
        entries.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.id.cmp(&a.id)));
        Ok(entries)
    }

    pub fn entry(&self, id: &str) -> Result<Entry> {
        self.index(Some(id))?
            .into_iter()
            .next()
            .ok_or_else(|| eyre!("Unknown History ID. Refresh history list."))
    }

    pub fn select(&self, id: &str) -> Result<Preview> {
        Preview::load(&self.path, self.entry(id)?)
    }
}
