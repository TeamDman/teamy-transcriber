use super::recordings::format_bytes;
use crate::domain::RecordingId;
use crate::live_microphone::recovery::RecoveryAction;
use crate::live_microphone::recovery::RecoveryItem;
use crate::live_microphone::recovery::RecoveryReport;
use crate::live_microphone::recovery::Results;
use crate::live_microphone::recovery::StreamState;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui;
use egui::Button;
use egui::Ui;

#[derive(Debug, Default)]
pub(crate) struct RecoveryPanel {
    pub(super) selected: Option<RecordingId>,
    retry: Option<RecordingId>,
    words: bool,
    phonemes: bool,
    collapsed: bool,
}

fn state(stream: StreamState) -> &'static str {
    match stream {
        StreamState::Ready => "ready",
        StreamState::Failed => "failed",
        StreamState::Waiting => "waiting",
        StreamState::Off => "off",
    }
}

fn summary(ui: &mut Ui, item: &RecoveryItem, finished: bool) {
    let colors = StudioTheme::for_ui(ui);
    ui.horizontal_wrapped(|ui| {
        for (label, value) in [("Words", item.words), ("IPA", item.phonemes)] {
            let tint = match value {
                StreamState::Ready => colors.success,
                StreamState::Failed => colors.danger,
                _ => colors.muted,
            };
            ui.colored_label(tint, format!("{label} {}", state(value)));
        }
        ui.separator();
        ui.label(if item.source_saved {
            "WAV saved"
        } else if finished {
            "Audio retention off"
        } else {
            "WAV in memory"
        });
        if item.journal_pending {
            ui.colored_label(colors.warning, "Transcript pending");
        }
        if item.metadata_saved {
            ui.label("Metadata saved");
        } else if item.can_flush {
            ui.colored_label(colors.warning, "Metadata pending");
        }
    });
}

fn local_text(ui: &mut Ui, result: &Results) {
    let (words, ipa) = result.text();
    if !words.is_empty() || !ipa.is_empty() {
        egui::ScrollArea::vertical()
            .id_salt("local-result")
            .max_height(84.)
            .show(ui, |ui| {
                if !words.is_empty() {
                    ui.add(egui::Label::new(words).selectable(true).wrap());
                }
                if !ipa.is_empty() {
                    ui.add(egui::Label::new(format!("/{ipa}/")).selectable(true).wrap());
                }
            });
    }
}

impl RecoveryPanel {
    pub(super) fn select_retained(
        &mut self,
        id: RecordingId,
        owner: &SessionController,
        private: bool,
    ) {
        if owner.recovery(private).find(id).is_some() {
            self.selected = Some(id);
            self.collapsed = false;
            self.retry = None;
        } else {
            self.selected = None;
            self.retry = Some(id);
            self.words = true;
            self.phonemes = false;
        }
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        session: &mut SessionController,
        private: bool,
        blocked: bool,
    ) {
        let owner = session.recovery(private);
        let report = owner.snapshot();
        let busy = session.recovery_busy() || blocked;
        let colors = StudioTheme::for_ui(ui);
        let mut action = self.controls(ui, &report, busy, session.is_running());
        if let Some(id) = self.selected
            && !self.collapsed
            && let Some((result, issue)) = owner.local_detail(id)
        {
            ui.push_id(("pending", id.to_string()), |ui| {
                if let Some(problem) = issue {
                    ui.colored_label(colors.warning, problem);
                }
                local_text(ui, &result);
            });
        }
        if report.pending_journals > 0
            && let Some(issue) = owner.journal_issue()
        {
            ui.colored_label(colors.warning, issue);
        }
        if let Some(last) = session.last_recovery(private) {
            let mut dismiss = false;
            ui.horizontal_wrapped(|ui| {
                let label = match last {
                    Err(reason) => reason.clone(),
                    Ok(done) if done.report.unsaved() => {
                        "Recovery incomplete. Review the remaining items.".into()
                    }
                    Ok(done) if done.report.attempt.is_some() => {
                        "Recognition complete. Selected files saved locally.".into()
                    }
                    Ok(_) => "Pending files saved. Refresh to list new recordings.".into(),
                };
                ui.strong(label);
                dismiss = ui.small_button("Dismiss").clicked();
            });
            if let Ok(done) = last {
                if let Some(item) = &done.report.attempt {
                    if let Some(attempt) = &item.retry_id {
                        ui.small(format!(
                            "Recording {} · recovery-{attempt}-*.json",
                            item.recording_id
                        ));
                    }
                    let finished = done
                        .report
                        .pending
                        .iter()
                        .all(|other| other.recording_id != item.recording_id);
                    summary(ui, item, finished);
                }
                if let Some(problem) = &done.diagnostic {
                    ui.colored_label(colors.warning, problem);
                }
                if let Some(result) = &done.local_result {
                    local_text(ui, result);
                }
            }
            if dismiss {
                session.clear_recovery_result(private);
            }
        }
        if let Some(id) = self.retry
            && let Some(choice) = self.retained_controls(ui, id, busy || session.is_running())
        {
            action = Some(choice);
        }
        if let Some(action) = action {
            // A failed flush replaces the last operation's report. Keep
            // showing its already visible text from this library's pending
            // item until saved or dismissed. Never select a different row.
            self.selected = if matches!(action, RecoveryAction::Flush { .. }) {
                self.selected.or_else(|| {
                    let last = session.last_recovery(private)?.as_ref().ok()?;
                    last.local_result.as_ref()?;
                    Some(last.report.attempt.as_ref()?.recording_id)
                })
            } else {
                None
            };
            session.clear_recovery_result(private);
            session.request_recovery(ui.ctx(), private, action, None);
        }
    }

