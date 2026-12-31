//! UI state and background external-action runners for Studio's control bar.
//!
//! Keeps folder pickers, directory checks, and VS Code launches off the egui
//! render thread so `update()` / `ui()` never performs synchronous filesystem I/O.

use super::speech_picker::SpeechPicker;
use crate::paths::AppHome;
use crate::ui_egui::daemon_bridge::StudioDaemonBridge;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::session::SessionSettings;
use crate::ui_egui::transcript_directory::TranscriptDirectory;
use crate::ui_egui::views::daemon_hosting_mode::DaemonHostingMode;
use eframe::egui::Context;
use std::path::Path;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

/// Duration the "Copied" confirmation cue stays visible after copying a path.
const COPY_FEEDBACK_DURATION: Duration = Duration::from_millis(1_500);

/// State owned by the decluttered Studio control bar and collapsible Settings drawer.
#[derive(Debug)]
pub struct ControlBarState {
    pub(super) speech: SpeechPicker,
    pub settings_open: bool,
    pub notice: Option<String>,
    pub error: Option<String>,
    copied_plain_path_at: Option<Instant>,
    folder_picker: Option<JoinHandle<Option<PathBuf>>>,
    pending_model_unload: Option<(JoinHandle<Result<String, String>>, bool)>,
    external_op_tx: Sender<Result<(), String>>,
    external_op_rx: Receiver<Result<(), String>>,
}

impl Default for ControlBarState {
    fn default() -> Self {
        let (external_op_tx, external_op_rx) = mpsc::channel();
        Self {
            settings_open: false,
            speech: SpeechPicker::default(),
            notice: None,
            error: None,
            copied_plain_path_at: None,
            folder_picker: None,
            pending_model_unload: None,
            external_op_tx,
            external_op_rx,
        }
    }
}

impl ControlBarState {
    /// Toggle the collapsible Settings drawer open or closed.
    pub const fn toggle_settings(&mut self) {
        self.settings_open = !self.settings_open;
    }

    /// Record that the active plain transcript path was just copied.
    pub fn mark_plain_path_copied(&mut self) {
        self.copied_plain_path_at = Some(Instant::now());
        self.error = None;
    }

    /// Whether the brief "Copied" indicator should currently be shown.
    #[must_use]
    pub fn recently_copied_plain_path(&self) -> bool {
        self.copied_plain_path_at
            .is_some_and(|at| at.elapsed() < COPY_FEEDBACK_DURATION)
    }

    /// Whether a folder picker dialog is currently open on a background thread.
    #[must_use]
    pub const fn is_picking_folder(&self) -> bool {
        self.folder_picker.is_some()
    }

    /// Whether an asynchronous model-unload request is currently in flight.
    #[must_use]
    pub const fn is_unloading_models(&self) -> bool {
        self.pending_model_unload.is_some()
    }

    /// Unload any local fallback cache and request the connected daemon to unload idle models
    /// off the UI thread, surfacing clear feedback when active sessions block unloading.
    pub fn start_model_unload(
        &mut self,
        session: &mut SessionController,
        daemon: &StudioDaemonBridge,
        ctx: Context,
        user_initiated: bool,
    ) {
        if self.pending_model_unload.is_some() {
            return;
        }
        if user_initiated {
            self.notice = None;
            self.error = None;
        }
        let local_unloaded = session.unload_local_models();
        let status = daemon.status_snapshot();
        let daemon_has_models =
            status.models.has_words() || status.models.phone_loaded || status.models.vad_loaded;
        let daemon_connected = daemon.hosting_mode(&status) != DaemonHostingMode::Disconnected;

        if daemon_connected && daemon_has_models {
            match daemon.spawn_unload_idle_models(ctx) {
                Ok(handle) => {
                    self.pending_model_unload = Some((handle, user_initiated));
                }
                Err(error) => {
                    if user_initiated {
                        self.error = Some(error);
                        self.notice = None;
                    } else {
                        tracing::debug!(%error, "Deferred automatic idle daemon model unload");
                        session.touch_activity();
                    }
                }
            }
        } else if local_unloaded {
            if user_initiated {
                self.notice = Some("Unloaded idle models.".to_owned());
                self.error = None;
            }
        } else if user_initiated {
            self.notice = Some("No models were loaded.".to_owned());
            self.error = None;
        }
    }

