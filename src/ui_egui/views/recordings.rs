//! Retained recording browser with streaming background scanning, playback, and cleanup.

use super::format_count;
use super::playback_controls;
use super::prune_panel::PrunePanel;
use super::recovery_panel::RecoveryPanel;
use super::slot_rtl;
use crate::domain::RecordingId;
use crate::paths::AppHome;
use crate::recording_prune::Library;
use crate::storage::RecordingStore;
use crate::ui_egui::audio_player::AudioPlayer;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::theme::StudioTheme;
use chrono::DateTime;
use chrono::Local;
use eframe::egui::Align;
use eframe::egui::Button;
use eframe::egui::Layout;
use eframe::egui::RichText;
use eframe::egui::Ui;
use egui_extras::Column;
use egui_extras::TableBuilder;
use std::cmp::Reverse;
use std::fmt::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;

const SCAN_BATCH_SIZE: usize = 16;
const PROGRESS_FLUSH_INTERVAL: Duration = Duration::from_millis(30);

/// One retained WAV recording.
#[derive(Clone, Debug)]
pub struct RecordingEntry {
    pub id: RecordingId,
    pub path: PathBuf,
    pub modified: Option<SystemTime>,
    pub size_bytes: u64,
    pub duration_secs: f32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum RecordingsActivity {
    #[default]
    Idle,
    Scanning,
    ConfirmingClear,
    Deleting {
        deleted: usize,
        total: usize,
    },
}

#[derive(Debug)]
enum ScanEvent {
    TotalDiscovered {
        generation: u64,
        total_dirs: usize,
    },
    Batch {
        generation: u64,
        entries: Vec<RecordingEntry>,
        skipped_incomplete: usize,
        scanned_dirs: usize,
    },
    Finished {
        generation: u64,
        error: Option<String>,
    },
}

#[derive(Debug)]
enum DeleteEvent {
    Progress {
        generation: u64,
        deleted: usize,
        total: usize,
    },
    Finished {
        generation: u64,
        deleted: usize,
        failed: usize,
        error: Option<String>,
    },
}

/// State owned by the recordings view.
#[derive(Debug, Default)]
pub struct RecordingsViewState {
    pub entries: Vec<RecordingEntry>,
    pub skipped_incomplete: usize,
    pub scanned_dirs: usize,
    pub total_dirs: usize,
    pub error: Option<String>,
    pub status_notice: Option<String>,
    pub scanned: bool,
    activity: RecordingsActivity,
    generation: u64,
    delete_generation: u64,
    scan_cancel: Option<Arc<AtomicBool>>,
    pending_scan: Option<Receiver<ScanEvent>>,
    pending_delete: Option<Receiver<DeleteEvent>>,
    prune: Option<PrunePanel>,
    recovery: RecoveryPanel,
}

impl Drop for RecordingsViewState {
    fn drop(&mut self) {
        self.cancel_scan();
    }
}

impl RecordingsViewState {
    /// Whether a background directory scan is currently in progress.
    #[must_use]
    pub const fn is_scanning(&self) -> bool {
        matches!(self.activity, RecordingsActivity::Scanning)
    }

    /// Whether a background delete operation is currently in progress.
    #[must_use]
    pub const fn is_deleting(&self) -> bool {
        matches!(self.activity, RecordingsActivity::Deleting { .. })
    }

    fn cancel_scan(&mut self) {
        if let Some(cancel) = self.scan_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.pending_scan = None;
        if self.is_scanning() {
            self.activity = RecordingsActivity::Idle;
        }
    }

    /// Start an asynchronous streaming background rescan of the retained recordings directory.
    pub fn refresh(&mut self, app_home: &AppHome) {
        self.cancel_scan();
        self.entries.clear();
        self.skipped_incomplete = 0;
        self.scanned_dirs = 0;
        self.total_dirs = 0;
        self.error = None;
        self.status_notice = None;
        self.scanned = true;
        self.activity = RecordingsActivity::Scanning;
        self.generation = self.generation.saturating_add(1);
        let generation = self.generation;
        let root = app_home.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (sender, receiver) = mpsc::channel();
        match std::thread::Builder::new()
            .name("studio-recordings-scan".to_owned())
            .spawn(move || {
                scan_recordings_dir(&root, generation, &worker_cancel, &sender);
            }) {
            Ok(_) => {
                self.scan_cancel = Some(cancel);
                self.pending_scan = Some(receiver);
            }
            Err(error) => {
                self.activity = RecordingsActivity::Idle;
                self.error = Some(format!("could not start recordings scan thread: {error}"));
            }
        }
    }

