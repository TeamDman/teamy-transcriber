//! One-shot receipt approval. No capture, clipboard, settings or transcript access.
//! A successful RPC alone is insufficient. The monitor must also see a fresh
//! `PushReady` hello from this connection before Studio offers sharing.

#[cfg(test)]
mod tests;

use crate::dot_bridge::BridgeConfig;
use crate::dot_bridge::{self};
use eframe::egui::Button;
use eframe::egui::TextEdit;
use eframe::egui::Ui;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use teamy_dot_bridge_protocol::RelayState;
use teamy_dot_bridge_protocol::WakeState;
use teamy_dot_bridge_protocol::managed;
use tokio::sync::mpsc::Sender;
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Verification {
    Approved,
    Rejected,
    Unconfirmed,
}

/// Match the installed `dot-jobs approve-push` command. Probe the selected
/// owner again before giving it the marker. No shell or launcher is involved.
pub(super) async fn verify(
    config: &BridgeConfig,
    marker: Uuid,
    stopped: &AtomicBool,
) -> Verification {
    let Ok(paired) = dot_bridge::inspect().await else {
        return Verification::Unconfirmed;
    };
    if paired.endpoint != config.endpoint
        || paired.status.state != RelayState::Paired
        || paired.status.wake != WakeState::AwaitingApproval
        || stopped.load(Ordering::Acquire)
    {
        return Verification::Unconfirmed;
    }
    match timeout(
        Duration::from_secs(4),
        paired
            .client
            .approve_push(paired.pairing, marker.to_string()),
    )
    .await
    {
        Ok(Ok(true)) => Verification::Approved,
        Ok(Ok(false)) => Verification::Rejected,
        _ => Verification::Unconfirmed,
    }
}

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Invalid,
    Checking,
    Rejected,
    Unconfirmed,
    Verified,
}

#[derive(Default)]
pub(super) struct Form {
    marker: String,
    phase: Phase,
    // Rotate the widget ID on reset so undo cannot restore a previous marker.
    generation: u64,
}

impl Form {
    pub(super) fn reset(&mut self) {
        self.marker.clear();
        self.phase = Phase::Idle;
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn busy(&self) -> bool {
        self.phase == Phase::Checking
    }

    pub(super) fn verified_here(&self) -> bool {
        self.phase == Phase::Verified
    }

    pub(super) fn finish(&mut self, result: Verification, config: &BridgeConfig) {
        self.reset();
        self.phase = match result {
            Verification::Approved if config.ready() => Phase::Verified,
            Verification::Rejected => Phase::Rejected,
            _ => Phase::Unconfirmed,
        };
    }

    fn submit(&mut self, tx: &Sender<Uuid>) {
        if self.busy() {
            return;
        }
        let Ok(marker) = managed::parse_id(self.marker.trim()) else {
            self.phase = Phase::Invalid;
            return;
        };
        self.reset();
        self.phase = if tx.try_send(marker).is_ok() {
            Phase::Checking
        } else {
            Phase::Unconfirmed
        };
    }

    pub(super) fn show(&mut self, ui: &mut Ui, tx: &Sender<Uuid>, sending: bool) {
        ui.label("For a new or changed destination, click Send test wake. In your intended private Dot chat, copy only the code after “Marker”.");
        let enabled = !sending && !self.busy();
        ui.horizontal_wrapped(|ui| {
            let label = ui.strong("Receipt marker");
            let field = ui
                .add_enabled(
                    enabled,
                    TextEdit::singleline(&mut self.marker)
                        .id_salt(("dot-receipt", self.generation))
                        .hint_text("Paste or type the marker")
                        .desired_width(286.0_f32.min(ui.available_width()))
                        .password(true)
                        .char_limit(128),
                )
                .labelled_by(label.id);
            if field.changed() {
                self.phase = Phase::Idle;
            }
            if ui
                .add_enabled(
                    enabled && !self.marker.trim().is_empty(),
                    Button::new("Verify receipt"),
                )
                .clicked()
            {
                self.submit(tx);
            }
        });
        match self.phase {
            Phase::Idle => ui.weak("Use the latest marker within 5 minutes. Sending another test replaces it."),
            Phase::Invalid => ui.colored_label(ui.visuals().warn_fg_color, "Enter just the 36-character lowercase code with hyphens, without the rest of the message."),
            Phase::Checking => ui.label("Verifying receipt…"),
            Phase::Rejected => ui.colored_label(ui.visuals().warn_fg_color, "Wrong, expired or replaced marker. Click Send test wake again and use the newest marker from your private chat."),
            Phase::Unconfirmed => ui.colored_label(ui.visuals().warn_fg_color, "Couldn’t confirm this destination. Check the connection and send a new test."),
            Phase::Verified => return,
        };
    }
}