    /// Poll completed background folder-picker, model-unload, and external-launch results without blocking.
    pub fn poll(
        &mut self,
        settings: &mut SessionSettings,
        session: &mut SessionController,
        ctx: &Context,
    ) {
        if let Some(handle) = self.folder_picker.take() {
            if handle.is_finished() {
                if let Ok(Some(path)) = handle.join() {
                    session.revoke_overlay();
                    settings.transcript_directory = TranscriptDirectory::Custom(path);
                    self.error = None;
                }
            } else {
                self.folder_picker = Some(handle);
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
        if let Some((handle, user_initiated)) = self.pending_model_unload.take() {
            if handle.is_finished() {
                match handle.join() {
                    Ok(Ok(message)) => {
                        session.mark_models_unloaded();
                        if user_initiated {
                            self.notice = Some(message);
                            self.error = None;
                        } else {
                            tracing::info!(%message, "Unloaded idle daemon models after inactivity");
                        }
                    }
                    Ok(Err(error)) => {
                        session.touch_activity();
                        if user_initiated {
                            self.error = Some(error);
                            self.notice = None;
                        } else {
                            tracing::debug!(%error, "Deferred automatic idle daemon model unload");
                        }
                    }
                    Err(_) => {
                        session.touch_activity();
                        if user_initiated {
                            self.error = Some("Background model-unload worker stopped.".to_owned());
                            self.notice = None;
                        }
                    }
                }
            } else {
                self.pending_model_unload = Some((handle, user_initiated));
                ctx.request_repaint_after(Duration::from_millis(80));
            }
        }
        while let Ok(result) = self.external_op_rx.try_recv() {
            self.error = result.err();
            if self.error.is_some() {
                self.notice = None;
            }
        }
    }

    /// Open a native folder picker off the UI thread to choose a custom transcript folder.
    pub fn pick_transcript_folder(&mut self, current: &TranscriptDirectory, ctx: Context) {
        if self.folder_picker.is_some() {
            return;
        }
        let initial = match current {
            TranscriptDirectory::Default => None,
            TranscriptDirectory::Custom(path) => Some(path.clone()),
        };
        let spawned = thread::Builder::new()
            .name("studio-folder-picker".to_owned())
            .spawn(move || {
                let mut dialog = rfd::FileDialog::new();
                if let Some(dir) = initial {
                    dialog = dialog.set_directory(dir);
                }
                let picked = dialog.pick_folder();
                ctx.request_repaint();
                picked
            });
        match spawned {
            Ok(handle) => self.folder_picker = Some(handle),
            Err(error) => self.error = Some(format!("Could not open folder picker: {error}")),
        }
    }

    /// Never follow a stale selection to a replaced link or outside the configured root.
    pub(crate) fn open_history_file(
        &mut self,
        folder: crate::history::TranscriptFolder,
        path: PathBuf,
        reveal: bool,
        ctx: Context,
    ) {
        self.error = None;
        let tx = self.external_op_tx.clone();
        if let Err(error) = thread::Builder::new()
            .name("studio-history-open".into())
            .spawn(move || {
                let result = folder
                    .validate(false)
                    .and_then(|()| crate::history::checked(&folder.path, &path))
                    .map_err(|e| e.to_string())
                    .and_then(|()| {
                        if reveal {
                            launch_in_explorer(&path)
                        } else {
                            launch_vs_code(&path)
                        }
                    });
                let _ = tx.send(result);
                ctx.request_repaint();
            })
        {
            self.error = Some(format!("Could not start history action: {error}"));
        }
    }

    /// Launch VS Code for `path` on a background thread without blocking the render loop.
    pub fn open_in_vs_code(&mut self, path: PathBuf, ctx: Context) {
        self.error = None;
        let tx = self.external_op_tx.clone();
        if let Err(error) = thread::Builder::new()
            .name("studio-open-vscode".to_owned())
            .spawn(move || {
                let result = launch_vs_code(&path);
                let _sent = tx.send(result);
                ctx.request_repaint();
            })
        {
            self.error = Some(format!("Could not launch VS Code worker: {error}"));
        }
    }

    /// Reveal `path` in the OS file explorer (or open its containing folder if the file
    /// no longer exists) on a background thread without blocking the render loop.
    pub fn open_in_explorer(&mut self, path: PathBuf, ctx: Context) {
        self.error = None;
        let tx = self.external_op_tx.clone();
        if let Err(error) = thread::Builder::new()
            .name("studio-open-explorer".to_owned())
            .spawn(move || {
                let result = launch_in_explorer(&path);
                let _sent = tx.send(result);
                ctx.request_repaint();
            })
        {
            self.error = Some(format!("Could not launch Explorer worker: {error}"));
        }
    }

    /// Ensure the configured transcript directory exists and open it in the OS file explorer
    /// on a background thread without blocking the render loop.
    pub fn open_transcript_folder(
        &mut self,
        app_home: AppHome,
        directory: TranscriptDirectory,
        ctx: Context,
    ) {
        self.error = None;
        let tx = self.external_op_tx.clone();
        if let Err(error) = thread::Builder::new()
            .name("studio-open-folder".to_owned())
            .spawn(move || {
                let result = directory
                    .ensure_available(&app_home)
                    .map_err(|error| format!("{error:#}"))
                    .and_then(|path| {
                        open::that_detached(path)
                            .map_err(|error| format!("Could not open folder: {error}"))
                    });
                let _sent = tx.send(result);
                ctx.request_repaint();
            })
        {
            self.error = Some(format!("Could not launch folder opener: {error}"));
        }
    }
}

fn launch_vs_code(path: &Path) -> Result<(), String> {
    use std::process::Command;
    use std::process::Stdio;

    if !path.is_file() {
        return Err("The active transcript file is no longer available.".into());
    }
    #[cfg(windows)]
    {
        use std::env;
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut candidates: Vec<PathBuf> = ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"]
            .into_iter()
            .filter_map(env::var_os)
            .flat_map(|root| {
                let dir = PathBuf::from(root);
                [
                    dir.join("Programs/Microsoft VS Code/Code.exe"),
                    dir.join("Microsoft VS Code/Code.exe"),
                ]
            })
            .filter(|exe| exe.is_file())
            .collect();
        // Fall back to PATH-resolved launchers (covers Scoop and custom installs).
        candidates.push(PathBuf::from("Code.exe"));
        candidates.push(PathBuf::from("code.cmd"));

        let mut last_error = None;
        for executable in candidates {
            let mut command = Command::new(&executable);
            // Detached GUI launchers must not inherit Studio's stdio handles
            // (which may be detached after `FreeConsole()`).
            command
                .arg("--reuse-window")
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if executable
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd"))
            {
                command.creation_flags(CREATE_NO_WINDOW);
            }
            match command.spawn() {
                Ok(_) => return Ok(()),
                Err(error) => last_error = Some((executable, error)),
            }
        }
        Err(last_error.map_or_else(
            || {
                "Could not open VS Code (neither standard install path nor Code.exe/code.cmd on PATH was found).".into()
            },
            |(exe, error)| format!("Could not open VS Code ({}): {error}", exe.display()),
        ))
    }
    #[cfg(not(windows))]
    {
        Command::new("code")
            .arg("--reuse-window")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("Could not open VS Code: {error}"))
    }
}

pub(crate) fn launch_in_explorer(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        use std::process::Stdio;

        if path.exists() {
            let select_arg = format_windows_explorer_select_arg(path);
            return Command::new("explorer.exe")
                .raw_arg(select_arg)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(|_| ())
                .map_err(|error| format!("Could not open Explorer: {error}"));
        }
    }

