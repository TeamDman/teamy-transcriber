//! Retained recording browser with inline playback.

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
use std::path::Path;
use std::path::PathBuf;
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

/// State owned by one recordings tab.
#[derive(Debug, Default)]
pub struct RecordingsTabState {
    pub entries: Vec<RecordingEntry>,
    pub error: Option<String>,
    pub scanned: bool,
}

impl RecordingsTabState {
    /// Rescan the application's retained recordings directory.
    pub fn refresh(&mut self, app_home: &AppHome) {
        self.scanned = true;
        self.error = None;
        self.entries.clear();
        let store = RecordingStore::new(app_home.as_ref());
        let recordings = match store.list_recordings() {
            Ok(recordings) => recordings,
            Err(error) => {
                self.error = Some(format!("{error}"));
                return;
            }
        };
        for recording in recordings {
            let path = PathBuf::from(&recording.source.path);
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            self.entries.push(RecordingEntry {
                id: recording.id,
                duration_secs: wav_duration_secs(&path).unwrap_or(0.0),
                path,
                modified: metadata.modified().ok(),
                size_bytes: metadata.len(),
            });
        }
        self.entries.sort_by(|left, right| {
            right
                .modified
                .cmp(&left.modified)
                .then_with(|| left.path.cmp(&right.path))
        });
    }
}

/// Render one recordings tab.
pub fn show(
    ui: &mut Ui,
    state: &mut RecordingsTabState,
    app_home: &AppHome,
    player: &mut AudioPlayer,
) {
    if !state.scanned {
        state.refresh(app_home);
    }
    ui.horizontal(|ui| {
        if ui.button("Refresh").clicked() {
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
        ui.label(
            RichText::new(format!("{} retained recording(s)", state.entries.len()))
                .small()
                .color(StudioTheme::MUTED),
        );
    });
    if let Some(error) = &state.error {
        ui.colored_label(StudioTheme::DANGER, error);
    }
    ui.separator();
    if state.entries.is_empty() {
        ui.label(
            RichText::new("No retained recordings. Start a session with Keep Recording enabled.")
                .color(StudioTheme::MUTED),
        );
        return;
    }
    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::exact(90.0))
        .column(Column::exact(150.0))
        .column(Column::exact(80.0))
        .column(Column::exact(80.0))
        .column(Column::remainder().at_least(120.0))
        .column(Column::exact(150.0))
        .header(20.0, |mut header| {
            for label in ["Recording", "Saved", "Size", "Duration", "Path", "Audio"] {
                header.col(|ui| {
                    ui.strong(RichText::new(label).small());
                });
            }
        })
        .body(|body| {
            body.rows(24.0, state.entries.len(), |mut row| {
                let Some(entry) = state.entries.get(row.index()) else {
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
                    ui.monospace(format!("{:.2}s", entry.duration_secs));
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

/// Duration of a WAV file in seconds.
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

    #[test]
    fn byte_formatting_switches_to_megabytes() {
        assert_eq!(format_bytes(512), "0.5 KB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MB");
    }

    #[test]
    fn wav_duration_reads_a_generated_file() {
        let path =
            std::env::temp_dir().join(format!("studio-duration-{}.wav", uuid::Uuid::new_v4()));
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 8_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..4_000 {
            writer.write_sample(0_i16).unwrap();
        }
        writer.finalize().unwrap();
        let duration = wav_duration_secs(&path).unwrap();
        assert!((duration - 0.5).abs() < f32::EPSILON);
        let _ = std::fs::remove_file(path);
    }
}
