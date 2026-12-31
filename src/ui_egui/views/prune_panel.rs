use super::recordings::format_bytes;
use crate::paths::AppHome;
use crate::recording_prune::Library;
use crate::recording_prune::PreviewItem;
use crate::recording_prune::PruneReport;
use crate::recording_prune::PruneRequest;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Button;
use eframe::egui::DragValue;
use eframe::egui::Ui;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Debug)]
pub(super) struct PrunePanel {
    below_ms: u32,
    include: bool,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicUsize>,
    worker: Option<JoinHandle<Result<PruneReport, String>>>,
    report: Option<PruneReport>,
    error: Option<String>,
}

impl Default for PrunePanel {
    fn default() -> Self {
        Self {
            below_ms: 120,
            include: false,
            cancel: Arc::default(),
            progress: Arc::default(),
            worker: None,
            report: None,
            error: None,
        }
    }
}

impl Drop for PrunePanel {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl PrunePanel {
    pub(super) fn fixture() -> Self {
        let mut panel = Self::default();
        panel.report = Some(PruneReport {
            action: "preview".into(),
            below_ms: Some(panel.below_ms),
            inspected: 61_578,
            protected: 61_546,
            non_silent: 12,
            eligible: 32,
            eligible_bytes: 339_520,
            sample: (1..=32usize)
                .map(|n| PreviewItem {
                    recording_id: format!("00000000-0000-4000-8000-{n:012}"),
                    source: if n.is_multiple_of(4) {
                        "playback"
                    } else {
                        "microphone"
                    }
                    .into(),
                    duration_us: [10_000, 30_000, 50_000, 110_000][(n - 1) % 4],
                    bytes: 1010 + [1920, 5760, 9600, 21120][(n - 1) % 4],
                    non_silent: false,
                })
                .collect(),
            preview_id: Some("synthetic".into()),
            ..PruneReport::default()
        });
        panel
    }