    /// Drain available streaming scan batches without blocking the UI.
    pub fn poll_scan(&mut self) -> bool {
        let Some(receiver) = self.pending_scan.take() else {
            return false;
        };
        let mut changed = false;
        let mut keep_receiver = true;
        // Leave time for input even when thousands of scan results are waiting.
        for _ in 0..8 {
            match receiver.try_recv() {
                Ok(event) => {
                    changed = true;
                    match event {
                        ScanEvent::TotalDiscovered {
                            generation,
                            total_dirs,
                        } if generation == self.generation => {
                            self.total_dirs = total_dirs;
                        }
                        ScanEvent::Batch {
                            generation,
                            entries,
                            skipped_incomplete,
                            scanned_dirs,
                        } if generation == self.generation => {
                            self.entries.extend(entries);
                            self.skipped_incomplete =
                                self.skipped_incomplete.saturating_add(skipped_incomplete);
                            self.scanned_dirs = scanned_dirs;
                        }
                        ScanEvent::Finished { generation, error }
                            if generation == self.generation =>
                        {
                            sort_entries_newest_first(&mut self.entries);
                            self.error = error;
                            if self.is_scanning() {
                                self.activity = RecordingsActivity::Idle;
                            }
                            self.scan_cancel = None;
                            keep_receiver = false;
                            break;
                        }
                        _ => {}
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    sort_entries_newest_first(&mut self.entries);
                    if self.is_scanning() {
                        self.activity = RecordingsActivity::Idle;
                    }
                    self.scan_cancel = None;
                    keep_receiver = false;
                    changed = true;
                    break;
                }
            }
        }
        if keep_receiver {
            self.pending_scan = Some(receiver);
        }
        changed
    }

    /// Permanently delete all UUID recording folders in `app_home/recordings` on a background thread.
    pub fn clear_all(&mut self, app_home: &AppHome, player: &mut AudioPlayer) {
        if self.is_deleting() {
            return;
        }
        player.stop();
        self.cancel_scan();
        self.activity = RecordingsActivity::Deleting {
            deleted: 0,
            total: 0,
        };
        self.error = None;
        self.status_notice = None;
        self.delete_generation = self.delete_generation.saturating_add(1);
        let generation = self.delete_generation;
        let root = app_home.clone();
        let (sender, receiver) = mpsc::channel();
        match std::thread::Builder::new()
            .name("studio-recordings-delete".to_owned())
            .spawn(move || {
                delete_all_recordings_dir(&root, generation, &sender);
            }) {
            Ok(_) => {
                self.pending_delete = Some(receiver);
            }
            Err(error) => {
                self.activity = RecordingsActivity::Idle;
                self.error = Some(format!("could not start recordings delete thread: {error}"));
            }
        }
    }

    /// Poll background deletion progress without blocking the UI.
    pub fn poll_delete(&mut self, app_home: &AppHome) -> bool {
        let Some(receiver) = self.pending_delete.take() else {
            return false;
        };
        let mut changed = false;
        let mut keep_receiver = true;
        let mut needs_refresh = false;
        loop {
            match receiver.try_recv() {
                Ok(event) => {
                    changed = true;
                    match event {
                        DeleteEvent::Progress {
                            generation,
                            deleted,
                            total,
                        } if generation == self.delete_generation => {
                            self.activity = RecordingsActivity::Deleting { deleted, total };
                        }
                        DeleteEvent::Finished {
                            generation,
                            deleted,
                            failed,
                            error,
                        } if generation == self.delete_generation => {
                            self.activity = RecordingsActivity::Idle;
                            keep_receiver = false;
                            self.entries.clear();
                            self.skipped_incomplete = 0;
                            self.scanned_dirs = 0;
                            self.total_dirs = 0;
                            self.scanned = true;
                            if failed > 0 {
                                let detail =
                                    error.map_or_else(String::new, |msg| format!(": {msg}"));
                                self.error = Some(format!(
                                    "Deleted {}, but {} could not be removed{detail}",
                                    format_count(deleted, "recording", "recordings"),
                                    format_count(failed, "recording", "recordings"),
                                ));
                                needs_refresh = true;
                            } else if let Some(error) = error {
                                self.error = Some(error);
                            } else if deleted > 0 {
                                self.status_notice = Some(format!(
                                    "Deleted {}.",
                                    format_count(deleted, "recording", "recordings")
                                ));
                            }
                            break;
                        }
                        _ => {}
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.activity = RecordingsActivity::Idle;
                    keep_receiver = false;
                    changed = true;
                    break;
                }
            }
        }
        if keep_receiver {
            self.pending_delete = Some(receiver);
        }
        if needs_refresh {
            self.refresh(app_home);
        }
        changed
    }
}

pub(crate) fn prune_fixture(ui: &mut Ui) {
    let mut panel = PrunePanel::fixture();
    let _ = panel.show(ui, &AppHome(PathBuf::new()), Library::Regular, false);
}

/// Render the recordings view.
pub fn show(
    ui: &mut Ui,
    state: &mut RecordingsViewState,
    app_home: &AppHome,
    player: &mut AudioPlayer,
    session: &mut SessionController,
) {
    render(ui, state, app_home, player, Library::Regular, session);
}

pub(super) fn show_without_clear(
    ui: &mut Ui,
    state: &mut RecordingsViewState,
    app_home: &AppHome,
    player: &mut AudioPlayer,
    session: &mut SessionController,
) {
    render(ui, state, app_home, player, Library::Private, session);
}
fn render(
    ui: &mut Ui,
    state: &mut RecordingsViewState,
    root: &AppHome,
    player: &mut AudioPlayer,
    scope: Library,
    session: &mut SessionController,
) {
    let home;
    let app_home = if scope == Library::Private {
        home = AppHome(root.join("private"));
        &home
    } else {
        root
    };
    if let Some(panel) = &mut state.prune {
        if panel.show(ui, root, scope, player.is_playing()) {
            state.prune = None;
            state.refresh(app_home);
        }
        return;
    }
    let colors = StudioTheme::for_ui(ui);
    state.poll_scan();
    state.poll_delete(app_home);
    if !state.scanned && !state.is_deleting() {
        state.refresh(app_home);
    }
    if state.is_scanning() || state.is_deleting() {
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }
    let private = scope == Library::Private;
    let blocked = state.is_deleting();
    let protect = session.is_running()
        || session.recovery_busy()
        || session.recovery(private).snapshot().unsaved();
    if protect && matches!(state.activity, RecordingsActivity::ConfirmingClear) {
        state.activity = RecordingsActivity::Idle;
    }
    show_toolbar(ui, state, app_home, !private, protect);
    state.recovery.show(ui, session, private, blocked);
    show_clear_confirmation(ui, state, app_home, player);
    if let Some(error) = &state.error {
        ui.add_space(4.0);
        ui.colored_label(colors.danger, error);
    }
    ui.separator();
    if state.entries.is_empty() {
        let message = if state.is_deleting() {
            "Deleting recordings..."
        } else if state.is_scanning() {
            "Scanning recordings..."
        } else if let Some(notice) = &state.status_notice {
            notice.as_str()
        } else {
            "No retained recordings. Start a session with Keep recordings enabled."
        };
        ui.label(RichText::new(message).color(colors.muted));
        return;
    }
    if let Some(id) = show_recordings_table(ui, &state.entries, player, !blocked) {
        state.recovery.select_retained(id, session, private);
        ui.ctx().request_repaint();
    }
}

fn show_toolbar(
    ui: &mut Ui,
    state: &mut RecordingsViewState,
    app_home: &AppHome,
    allow_clear: bool,
    protect: bool,
) {
    let colors = StudioTheme::for_ui(ui);
    let scanning = state.is_scanning();
    let deleting = state.is_deleting();
    let busy = scanning || deleting;
    let has_clearable =
        !state.entries.is_empty() || state.skipped_incomplete > 0 || state.total_dirs > 0;
    ui.horizontal_wrapped(|ui| {
        let refresh_label = if scanning { "Scanning..." } else { "Refresh" };
        if ui
            .add_enabled(
                !busy,
                Button::new(refresh_label).min_size(eframe::egui::vec2(84.0, 22.0)),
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
        match state.activity {
            RecordingsActivity::Deleting { deleted, total } => {
                ui.spinner();
                let text = if total > 0 {
                    format!("Deleting {deleted} / {total}...")
                } else {
                    "Deleting recordings...".to_owned()
                };
                ui.label(
                    RichText::new(text)
                        .monospace()
                        .small()
                        .color(colors.warning),
                );
            }
            RecordingsActivity::Scanning => {
                ui.spinner();
                let text = if state.total_dirs > 0 {
                    format!(
                        "Scanning {} / {} ({} found)",
                        state.scanned_dirs,
                        state.total_dirs,
                        state.entries.len()
                    )
                } else {
                    "Scanning recordings...".to_owned()
                };
                ui.label(RichText::new(text).monospace().small().color(colors.accent));
            }
            RecordingsActivity::Idle | RecordingsActivity::ConfirmingClear => {
                let mut summary = format_count(state.entries.len(), "recording", "recordings");
                if state.skipped_incomplete > 0 {
                    let _ = write!(
                        summary,
                        " · {} incomplete skipped",
                        state.skipped_incomplete
                    );
                }
                ui.label(RichText::new(summary).small().color(colors.muted));
            }
        }
        ui.with_layout(slot_rtl(), |ui| {
            ui.add_enabled_ui(!protect, |ui| offer_prune(ui, state, allow_clear));
            if !allow_clear {
                return;
            }
            let can_clear = !protect && !deleting && has_clearable;
            if ui
                .add_enabled(
                    can_clear,
                    Button::new(RichText::new("Clear all...").small().color(if can_clear {
                        colors.danger
                    } else {
                        colors.muted
                    })),
                )
                .on_hover_text("Permanently delete all saved recording files from disk")
                .clicked()
            {
                state.cancel_scan();
                state.activity = RecordingsActivity::ConfirmingClear;
            }
        });
    });
}

fn offer_prune(ui: &mut Ui, state: &mut RecordingsViewState, allow_clear: bool) {
    let deleting = state.is_deleting();
    let label = if allow_clear {
        "Prune..."
    } else {
        "Prune private..."
    };
    if ui
        .add_enabled(
            !deleting && !matches!(state.activity, RecordingsActivity::ConfirmingClear),
            Button::new(label),
        )
        .on_hover_text("Preview very short recordings and optionally move them to quarantine")
        .clicked()
    {
        state.cancel_scan();
        state.prune = Some(PrunePanel::default());
    }
}

fn show_clear_confirmation(
    ui: &mut Ui,
    state: &mut RecordingsViewState,
    app_home: &AppHome,
    player: &mut AudioPlayer,
) {
    let colors = StudioTheme::for_ui(ui);
    if state.activity != RecordingsActivity::ConfirmingClear {
        return;
    }
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        let count_hint = if state.total_dirs > 0 {
            format_count(state.total_dirs, "recording folder", "recording folders")
        } else {
            "all recording folders".to_owned()
        };
        ui.label(
            RichText::new(format!(
                "Permanently delete {count_hint} from disk? This cannot be undone."
            ))
            .small()
            .strong()
            .color(colors.warning),
        );
        if ui
            .add(
                Button::new(RichText::new("Confirm delete all").small().color(colors.bg))
                    .fill(colors.danger),
            )
            .clicked()
        {
            state.clear_all(app_home, player);
        }
        if ui
            .add(Button::new(RichText::new("Cancel").small()))
            .clicked()
        {
            state.activity = RecordingsActivity::Idle;
        }
    });
}

fn show_recordings_table(
    ui: &mut Ui,
    entries: &[RecordingEntry],
    player: &mut AudioPlayer,
    available: bool,
) -> Option<RecordingId> {
    let mut retry = None;
    let colors = StudioTheme::for_ui(ui);
    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::initial(92.0).at_least(68.0).clip(true))
        .column(Column::exact(62.0))
        .column(Column::initial(156.0).at_least(110.0).clip(true))
        .column(Column::initial(84.0).at_least(56.0).clip(true))
        .column(Column::initial(84.0).at_least(56.0).clip(true))
        .column(Column::remainder().at_least(140.0).clip(true))
        .column(Column::initial(156.0).at_least(96.0).clip(true))
        .header(20.0, |mut header| {
            for label in [
                "Recording",
                "Speech",
                "Saved",
                "Size",
                "Duration",
                "Path",
                "Audio",
            ] {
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
                            .color(colors.muted),
                    );
                });
                row.col(|ui| {
                    if ui
                        .add_enabled(available, Button::new("Retry…").small())
                        .on_hover_text(
                            "Choose words, IPA, or both. Opens a local preview of the options.",
                        )
                        .clicked()
                    {
                        retry = Some(entry.id);
                    }
                });
                row.col(|ui| {
                    ui.monospace(
                        RichText::new(format_modified(entry.modified))
                            .small()
                            .color(colors.muted),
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
                            .color(colors.muted),
                    );
                });
                row.col(|ui| {
                    playback_controls(ui, player, Some(entry.path.as_path()));
                });
            });
        });
    retry
}

