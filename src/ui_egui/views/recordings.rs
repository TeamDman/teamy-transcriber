//! Retained recording browser with non-blocking background scanning and inline playback.

use super::format_count;
use super::playback_controls;
use crate::domain::RecordingId;
use crate::paths::AppHome;
use crate::storage::RecordingStore;
use crate::ui_egui::audio_player::AudioPlayer;
use crate::ui_egui::theme::StudioTheme;
use chrono::DateTime;
use chrono::Local;
use eframe::egui::Align;
use eframe::egui::Layout;
use eframe::egui::RichText;
use eframe::egui::Ui;
use egui_extras::Column;
use egui_extras::TableBuilder;
use std::fmt::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;
use std::time::SystemTime;

/// One retained WAV recording.
#[derive(Clone, Debug)]
pub struct RecordingEntry {
    pub id: RecordingId,
    pub path: PathBuf,
    pub modified: Option<SystemTime>,
    pub size_bytes: u64,
    pub duration_secs: f32,
}

#[derive(Debug)]
struct ScanOutcome {
    generation: u64,
    entries: Vec<RecordingEntry>,
    skipped_incomplete: usize,
    error: Option<String>,
}

/// State owned by the recordings view.
#[derive(Debug, Default)]
pub struct RecordingsViewState {
    pub entries: Vec<RecordingEntry>,
    pub skipped_incomplete: usize,
    pub error: Option<String>,
    pub scanned: bool,
    pub scanning: bool,
    generation: u64,
    pending_scan: Option<Receiver<ScanOutcome>>,
}

impl RecordingsViewState {
    /// Start an asynchronous background rescan of the retained recordings directory.
    pub fn refresh(&mut self, app_home: &AppHome) {
        self.scanned = true;
        self.scanning = true;
        self.error = None;
        self.generation = self.generation.saturating_add(1);
        let generation = self.generation;
        let root = app_home.clone();
        let (sender, receiver) = mpsc::channel();
        match std::thread::Builder::new()
            .name("studio-recordings-scan".to_owned())
            .spawn(move || {
                let outcome = scan_recordings_dir(&root, generation);
                let _ = sender.send(outcome);
            }) {
            Ok(_) => {
                self.pending_scan = Some(receiver);
            }
            Err(error) => {
                self.scanning = false;
                self.pending_scan = None;
                self.error = Some(format!("could not start recordings scan thread: {error}"));
            }
        }
    }

    /// Poll for completion of an in-flight background scan without blocking the UI.
    pub fn poll_scan(&mut self) -> bool {
        let Some(receiver) = &self.pending_scan else {
            return false;
        };
        match receiver.try_recv() {
            Ok(outcome) => {
                self.pending_scan = None;
                if outcome.generation == self.generation {
                    self.entries = outcome.entries;
                    self.skipped_incomplete = outcome.skipped_incomplete;
                    self.error = outcome.error;
                    self.scanning = false;
                }
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.pending_scan = None;
                self.scanning = false;
                true
            }
        }
    }
}

/// Render the recordings view.
pub fn show(
    ui: &mut Ui,
    state: &mut RecordingsViewState,
    app_home: &AppHome,
    player: &mut AudioPlayer,
) {
    state.poll_scan();
    if !state.scanned {
        state.refresh(app_home);
    }
    if state.scanning {
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    }
    show_toolbar(ui, state, app_home);
    if let Some(error) = &state.error {
        ui.colored_label(StudioTheme::DANGER, error);
    }
    ui.separator();
    if state.entries.is_empty() {
        let message = if state.scanning {
            "Loading recordings..."
        } else {
            "No retained recordings. Start a session with Keep recordings enabled."
        };
        ui.label(RichText::new(message).color(StudioTheme::MUTED));
        return;
    }
    show_recordings_table(ui, &state.entries, player);
}

