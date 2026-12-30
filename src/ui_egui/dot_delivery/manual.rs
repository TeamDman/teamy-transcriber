//! One editable, in-memory preview. There is no microphone subscription here.
use super::excerpt_state_text;
use crate::dot_bridge::BridgeConfig;
use crate::dot_message::OneMessage;
use crate::transcript::TranscriptTextMode;
use crate::transcript_batcher::DeliveryOptions;
use chrono::DateTime;
use chrono::Utc;
use eframe::egui::Button;
use eframe::egui::Checkbox;
use eframe::egui::ScrollArea;
use eframe::egui::TextEdit;
use eframe::egui::Ui;
use std::borrow::Cow;
use teamy_dot_bridge_protocol::ExcerptState;
use teamy_dot_bridge_protocol::MAX_EXCERPT_BYTES;
use tokio::sync::oneshot;

type Pending = oneshot::Receiver<Option<ExcerptState>>;

#[cfg(not(test))]
fn dispatch(message: OneMessage) -> Pending {
    let (mut reply, rx) = oneshot::channel();
    let _worker = std::thread::Builder::new()
        .name("studio-dot-once".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async move {
                tokio::select! {
                    biased;
                    () = reply.closed() => {}
                    result = message.send() => { let _ = reply.send(result.ok()); }
                }
            });
        });
    rx
}

#[derive(Default)]
pub(super) struct Form {
    draft: String,
    ipa: String,
    last_mode: Option<TranscriptTextMode>,
    allowed: bool,
    since: Option<DateTime<Utc>>,
    generation: u64,
    pending: Option<Pending>,
    notice: Option<&'static str>,
    #[cfg(test)]
    pub(super) fake_dispatch: Option<fn(OneMessage) -> Pending>,
}

impl Form {
    fn clear(&mut self) {
        self.draft.clear();
        self.ipa.clear();
        self.allowed = false;
        self.notice = None;
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn reset(&mut self) {
        if self.since.take().is_some() || self.pending.is_some() {
            self.clear();
            self.last_mode = None;
            self.pending = None;
        }
    }

    pub(super) fn poll(&mut self) {
        if let Some(rx) = &mut self.pending {
            self.notice = Some(match rx.try_recv() {
                Ok(Some(state)) => excerpt_state_text(state),
                Err(oneshot::error::TryRecvError::Empty) => return,
                _ => "Send unconfirmed. Check your private chat before sending again.",
            });
            self.pending = None;
        }
    }

    fn sync_text_mode(&mut self, options: DeliveryOptions) {
        if self.last_mode.is_some_and(|prev| prev != options.text_mode) {
            self.allowed = false;
            match options.text_mode {
                TranscriptTextMode::Words => self.ipa.clear(),
                TranscriptTextMode::IpaOnly => {
                    if !self.ipa.is_empty() {
                        self.draft = options.annotated(&self.draft, &self.ipa).into_owned();
                        self.ipa.clear();
                    }
                }
                TranscriptTextMode::WordsAndIpa => {}
            }
        }
        self.last_mode = Some(options.text_mode);
        if !options.text_mode.includes_ipa() && !self.ipa.is_empty() {
            self.allowed = false;
            self.ipa.clear();
        }
    }

    fn load_latest(&mut self, options: DeliveryOptions, latest: Option<(String, String)>) {
        self.allowed = false;
        match latest {
            Some((words, ipa)) => {
                let formatted = options.annotated(&words, &ipa);
                if options.text_mode == TranscriptTextMode::IpaOnly {
                    if formatted.is_empty() {
                        self.notice = Some("No IPA available for the latest microphone window.");
                    } else {
                        self.clear();
                        self.draft = formatted.into_owned();
                    }
                } else if words.len() <= MAX_EXCERPT_BYTES {
                    self.clear();
                    self.draft = words;
                    if options.text_mode.includes_ipa() {
                        self.ipa = ipa;
                    }
                } else {
                    self.notice = Some("Too long. Paste a shorter selection.");
                }
            }
            None => {
                self.notice = Some("No new microphone words in Live. Type or paste a selection.");
            }
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        config: &BridgeConfig,
        options: DeliveryOptions,
        latest: impl FnOnce(DateTime<Utc>) -> Option<(String, String)>,
    ) {
        let since = *self.since.get_or_insert_with(Utc::now);
        if self.pending.is_some() {
            ui.label("Sending one message…");
            return;
        }
        self.sync_text_mode(options);
        // Only an explicit click reads a finalized window. Editing the words
        // invalidates both the old pronunciation and the previous permission.
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Use latest words")
                .on_hover_text(
                    "Load the most recent new microphone utterance from Live for review. Nothing is sent.",
                )
                .clicked()
            {
                self.load_latest(options, latest(since));
            }
            if ui.button("Clear").clicked() {
                self.clear();
            }
            ui.weak("One message only. Automatic sharing stays off.");
        });
        ScrollArea::vertical()
            .id_salt("one-message-preview")
            .max_height(92.0)
            .show(ui, |ui| {
                let edit = ui.add(
                    TextEdit::multiline(&mut self.draft)
                        .id_salt(("dot-message", self.generation))
                        .hint_text("Type or paste words for Dot")
                        .desired_rows(2)
                        .desired_width(f32::INFINITY),
                );
                if edit.changed() {
                    self.allowed = false;
                    self.ipa.clear();
                    self.notice = None;
                }
                if !self.ipa.is_empty() {
                    if options.annotated(&self.draft, &self.ipa).len() > self.draft.trim().len() {
                        ui.label(format!("IPA: {}", self.ipa.trim()));
                    } else {
                        ui.weak("IPA omitted to fit the message.");
                    }
                }
            });
        let text = if options.text_mode == TranscriptTextMode::IpaOnly && self.ipa.is_empty() {
            Cow::Borrowed(self.draft.trim())
        } else {
            options.annotated(&self.draft, &self.ipa)
        };
        let valid = !text.is_empty() && text.len() <= MAX_EXCERPT_BYTES;
        let send = ui
            .horizontal_wrapped(|ui| {
                ui.label(format!("{} / {MAX_EXCERPT_BYTES} bytes", text.len()));
                ui.add_enabled(
                    valid,
                    Checkbox::new(&mut self.allowed, "Share this message"),
                );
                let send = ui
                    .add_enabled(valid && self.allowed, Button::new("Send to Dot"))
                    .clicked();
                if let Some(notice) = self.notice {
                    ui.label(notice);
                }
                send
            })
            .inner;
        if send && let Ok(message) = OneMessage::prepare(config, false, self.allowed, &text) {
            self.clear();
            #[cfg(test)]
            let dispatch = self
                .fake_dispatch
                .expect("in-memory receiver required in panel tests");
            self.pending = Some(dispatch(message));
            self.since = Some(Utc::now());
        }
    }
}