fn sort_entries_newest_first(entries: &mut [RecordingEntry]) {
    entries.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
}

fn collect_uuid_dirs(
    recordings_root: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<(RecordingId, Option<SystemTime>)>, String> {
    let dir_entries = std::fs::read_dir(recordings_root)
        .map_err(|error| format!("could not read {}: {error}", recordings_root.display()))?;
    let mut candidates = Vec::new();
    for dir_entry in dir_entries.flatten() {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Ok(Vec::new());
        }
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
        let modified = dir_entry
            .metadata()
            .ok()
            .and_then(|meta| meta.modified().ok());
        candidates.push((id, modified));
    }
    Ok(candidates)
}

fn scan_recordings_dir(
    app_home: &AppHome,
    generation: u64,
    cancel: &AtomicBool,
    sender: &Sender<ScanEvent>,
) {
    let recordings_root = app_home.join("recordings");
    if !recordings_root.exists() {
        let _ = sender.send(ScanEvent::Finished {
            generation,
            error: None,
        });
        return;
    }
    let mut candidates = match collect_uuid_dirs(&recordings_root, Some(cancel)) {
        Ok(candidates) => candidates,
        Err(error) => {
            let _ = sender.send(ScanEvent::Finished {
                generation,
                error: Some(error),
            });
            return;
        }
    };
    if cancel.load(Ordering::Relaxed) {
        return;
    }

    // Order candidates newest-first using directory timestamps so the most recent
    // recordings stream into the top of the table immediately.
    candidates.sort_by_key(|candidate| Reverse(candidate.1));
    let _ = sender.send(ScanEvent::TotalDiscovered {
        generation,
        total_dirs: candidates.len(),
    });

    let store = RecordingStore::new(app_home.as_ref());
    let mut batch_entries = Vec::with_capacity(SCAN_BATCH_SIZE);
    let mut batch_skipped = 0_usize;
    let mut scanned_dirs = 0_usize;
    let mut last_flush = Instant::now();

    for (id, _) in candidates {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        scanned_dirs = scanned_dirs.saturating_add(1);
        match resolve_recording_wav_lightweight(&store, id).and_then(|wav_path| {
            std::fs::metadata(&wav_path)
                .ok()
                .map(|meta| (wav_path, meta))
        }) {
            Some((wav_path, metadata)) => {
                batch_entries.push(RecordingEntry {
                    id,
                    duration_secs: wav_duration_secs(&wav_path).unwrap_or(0.0),
                    path: wav_path,
                    modified: metadata.modified().ok(),
                    size_bytes: metadata.len(),
                });
            }
            None => {
                batch_skipped = batch_skipped.saturating_add(1);
            }
        }
        if batch_entries.len() >= SCAN_BATCH_SIZE || last_flush.elapsed() >= PROGRESS_FLUSH_INTERVAL
        {
            if sender
                .send(ScanEvent::Batch {
                    generation,
                    entries: std::mem::take(&mut batch_entries),
                    skipped_incomplete: std::mem::take(&mut batch_skipped),
                    scanned_dirs,
                })
                .is_err()
            {
                return;
            }
            last_flush = Instant::now();
        }
    }

    if !batch_entries.is_empty() || batch_skipped > 0 {
        let _ = sender.send(ScanEvent::Batch {
            generation,
            entries: batch_entries,
            skipped_incomplete: batch_skipped,
            scanned_dirs,
        });
    }
    let _ = sender.send(ScanEvent::Finished {
        generation,
        error: None,
    });
}

