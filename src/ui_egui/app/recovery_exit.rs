use super::Context;
use super::Duration;
use super::PageKind;
use super::StudioApp;
use super::ViewportCommand;
use super::WindowCloseDecision;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui;

/// Close is a request until both live inference and saving have drained.
/// An explicit discard applies to this close attempt only.
#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ExitGate {
    #[default]
    Open,
    Draining,
    Confirm,
    Allowed,
}

impl ExitGate {
    fn check(self, requested: bool, busy: bool, unsaved: bool) -> Self {
        if self == Self::Allowed || (self == Self::Open && !requested) {
            return self;
        }
        if busy {
            Self::Draining
        } else if unsaved {
            Self::Confirm
        } else {
            Self::Allowed
        }
    }
}

impl StudioApp {
    pub(super) fn check_exit(&mut self, ctx: &Context, explicit: bool) {
        if self.exit_gate == ExitGate::Allowed {
            return;
        }
        let requested = ctx.input(|i| i.viewport().close_requested());
        let shutdown = self.cancellation.is_cancelled() || self.daemon.idle_shutdown_triggered();
        let external = shutdown && !self.shutdown_handled;
        self.shutdown_handled |= shutdown;
        if self.exit_gate == ExitGate::Open && !explicit && !external && !requested {
            return;
        }
        let other_work =
            self.daemon.evaluate_window_close_policy() == WindowCloseDecision::KeepResidentInTray;
        if self.exit_gate == ExitGate::Open && !explicit && !external && requested && other_work {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.session.stop();
            self.hidden_for_resident_daemon = true;
            self.hidden_to_tray = true;
            self.daemon.set_studio_window_visible(false);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            return;
        }
        self.session.stop();
        let busy = self.session.is_running() || self.session.recovery_busy() || other_work;
        let prev = self.exit_gate;
        self.exit_gate = prev.check(
            explicit || external || requested,
            busy,
            self.session.unsaved(),
        );
        if self.exit_gate == ExitGate::Allowed {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        if requested {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        if prev == ExitGate::Open && self.hidden_to_tray {
            self.show_window(ctx);
        }
        ctx.request_repaint_after(Duration::from_millis(80));
    }

    pub(super) fn show_exit_guard(&mut self, ctx: &Context) {
        if !matches!(self.exit_gate, ExitGate::Draining | ExitGate::Confirm) {
            return;
        }
        let busy = self.session.recovery_busy() || self.session.is_running();
        let waiting = self.exit_gate == ExitGate::Draining || busy;
        let mut stay = false;
        let mut review = false;
        let mut discard = false;
        egui::Modal::new(egui::Id::new("keep-pending-captures")).show(ctx, |ui| {
            ui.set_max_width(445.);
            if waiting {
                ui.heading("Finishing work before exit");
                ui.label("Waiting for capture, recognition, saves and connected sessions to finish.");
                ui.spinner();
            } else {
                ui.heading("Unsaved recordings or text");
                ui.label(
                    "Exiting loses audio, text and retry state held only in memory. Files already saved stay on disk.",
                );
                ui.label(
                    "Restore disk space and flush files in Recordings. Retry missing recognition separately.",
                );
            }
            ui.horizontal_wrapped(|ui| {
                if !waiting {
                    review = ui.button("Review recovery").clicked();
                }
                stay = ui.button("Keep Studio open").clicked();
            });
            if !waiting {
                let color = StudioTheme::for_ui(ui).danger;
                ui.separator();
                let warning = egui::RichText::new("Exit and discard unsaved work").color(color);
                discard = ui.button(warning).clicked();
            }
        });
        if review || stay {
            self.exit_gate = ExitGate::Open;
            if review {
                self.views.private.selected = !self.session.recovery(false).snapshot().unsaved();
                self.active_page = PageKind::Recordings;
            }
        } else if discard
            && !self.session.recovery_busy()
            && !self.session.is_running()
            && self.daemon.evaluate_window_close_policy() != WindowCloseDecision::KeepResidentInTray
        {
            self.exit_gate = ExitGate::Allowed;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ExitGate::*;
    #[test]
    fn wait_for_tail_and_confirm_loss_only_after_the_last_save() {
        assert_eq!(Open.check(false, false, true), Open);
        assert_eq!(Open.check(true, false, false), Allowed);
        let drain = Open.check(true, true, false);
        assert_eq!(drain, Draining);
        assert_eq!(drain.check(false, true, true), Draining);
        let warn = drain.check(false, false, true);
        assert_eq!(warn, Confirm);
        assert_eq!(warn.check(true, false, true), Confirm);
        assert_eq!(warn.check(false, true, false), Draining);
        assert_eq!(warn.check(false, false, false), Allowed);
    }
}