    fn start(
        &mut self,
        home: &AppHome,
        scope: Library,
        preview: Option<String>,
        batch: Option<&str>,
    ) {
        if self.worker.is_some() {
            return;
        }
        let request = PruneRequest::from_options(
            batch.is_none().then_some(self.below_ms),
            batch.is_none() && self.include,
            false,
            preview,
            batch,
        );
        let home = home.clone();
        self.cancel.store(false, Ordering::Relaxed);
        self.progress.store(0, Ordering::Relaxed);
        let cancel = Arc::clone(&self.cancel);
        let progress = Arc::clone(&self.progress);
        self.report = None;
        self.error = None;
        let result = request.and_then(|request| {
            Ok(std::thread::Builder::new()
                .name("recordings-prune".to_owned())
                .spawn(move || {
                    request
                        .run(
                            &home,
                            scope,
                            || cancel.load(Ordering::Relaxed),
                            |n| progress.store(n, Ordering::Relaxed),
                        )
                        .map_err(|err| err.to_string())
                })?)
        });
        match result {
            Ok(worker) => self.worker = Some(worker),
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        home: &AppHome,
        scope: Library,
        playing: bool,
    ) -> bool {
        let colors = StudioTheme::for_ui(ui);
        let title = if scope == Library::Private {
            "Prune private recordings"
        } else {
            "Prune regular recordings"
        };
        ui.heading(title);
        ui.label("Only finished, unedited captures with no transcript qualify. Quarantine keeps the files on disk for recovery.");
        if self.worker.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(worker) = self.worker.take()
        {
            match worker.join() {
                Ok(Ok(report)) => self.report = Some(report),
                Ok(Err(error)) => self.error = Some(error),
                Err(_) => {
                    self.error = Some(
                        "Prune worker stopped unexpectedly. Check quarantine before retrying."
                            .into(),
                    );
                }
            }
        }
        if self.worker.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(format!(
                    "Checking recordings and moves… {} processed",
                    self.progress.load(Ordering::Relaxed)
                ));
                if ui.button("Cancel remaining work").clicked() {
                    self.cancel.store(true, Ordering::Relaxed);
                }
            });
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            return false;
        }
        let mut refresh = false;
        let mut close = false;
        let mut modified = false;
        ui.horizontal_wrapped(|ui| {
            ui.label("Shorter than");
            modified |= ui
                .add(
                    DragValue::new(&mut self.below_ms)
                        .range(1..=60_000)
                        .suffix(" ms"),
                )
                .changed();
            modified |= ui
                .checkbox(&mut self.include, "Include non-silent audio")
                .changed();
            refresh = ui.button("Preview").clicked();
            close = ui.button("Back to recordings").clicked();
        });
        if self.include {
            ui.colored_label(
                colors.warning,
                "May include short speech. Listen to anything you need before confirming.",
            );
        } else {
            ui.label("Only exact digital silence is selected. Audio with any sound is protected.");
        }
        if modified {
            self.report = None;
            self.error = None;
        }
        if let Some(error) = &self.error {
            ui.colored_label(colors.danger, error);
        }
        if refresh {
            self.start(home, scope, None, None);
            ui.ctx().request_repaint();
            return false;
        }
        self.show_report(ui, home, scope, playing);
        close
    }

    fn show_report(&mut self, ui: &mut Ui, home: &AppHome, scope: Library, playing: bool) {
        let colors = StudioTheme::for_ui(ui);
        let mut restore = None;
        if let Some(report) = &self.report {
            if !report.available_batches.is_empty() {
                ui.collapsing("Recover an earlier quarantine batch", |ui| {
                    for id in &report.available_batches {
                        if ui.button(format!("Restore {id}")).clicked() {
                            restore = Some(id.clone());
                        }
                    }
                });
            }
            if report.cancelled {
                ui.colored_label(
                    colors.warning,
                    "Cancelled. Any completed moves are retained.",
                );
            }
            ui.label(format!(
                "{} checked   ·   {} protected   ·   {} eligible ({})",
                report.inspected,
                report.protected,
                report.eligible,
                format_bytes(report.eligible_bytes)
            ));
            if report.non_silent > 0 {
                let what = if report.include_untranscribed {
                    "included"
                } else {
                    "protected"
                };
                ui.label(format!(
                    "{} short captures with sound {what}.",
                    report.non_silent
                ));
            }
            if let Some(id) = &report.preview_id {
                if playing {
                    ui.label("Stop playback before confirming.");
                }
                let label = format!("Move all {} to quarantine", report.eligible);
                if ui
                    .add_enabled(!playing && report.eligible > 0, Button::new(label))
                    .clicked()
                {
                    self.start(home, scope, Some(id.clone()), None);
                    ui.ctx().request_repaint();
                    return;
                }
                if !report.sample.is_empty() {
                    show_sample(ui, report);
                }
            } else if let Some(batch) = report.batch_id.clone() {
                let verb = if report.action == "restore" {
                    "Restored"
                } else {
                    "Quarantined"
                };
                ui.label(format!(
                    "{verb} {} · {} skipped · Batch {batch}",
                    report.moved, report.skipped
                ));
                if (report.action == "quarantine" || report.skipped > 0 || report.cancelled)
                    && ui.button("Restore this batch").clicked()
                {
                    self.start(home, scope, None, Some(&batch));
                    ui.ctx().request_repaint();
                }
            }
        }
        if let Some(id) = restore {
            self.start(home, scope, None, Some(&id));
            ui.ctx().request_repaint();
        }
    }
}

fn show_sample(ui: &mut Ui, report: &PruneReport) {
    use eframe::egui::Grid;
    use eframe::egui::ScrollArea;
    ui.add_space(10.0);
    ui.separator();
    ui.strong(format!(
        "Eligible recordings   ·   showing {} of {}",
        report.sample.len(),
        report.eligible
    ));
    if report.sample.len() < report.eligible {
        ui.label(
            "The move applies to all eligible recordings, including those outside this sample.",
        );
    }
    ScrollArea::both()
        .id_salt("prune-preview")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            Grid::new("short-recordings")
                .num_columns(5)
                .striped(true)
                .spacing([14.0, 5.0])
                .show(ui, |ui| {
                    for heading in ["Duration", "Source", "Sound", "Size", "Recording ID"] {
                        ui.strong(heading);
                    }
                    ui.end_row();
                    for item in &report.sample {
                        let us = item.duration_us;
                        let duration = if us.is_multiple_of(1000) {
                            format!("{} ms", us / 1000)
                        } else {
                            format!("{}.{:03} ms", us / 1000, us % 1000)
                        };
                        ui.monospace(duration);
                        ui.label(&item.source);
                        ui.label(if item.non_silent { "Yes" } else { "Silent" });
                        ui.monospace(format_bytes(item.bytes));
                        ui.monospace(&item.recording_id);
                        ui.end_row();
                    }
                });
        });
}