fn delete_all_recordings_dir(app_home: &AppHome, generation: u64, sender: &Sender<DeleteEvent>) {
    let recordings_root = app_home.join("recordings");
    if !recordings_root.exists() {
        let _ = sender.send(DeleteEvent::Finished {
            generation,
            deleted: 0,
            failed: 0,
            error: None,
        });
        return;
    }
    let canonical_root = match recordings_root.canonicalize() {
        Ok(root) => root,
        Err(error) => {
            let _ = sender.send(DeleteEvent::Finished {
                generation,
                deleted: 0,
                failed: 0,
                error: Some(format!(
                    "could not resolve {}: {error}",
                    recordings_root.display()
                )),
            });
            return;
        }
    };
    let targets = match collect_uuid_dirs(&recordings_root, None) {
        Ok(candidates) => candidates,
        Err(error) => {
            let _ = sender.send(DeleteEvent::Finished {
                generation,
                deleted: 0,
                failed: 0,
                error: Some(error),
            });
            return;
        }
    };

    let total = targets.len();
    let _ = sender.send(DeleteEvent::Progress {
        generation,
        deleted: 0,
        total,
    });

    let mut deleted = 0_usize;
    let mut failed = 0_usize;
    let mut first_error: Option<String> = None;
    let mut last_flush = Instant::now();

    for (id, _) in targets {
        match delete_recording_dir(&recordings_root, &canonical_root, id) {
            Ok(()) => deleted = deleted.saturating_add(1),
            Err(message) => {
                failed = failed.saturating_add(1);
                if first_error.is_none() {
                    first_error = Some(message);
                }
            }
        }
        if deleted.is_multiple_of(SCAN_BATCH_SIZE)
            || last_flush.elapsed() >= PROGRESS_FLUSH_INTERVAL
        {
            let _ = sender.send(DeleteEvent::Progress {
                generation,
                deleted,
                total,
            });
            last_flush = Instant::now();
        }
    }

    tracing::info!(
        deleted,
        failed,
        "Cleared retained recordings from studio recordings browser"
    );
    let _ = sender.send(DeleteEvent::Finished {
        generation,
        deleted,
        failed,
        error: first_error,
    });
}