    pub(crate) fn retained_controls(
        &mut self,
        ui: &mut Ui,
        id: RecordingId,
        blocked: bool,
    ) -> Option<RecoveryAction> {
        let mut action = None;
        ui.group(|ui| {
            ui.strong("Retry a saved recording");
            ui.monospace(id.to_string());
            ui.label(
                "Use the current models. Results are saved separately beside the original files. Nothing is sent.",
            );
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.words, "Words");
                ui.checkbox(&mut self.phonemes, "Phonemes (IPA)");
                let enabled = !blocked && (self.words || self.phonemes);
                if ui.add_enabled(enabled, Button::new("Run retry")).clicked() {
                    action = Some(RecoveryAction::RetryRecording {
                        recording_id: id,
                        words: self.words,
                        phonemes: self.phonemes,
                    });
                    self.retry = None;
                }
                if ui.button("Cancel").clicked() {
                    self.retry = None;
                }
            });
            if blocked {
                ui.small(
                    "Stop capture and wait for other operations to finish before running the models.",
                );
            }
        });
        action
    }

    pub(super) fn controls(
        &mut self,
        ui: &mut Ui,
        report: &RecoveryReport,
        busy: bool,
        capturing: bool,
    ) -> Option<RecoveryAction> {
        let mut action = None;
        let c = StudioTheme::for_ui(ui);
        if busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Working…");
            });
        }
        if !report.unsaved() {
            return None;
        }
        let n = report.pending.len();
        let needs = report.attention();
        ui.group(|ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.heading(if needs { "Recording recovery" } else { "Processing audio" });
                let journals = super::format_count(report.pending_journals, "journal", "journals");
                let bytes = format_bytes(report.pcm_bytes as u64);
                ui.label(format!("{n} pending  ·  {bytes} audio  ·  {journals}"));
                let flushable = report.pending_journals > 0
                    || report.pending.iter().any(|r| r.can_flush);
                if ui
                    .add_enabled(!busy && flushable, Button::new("Flush all").selected(needs))
                    .on_hover_text("Save pending files without running a model or sending text.")
                    .clicked()
                {
                    action = Some(RecoveryAction::Flush { recording_id: None });
                }
                let toggle = if self.collapsed { "Show items" } else { "Hide items" };
                if ui.small_button(toggle).clicked() {
                    self.collapsed = !self.collapsed;
                }
            });
            if report.high_water {
                ui.colored_label(
                    c.danger,
                    "Capture limit reached. Resolve pending work before resuming.",
                );
            }
            if needs {
                ui.colored_label(c.warning, "Keep Studio open. Unsaved audio and text are in memory only.");
                let retry = report.pending.iter().any(|r| r.can_retry);
                let flush = report.pending_journals > 0 || report.pending.iter().any(|r| r.can_flush);
                ui.label(match (retry, flush) {
                    (true, true) => "Free space and flush files. Retry missing runs only failed models. Neither action sends to Dot.",
                    (true, false) => "Check your models, then retry missing recognition. Nothing is sent to Dot.",
                    _ => "Restore storage, then flush pending files. This runs no models and sends nothing to Dot.",
                });
                if capturing && retry {
                    ui.small("Stop capture before retrying recognition. You can flush files now.");
                }
            }
            if !self.collapsed && (needs || !capturing) && n > 0 {
                egui::ScrollArea::vertical()
                    .id_salt("pending-recordings")
                    .max_height((ui.available_height() * 0.36).clamp(104., 250.))
                    .show(ui, |ui| {
                        for item in &report.pending {
                            let choice = self.pending_item(ui, item, busy, capturing);
                            action = action.or(choice);
                        }
                    });
            }
        });
        action
    }

    fn pending_item(
        &mut self,
        ui: &mut Ui,
        item: &RecoveryItem,
        busy: bool,
        capturing: bool,
    ) -> Option<RecoveryAction> {
        let mut action = None;
        let id = item.recording_id;
        let label = id.to_string();
        ui.push_id(&label, |ui| {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                let selected = self.selected == Some(id);
                if ui
                    .selectable_label(
                        selected,
                        format!("{}   {} ms", &label[..8], item.duration_ms),
                    )
                    .on_hover_text(format!("{id} · Show local details"))
                    .clicked()
                {
                    self.selected = (!selected).then_some(id);
                }
                if item.can_flush
                    && ui
                        .add_enabled(!busy, Button::new("Flush files"))
                        .on_hover_text("Earlier rows in the same journal are saved first.")
                        .clicked()
                {
                    action = Some(RecoveryAction::Flush {
                        recording_id: Some(id),
                    });
                }
                if item.can_retry
                    && ui
                        .add_enabled(!busy && !capturing, Button::new("Retry missing"))
                        .clicked()
                {
                    action = Some(RecoveryAction::RetryMissing { recording_id: id });
                }
                if let Some(message) = &item.issue {
                    ui.small(message);
                }
            });
            summary(ui, item, false);
        });
        action
    }

    pub(crate) fn fixture(ui: &mut Ui) {
        let item = RecoveryItem {
            recording_id: uuid::Uuid::from_u128(0x3ecf_83be_0000_4000_8000_0000_0000_0001).into(),
            duration_ms: 4250,
            words: StreamState::Ready,
            phonemes: StreamState::Ready,
            can_retry: false,
            source_saved: false,
            metadata_saved: false,
            journal_pending: true,
            can_flush: true,
            issue: Some("Storage full. Restore space and flush.".into()),
            retry_id: None,
        };
        let report = RecoveryReport {
            pending: vec![
                item.clone(),
                RecoveryItem {
                    recording_id: uuid::Uuid::from_u128(0x7d21_6c4f_0000_4000_8000_0000_0000_0002)
                        .into(),
                    duration_ms: 1820,
                    phonemes: StreamState::Failed,
                    source_saved: true,
                    journal_pending: false,
                    can_retry: true,
                    can_flush: false,
                    issue: Some("Recognition incomplete.".into()),
                    ..item
                },
            ],
            pcm_bytes: 1_165_440,
            pending_journals: 1,
            ..Default::default()
        };
        let mut panel = Self {
            words: true,
            ..Default::default()
        };
        ui.horizontal(|ui| {
            let _ = ui.selectable_label(true, "Regular");
            let _ = ui.selectable_label(false, "Private");
        });
        let _ = panel.controls(ui, &report, false, false);
        ui.add_space(8.);
        let _ = panel.retained_controls(
            ui,
            uuid::Uuid::from_u128(0x13b4_afe0_0000_4000_8000_0000_0000_0003).into(),
            false,
        );
    }
}