    if let Some(parent) = path.parent().filter(|dir| dir.is_dir()) {
        return open::that_detached(parent)
            .map_err(|error| format!("Could not open containing folder: {error}"));
    }
    if path.is_dir() {
        return open::that_detached(path)
            .map_err(|error| format!("Could not open folder: {error}"));
    }
    Err(format!(
        "Neither {} nor its containing folder is available.",
        path.display()
    ))
}

#[cfg(any(windows, test))]
fn format_windows_explorer_select_arg(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        raw.into_owned()
    };
    let normalized = stripped.replace('/', "\\").replace('"', "");
    format!("/select,\"{normalized}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_explorer_select_arg_normalizes_separators_spaces_and_verbatim_prefix() {
        assert_eq!(
            format_windows_explorer_select_arg(Path::new(
                r"\\?\C:\Users\Teamy\My Transcripts/20261223T120000Z.plain.txt"
            )),
            r#"/select,"C:\Users\Teamy\My Transcripts\20261223T120000Z.plain.txt""#
        );
        assert_eq!(
            format_windows_explorer_select_arg(Path::new(
                r"\\?\UNC\server\share\20261223T120000Z.detailed.ndjson"
            )),
            r#"/select,"\\server\share\20261223T120000Z.detailed.ndjson""#
        );
    }
}