fn delete_recording_dir(
    recordings_root: &Path,
    canonical_root: &Path,
    id: RecordingId,
) -> Result<(), String> {
    let expected = canonical_root.join(id.to_string());
    let candidate = recordings_root.join(id.to_string());
    let actual = candidate
        .canonicalize()
        .map_err(|error| format!("{id}: {error}"))?;
    if actual != expected {
        return Err(format!(
            "refused to delete redirected recording directory {id}"
        ));
    }
    std::fs::remove_dir_all(&actual).map_err(|error| format!("{id}: {error}"))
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

pub(super) fn format_bytes(bytes: u64) -> String {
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

        // Test asynchronous streaming scan flow.
        let mut view = RecordingsViewState::default();
        view.refresh(&app_home);
        assert!(view.is_scanning());
        let deadline = Instant::now() + Duration::from_secs(5);
        while view.is_scanning() && Instant::now() < deadline {
            view.poll_scan();
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(!view.is_scanning());
        assert_eq!(view.error, None);
        assert_eq!(view.entries.len(), 1);
        assert_eq!(view.entries[0].id, valid_id);
        assert!((view.entries[0].duration_secs - 1.0).abs() < f32::EPSILON);
        assert_eq!(view.skipped_incomplete, 2);
        assert_eq!(view.total_dirs, 3);
        assert_eq!(view.scanned_dirs, 3);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pending_large_library_is_consumed_in_bounded_frames() {
        // Exercise the reported list size entirely in memory.
        let total = 61_578_usize;
        let mut view = RecordingsViewState::default();
        let (tx, rx) = mpsc::channel();
        view.pending_scan = Some(rx);
        view.activity = RecordingsActivity::Scanning;
        let generation = view.generation;
        tx.send(ScanEvent::TotalDiscovered {
            generation,
            total_dirs: total,
        })
        .unwrap();
        for start in (0..total).step_by(SCAN_BATCH_SIZE) {
            let end = (start + SCAN_BATCH_SIZE).min(total);
            let entries = (start..end)
                .map(|index| RecordingEntry {
                    id: RecordingId::new(),
                    path: PathBuf::from(format!("generated/{index:05}/source/microphone.wav")),
                    modified: Some(
                        SystemTime::UNIX_EPOCH
                            + Duration::from_millis(u64::try_from(index).unwrap()),
                    ),
                    size_bytes: 1988,
                    duration_secs: 0.01,
                })
                .collect();
            tx.send(ScanEvent::Batch {
                generation,
                entries,
                skipped_incomplete: 0,
                scanned_dirs: end,
            })
            .unwrap();
        }
        tx.send(ScanEvent::Finished {
            generation,
            error: None,
        })
        .unwrap();
        let mut frames = 0;
        while view.is_scanning() {
            let prior = view.scanned_dirs;
            assert!(view.poll_scan());
            assert!(view.scanned_dirs - prior <= 8 * SCAN_BATCH_SIZE);
            frames += 1;
        }
        assert!(frames >= total.div_ceil(8 * SCAN_BATCH_SIZE));
        assert_eq!(view.entries.len(), total);
        assert_eq!(view.total_dirs, total);
        assert_eq!(view.scanned_dirs, total);
        assert!(
            view.entries
                .windows(2)
                .all(|p| p[0].modified >= p[1].modified)
        );
    }

    #[test]
    fn streaming_scan_emits_multiple_batches_for_large_recording_sets() {
        let root = std::env::temp_dir().join(format!(
            "studio-recordings-streaming-{}",
            uuid::Uuid::new_v4()
        ));
        let app_home = AppHome(root.clone());
        let store = RecordingStore::new(&root);

        let total = SCAN_BATCH_SIZE + 9;
        for _ in 0..total {
            let id = RecordingId::new();
            let wav_path = store.recording_dir(id).join("source/microphone.wav");
            write_test_wav(&wav_path, 4_000, 8_000);
        }

        let (sender, receiver) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        scan_recordings_dir(&app_home, 1, &cancel, &sender);

        let mut batch_events = 0_usize;
        let mut total_received = 0_usize;
        let mut finished = false;
        while let Ok(event) = receiver.try_recv() {
            match event {
                ScanEvent::Batch { entries, .. } => {
                    batch_events += 1;
                    total_received += entries.len();
                }
                ScanEvent::Finished { error, .. } => {
                    assert_eq!(error, None);
                    finished = true;
                }
                ScanEvent::TotalDiscovered { total_dirs, .. } => {
                    assert_eq!(total_dirs, total);
                }
            }
        }
        assert!(finished);
        assert!(
            batch_events >= 2,
            "expected incremental batches for {total} recordings, got {batch_events}"
        );
        assert_eq!(total_received, total);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_all_deletes_uuid_recording_folders_and_preserves_unrelated_files() {
        let root =
            std::env::temp_dir().join(format!("studio-recordings-clear-{}", uuid::Uuid::new_v4()));
        let app_home = AppHome(root.clone());
        let store = RecordingStore::new(&root);

        let id_a = RecordingId::new();
        write_test_wav(
            &store.recording_dir(id_a).join("source/microphone.wav"),
            4_000,
            8_000,
        );
        let id_b = RecordingId::new();
        std::fs::create_dir_all(store.recording_dir(id_b)).unwrap();

        // Non-UUID file inside recordings/ should remain untouched.
        let keep_note = app_home.join("recordings").join("notes.txt");
        std::fs::write(&keep_note, "keep me").unwrap();

        let mut view = RecordingsViewState::default();
        let mut player = AudioPlayer::new();
        view.clear_all(&app_home, &mut player);
        assert!(view.is_deleting());

        let deadline = Instant::now() + Duration::from_secs(5);
        while view.is_deleting() && Instant::now() < deadline {
            view.poll_delete(&app_home);
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(!view.is_deleting());
        assert_eq!(view.error, None);
        assert!(view.entries.is_empty());
        assert!(!store.recording_dir(id_a).exists());
        assert!(!store.recording_dir(id_b).exists());
        assert!(keep_note.is_file());
        assert_eq!(view.status_notice.as_deref(), Some("Deleted 2 recordings."));

        let _ = std::fs::remove_dir_all(&root);
    }
}