fn show_toolbar(ui: &mut Ui, state: &mut RecordingsViewState, app_home: &AppHome) {
    ui.horizontal(|ui| {
        let refresh_label = if state.scanning {
            "Scanning..."
        } else {
            "Refresh"
        };
        if ui
            .add_enabled(
                !state.scanning,
                eframe::egui::Button::new(refresh_label).min_size(eframe::egui::vec2(84.0, 22.0)),
            )
            .clicked()
        {
            state.refresh(app_home);
        }
        if ui.button("Open Folder").clicked() {
            let recordings = app_home.join("recordings");
            let target = if recordings.exists() {
                recordings
            } else {
                app_home.to_path_buf()
            };
            if let Err(error) = open::that(&target) {
                state.error = Some(format!("could not open {}: {error}", target.display()));
            }
        }
        if state.scanning {
            ui.spinner();
            ui.label(
                RichText::new("Scanning recordings...")
                    .small()
                    .color(StudioTheme::ACCENT),
            );
        } else {
            let mut summary = format_count(state.entries.len(), "recording", "recordings");
            if state.skipped_incomplete > 0 {
                let _ = write!(
                    summary,
                    " · {} incomplete skipped",
                    state.skipped_incomplete
                );
            }
            ui.label(RichText::new(summary).small().color(StudioTheme::MUTED));
        }
    });
}

fn show_recordings_table(ui: &mut Ui, entries: &[RecordingEntry], player: &mut AudioPlayer) {
    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::initial(92.0).at_least(68.0).clip(true))
        .column(Column::initial(156.0).at_least(110.0).clip(true))
        .column(Column::initial(84.0).at_least(56.0).clip(true))
        .column(Column::initial(84.0).at_least(56.0).clip(true))
        .column(Column::remainder().at_least(140.0).clip(true))
        .column(Column::initial(156.0).at_least(96.0).clip(true))
        .header(20.0, |mut header| {
            for label in ["Recording", "Saved", "Size", "Duration", "Path", "Audio"] {
                header.col(|ui| {
                    ui.strong(RichText::new(label).small());
                });
            }
        })
        .body(|body| {
            body.rows(24.0, entries.len(), |mut row| {
                let Some(entry) = entries.get(row.index()) else {
                    return;
                };
                row.col(|ui| {
                    ui.monospace(
                        RichText::new(short_id(entry.id))
                            .small()
                            .color(StudioTheme::MUTED),
                    );
                });
                row.col(|ui| {
                    ui.monospace(
                        RichText::new(format_modified(entry.modified))
                            .small()
                            .color(StudioTheme::MUTED),
                    );
                });
                row.col(|ui| {
                    ui.monospace(format_bytes(entry.size_bytes));
                });
                row.col(|ui| {
                    ui.monospace(format!("{:5.2}s", entry.duration_secs));
                });
                row.col(|ui| {
                    ui.monospace(
                        RichText::new(entry.path.display().to_string())
                            .small()
                            .color(StudioTheme::MUTED),
                    );
                });
                row.col(|ui| {
                    playback_controls(ui, player, Some(entry.path.as_path()));
                });
            });
        });
}

fn scan_recordings_dir(app_home: &AppHome, generation: u64) -> ScanOutcome {
    let recordings_root = app_home.join("recordings");
    if !recordings_root.exists() {
        return ScanOutcome {
            generation,
            entries: Vec::new(),
            skipped_incomplete: 0,
            error: None,
        };
    }
    let dir_entries = match std::fs::read_dir(&recordings_root) {
        Ok(entries) => entries,
        Err(error) => {
            return ScanOutcome {
                generation,
                entries: Vec::new(),
                skipped_incomplete: 0,
                error: Some(format!(
                    "could not read {}: {error}",
                    recordings_root.display()
                )),
            };
        }
    };

    let store = RecordingStore::new(app_home.as_ref());
    let mut entries = Vec::new();
    let mut skipped_incomplete = 0_usize;

    for dir_entry in dir_entries {
        let Ok(dir_entry) = dir_entry else {
            continue;
        };
        let Ok(file_type) = dir_entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(name) = dir_entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(id) = RecordingId::parse(&name) else {
            continue;
        };
        let Some(wav_path) = resolve_recording_wav_lightweight(&store, id) else {
            skipped_incomplete = skipped_incomplete.saturating_add(1);
            continue;
        };
        let Ok(metadata) = std::fs::metadata(&wav_path) else {
            skipped_incomplete = skipped_incomplete.saturating_add(1);
            continue;
        };
        entries.push(RecordingEntry {
            id,
            duration_secs: wav_duration_secs(&wav_path).unwrap_or(0.0),
            path: wav_path,
            modified: metadata.modified().ok(),
            size_bytes: metadata.len(),
        });
    }

    entries.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.path.cmp(&right.path))
    });

    ScanOutcome {
        generation,
        entries,
        skipped_incomplete,
        error: None,
    }
}

