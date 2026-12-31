//! Studio Private recordings/transcripts viewer and `teamy-mover` cleanup planner.

use super::recordings;
use super::recordings::RecordingsViewState;
use crate::paths::AppHome;
use crate::ui_egui::audio_player::AudioPlayer;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Button;
use eframe::egui::Label;
use eframe::egui::Ui;
use eframe::egui::Window;
use std::fs;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CLEANUP_PLAN_FILENAME: &str = "private-cleanup.plan.json";
const MAX_JOURNAL_VIEW_BYTES: usize = 2 * 1024 * 1024;

type JournalLoader = JoinHandle<Result<Option<(String, String)>, String>>;

#[derive(Debug, Default)]
pub(crate) struct PrivateLibrary {
    pub(crate) selected: bool,
    audio: RecordingsViewState,
    journal: Option<(String, String)>,
    journal_loader: Option<JournalLoader>,
    message: String,
    planning: Option<JoinHandle<Result<PathBuf, String>>>,
    plan: Option<PathBuf>,
}

fn plan_cleanup(home: &AppHome) -> Result<PathBuf, String> {
    let root = home.join("private");
    if !root.is_dir() {
        return Err("No private folder available for planning.".into());
    }
    let path = home.join(CLEANUP_PLAN_FILENAME);
    if path.exists() {
        let _removed = fs::remove_file(&path);
    }
    let mut command = Command::new("teamy-mover");
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let output = command
        .args(["delete", "plan", "--root"])
        .arg(&root)
        .arg("--plan-file")
        .arg(&path)
        .args(["--mode", "recycle-bin"])
        .output()
        .map_err(|error| format!("Cannot run teamy-mover: {error}"))?;
    if !output.status.success() || !path.is_file() {
        return Err(format!(
            "Planning failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(path)
}

fn pick_and_load_private_journal(dir: PathBuf) -> Result<Option<(String, String)>, String> {
    let Some(path) = rfd::FileDialog::new()
        .set_directory(dir)
        .add_filter("Transcript", &["txt", "ndjson", "md"])
        .pick_file()
    else {
        return Ok(None);
    };
    let bytes = fs::read(&path).map_err(|error| error.to_string())?;
    let mut text = if bytes.len() > MAX_JOURNAL_VIEW_BYTES {
        let truncated = String::from_utf8_lossy(&bytes[..MAX_JOURNAL_VIEW_BYTES]).into_owned();
        format!(
            "{truncated}\n\n[Preview truncated at {} MiB; open the file directly to read the rest.]",
            MAX_JOURNAL_VIEW_BYTES / (1024 * 1024)
        )
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    if text.is_empty() {
        text.push_str("(Empty transcript file)");
    }
    Ok(Some((path.display().to_string(), text)))
}

impl PrivateLibrary {
    fn poll_workers(&mut self, ui: &Ui) {
        if let Some(worker) = self.planning.take() {
            if worker.is_finished() {
                match worker
                    .join()
                    .unwrap_or_else(|_| Err("Planner stopped unexpectedly".into()))
                {
                    Ok(path) => self.plan = Some(path),
                    Err(error) => self.message = error,
                }
            } else {
                self.planning = Some(worker);
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
        }
        if let Some(worker) = self.journal_loader.take() {
            if worker.is_finished() {
                match worker
                    .join()
                    .unwrap_or_else(|_| Err("Transcript reader stopped unexpectedly".into()))
                {
                    Ok(Some(loaded)) => {
                        self.message.clear();
                        self.journal = Some(loaded);
                    }
                    Ok(None) => {}
                    Err(error) => self.message = error,
                }
            } else {
                self.journal_loader = Some(worker);
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
        }
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        home: &AppHome,
        player: &mut AudioPlayer,
        session: &mut SessionController,
    ) -> bool {
        let running = session.is_running()
            || session.recovery_busy()
            || session.recovery(true).snapshot().unsaved();
        let colors = StudioTheme::for_ui(ui);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.selected, false, "Regular");
            ui.selectable_value(&mut self.selected, true, "Private");
        });
        if !self.selected {
            self.journal = None;
            session.clear_recovery_result(true);
            return false;
        }
        let private = AppHome(home.join("private"));
        ui.label(format!("{} · Unencrypted local files", private.display()));
        self.poll_workers(ui);
        ui.horizontal_wrapped(|ui| {
            let reading = self.journal_loader.is_some();
            if ui
                .add_enabled(!reading, Button::new("Read private transcript…"))
                .clicked()
            {
                let dir = private.join("transcripts");
                if dir.is_dir() {
                    self.message.clear();
                    self.journal_loader =
                        Some(thread::spawn(move || pick_and_load_private_journal(dir)));
                } else {
                    self.message = "No saved private transcripts yet.".into();
                }
            }
            let planning = self.planning.is_some();
            let plan_label = if planning {
                "Planning cleanup…"
            } else {
                "Plan private cleanup…"
            };
            if ui
                .add_enabled(!running && !planning, Button::new(plan_label))
                .on_hover_text("Preview recycling all files under private. Nothing moves yet.")
                .clicked()
            {
                self.message.clear();
                self.plan = None;
                let home = home.clone();
                self.planning = Some(thread::spawn(move || plan_cleanup(&home)));
            }
            if running {
                ui.label("Stop capture and finish recovery before cleanup.");
            }
        });
        if let Some(path) = &self.plan {
            ui.label("Review the Recycle Bin plan before applying it in PowerShell with Studio closed. Nothing has moved.");
            ui.horizontal_wrapped(|ui| {
                if ui.button("Review plan").clicked()
                    && let Err(error) = open::that_detached(path)
                {
                    self.message = error.to_string();
                }
                if ui.button("Copy apply command").clicked() {
                    ui.ctx().copy_text(format!(
                        "teamy-mover delete apply --plan-file '{}'",
                        path.display().to_string().replace('\'', "''")
                    ));
                }
                ui.label(path.display().to_string());
            });
        }
        if !self.message.is_empty() {
            ui.colored_label(colors.danger, &self.message);
        }
        if let Some((title, text)) = &self.journal {
            let mut opened = true;
            Window::new(title.as_str())
                .open(&mut opened)
                .vscroll(true)
                .show(ui, |ui| {
                    ui.add(Label::new(text.as_str()).selectable(true).wrap());
                });
            if !opened {
                self.journal = None;
            }
        }
        recordings::show_without_clear(ui, &mut self.audio, home, player, session);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use uuid::Uuid;

    #[test]
    #[ignore = "requires teamy-mover on PATH"]
    fn private_cleanup_plans_only_private_files() {
        let home = AppHome(env::temp_dir().join(Uuid::new_v4().to_string()));
        let files = [
            "private/transcripts/example.txt",
            "private/recordings/sample.wav",
            "transcripts/public.txt",
        ];
        for name in files {
            let path = home.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"fixture").unwrap();
        }
        let path = plan_cleanup(&home).unwrap();
        assert_eq!(path.parent().unwrap(), home.as_ref());
        let plan = fs::read_to_string(path).unwrap();
        assert!(
            plan.contains("example.txt")
                && plan.contains("sample.wav")
                && !plan.contains("public.txt")
        );
        assert!(files.iter().all(|name| home.join(name).is_file()));
        fs::remove_dir_all(home.as_ref()).unwrap();
    }
}