/// Resolve a recording's source WAV path without replaying `events.ndjson`.
///
/// Prefers the materialized `manifest.json` (one small JSON read) and falls
/// back to a direct `source/*.wav` check. Returns `None` for in-flight,
/// deleted, or corrupt directories so one missing GUID never fails the scan.
fn resolve_recording_wav_lightweight(store: &RecordingStore, id: RecordingId) -> Option<PathBuf> {
    if let Ok(recording) = store.load_manifest_summary(id) {
        let path = PathBuf::from(&recording.source.path);
        if path.is_file() {
            return Some(path);
        }
        return None;
    }
    let source_dir = store.recording_dir(id).join("source");
    let entries = std::fs::read_dir(source_dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
            && path.is_file()
        {
            return Some(path);
        }
    }
    None
}

fn short_id(id: RecordingId) -> String {
    id.to_string().chars().take(8).collect()
}

fn format_modified(modified: Option<SystemTime>) -> String {
    modified.map_or_else(
        || "unknown".to_owned(),
        |time| {
            DateTime::<Local>::from(time)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        },
    )
}

fn format_bytes(bytes: u64) -> String {
    #[expect(
        clippy::cast_precision_loss,
        reason = "file sizes are displayed with one decimal place"
    )]
    let kilobytes = bytes as f32 / 1024.0;
    if kilobytes >= 1024.0 {
        format!("{:.1} MB", kilobytes / 1024.0)
    } else {
        format!("{kilobytes:.1} KB")
    }
}

/// Duration of a WAV file in seconds (reads header metadata only).
#[must_use]
pub fn wav_duration_secs(path: &Path) -> Option<f32> {
    let reader = hound::WavReader::open(path).ok()?;
    let spec = reader.spec();
    if spec.sample_rate == 0 {
        return None;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "audio durations are displayed as f32 seconds"
    )]
    let seconds = reader.duration() as f32 / spec.sample_rate as f32;
    Some(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::AppState;
    use crate::domain::AssetKind;
    use crate::domain::Command;
    use crate::domain::SourceAsset;

    fn write_test_wav(path: &Path, frames: usize, rate: u32) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for _ in 0..frames {
            writer.write_sample(0_i16).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn byte_formatting_switches_to_megabytes() {
        assert_eq!(format_bytes(512), "0.5 KB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MB");
    }

    #[test]
    fn wav_duration_reads_a_generated_file() {
        let path =
            std::env::temp_dir().join(format!("studio-duration-{}.wav", uuid::Uuid::new_v4()));
        write_test_wav(&path, 4_000, 8_000);
        let duration = wav_duration_secs(&path).unwrap();
        assert!((duration - 0.5).abs() < f32::EPSILON);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn background_scan_skips_missing_and_corrupt_guids_without_failing() {
        let root = std::env::temp_dir().join(format!(
            "studio-recordings-resilient-{}",
            uuid::Uuid::new_v4()
        ));
        let app_home = AppHome(root.clone());
        let store = RecordingStore::new(&root);

        // 1. Valid persisted recording with manifest + WAV.
        let valid_id = RecordingId::new();
        let wav_path = store.recording_dir(valid_id).join("source/microphone.wav");
        write_test_wav(&wav_path, 8_000, 8_000);
        let mut state = AppState::new();
        store
            .apply_command(
                &mut state,
                Command::CreateRecording {
                    recording_id: valid_id,
                    source: SourceAsset::new(AssetKind::MicrophoneRecording, &wav_path).unwrap(),
                },
            )
            .unwrap();

        // 2. Empty/in-flight GUID directory (no manifest, no events, no WAV).
        let empty_id = RecordingId::new();
        std::fs::create_dir_all(store.recording_dir(empty_id)).unwrap();

        // 3. Corrupt manifest GUID directory.
        let corrupt_id = RecordingId::new();
        std::fs::create_dir_all(store.recording_dir(corrupt_id)).unwrap();
        std::fs::write(store.manifest_path(corrupt_id), "{not valid json").unwrap();

        // Test asynchronous background scan flow.
        let mut view = RecordingsViewState::default();
        view.refresh(&app_home);
        assert!(view.scanning);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while view.scanning && std::time::Instant::now() < deadline {
            view.poll_scan();
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(!view.scanning);
        assert_eq!(view.error, None);
        assert_eq!(view.entries.len(), 1);
        assert_eq!(view.entries[0].id, valid_id);
        assert!((view.entries[0].duration_secs - 1.0).abs() < f32::EPSILON);
        assert_eq!(view.skipped_incomplete, 2);

        let _ = std::fs::remove_dir_all(&root);
    }
}
