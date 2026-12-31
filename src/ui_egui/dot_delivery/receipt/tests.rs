use super::super::DotBatcherSnapshot;
use super::super::DotDelivery;
use super::super::DotUiAction;
use super::super::MonitorUpdate;
use super::super::tests::fixture;
use super::super::tests::test_monitor;
use super::*;
use crate::transcript::TranscriptTextMode;
use crate::transcript_batcher::DeliveryOptions;
use crate::transcript_batcher::TranscriptBatcher;
use crate::ui_egui::session::StudioData;
use eframe::egui::Context;
use eframe::egui::Event;
use eframe::egui::Modifiers;
use eframe::egui::PointerButton;
use eframe::egui::Pos2;
use eframe::egui::RawInput;
use eframe::egui::Rect;
use eframe::egui::Shape;
use eframe::egui::vec2;
use std::sync::mpsc;
use tokio::sync::mpsc as tokio_mpsc;
use tokio::sync::oneshot;

#[derive(Default)]
struct Frame {
    labels: Vec<(String, Pos2)>,
    action: Option<DotUiAction>,
}

impl Frame {
    fn center(&self, label: &str) -> Pos2 {
        self.labels
            .iter()
            .find(|(text, _)| text == label)
            .unwrap_or_else(|| panic!("missing {label}"))
            .1
    }

    fn contains(&self, value: &str) -> bool {
        self.labels.iter().any(|(text, _)| text.contains(value))
    }
}

fn draw(ctx: &Context, panel: &mut DotDelivery, events: Vec<Event>) -> Frame {
    draw_with(ctx, panel, events, None)
}

fn draw_with(
    ctx: &Context,
    panel: &mut DotDelivery,
    events: Vec<Event>,
    live: Option<(&StudioData, TranscriptTextMode)>,
) -> Frame {
    let mut frame = Frame::default();
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1040.0, 420.0))),
        events,
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| {
        frame.action = panel.show(
            ui,
            &DotBatcherSnapshot::default(),
            false,
            &mut DeliveryOptions {
                text_mode: live.map_or(TranscriptTextMode::Words, |(_, mode)| mode),
                ..Default::default()
            },
            |since| match live {
                Some((studio, _)) => studio.latest_dot_words(since),
                None => Some(("Synthetic blue umbrella".into(), "ʌm".into())),
            },
        );
    });
    output.textures_delta.clear();
    for clipped in output.shapes {
        if let Shape::Text(t) = clipped.shape {
            frame
                .labels
                .push((t.galley.text().to_owned(), t.pos + t.galley.size() * 0.5));
        }
    }
    frame
}

fn click(ctx: &Context, panel: &mut DotDelivery, label: &str) -> Frame {
    click_with(ctx, panel, label, None)
}

fn click_with(
    ctx: &Context,
    panel: &mut DotDelivery,
    label: &str,
    live: Option<(&StudioData, TranscriptTextMode)>,
) -> Frame {
    let pos = draw_with(ctx, panel, vec![], live).center(label);
    let button = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    draw_with(
        ctx,
        panel,
        vec![Event::PointerMoved(pos), button(true)],
        live,
    );
    draw_with(ctx, panel, vec![button(false)], live)
}

#[test]
fn panel_requires_click_then_fresh_verified_status_and_separate_opt_in() {
    let ctx = Context::default();
    let mut panel = DotDelivery::default();
    let mut batcher = TranscriptBatcher::default();
    let (updates, mut monitor) = test_monitor();
    let (tx, mut requests) = tokio_mpsc::channel(1);
    monitor.verify = tx;
    panel.monitor = Some(monitor);
    let mut config = fixture(RelayState::Paired);
    config.status.wake = WakeState::AwaitingApproval;
    let send = |cfg: &BridgeConfig, verification| {
        updates
            .send(Ok(MonitorUpdate {
                config: cfg.clone(),
                verification,
            }))
            .unwrap();
    };
    send(&config, None);
    let (wake, pending) = mpsc::channel();
    panel.wake_test = Some(pending);
    wake.send(Some(Uuid::new_v4().to_string())).unwrap();
    panel.tick(&mut batcher, false);
    let frame = draw(&ctx, &mut panel, vec![]);
    assert!(frame.contains("Receipt still required"));
    assert!(frame.contains("Verify receipt"));
    assert_eq!(click(&ctx, &mut panel, "Send messages to Dot").action, None);
    assert!(!panel.ready() && !panel.is_armed());

    click(&ctx, &mut panel, "Paste or type the marker");
    draw(&ctx, &mut panel, vec![Event::Text("bad input".into())]);
    click(&ctx, &mut panel, "Verify receipt");
    assert!(draw(&ctx, &mut panel, vec![]).contains("36-character"));
    let _empty = requests.try_recv().unwrap_err();
    panel.receipt.reset();

    for (outcome, ready) in [
        (Verification::Rejected, false),
        (Verification::Approved, false),
        (Verification::Approved, true),
    ] {
        let marker = Uuid::new_v4();
        click(&ctx, &mut panel, "Paste or type the marker");
        draw(&ctx, &mut panel, vec![Event::Paste(marker.to_string())]);
        let _empty = requests.try_recv().unwrap_err();
        click(&ctx, &mut panel, "Verify receipt");
        assert_eq!(requests.try_recv().unwrap(), marker);
        assert!(panel.receipt.marker.is_empty() && panel.receipt.busy());
        assert!(!panel.ready() && !panel.is_armed());
        if ready {
            config.status.state = RelayState::DeliveryReady;
            config.status.wake = WakeState::PushReady;
        }
        send(&config, Some(outcome));
        panel.tick(&mut batcher, false);
        assert_eq!(panel.ready(), ready);
        assert!(!panel.is_armed() && panel.pending_submit.is_none());
        let frame = draw(&ctx, &mut panel, vec![]);
        if outcome == Verification::Rejected {
            assert!(frame.contains("expired or replaced"));
        } else if !ready {
            assert!(frame.contains("Couldn’t confirm"));
        } else {
            assert!(frame.contains("Receipt verified"));
            assert!(!frame.contains("Verify receipt"));
        }
    }
    // The first possible Arm action comes from a later, explicit checkbox click.
    assert_eq!(
        click(&ctx, &mut panel, "Send messages to Dot").action,
        Some(DotUiAction::Arm)
    );
    assert!(!panel.is_armed());
}

#[test]
fn preview_freezes_completed_window_across_matching_offsets_and_multiple_phone_segments() {
    use crate::capture::LiveAudioSource;
    use crate::domain::RecordingId;
    use crate::live_microphone::LiveTelemetryEvent;
    use chrono::TimeDelta;
    use chrono::Utc;
    use teamy_dot_bridge_protocol::ExcerptState;
    for mode in TranscriptTextMode::ALL {
        let ctx = Context::default();
        let mut panel = DotDelivery::default();
        let mut data = StudioData::default();
        data.dot_batches.configure(DeliveryOptions {
            text_mode: mode,
            ..Default::default()
        });
        panel.connected = Some(fixture(RelayState::DeliveryReady));
        let _initial = draw_with(&ctx, &mut panel, vec![], Some((&data, mode)));
        let started_at = Utc::now();
        let complete = |source, words: &str, first: &str, second: &str| {
            LiveTelemetryEvent::WindowTranscribed {
                local_only: false,
                recording_id: RecordingId::new(),
                utterance_seq: None,
                source,
                started_at,
                duration_ms: 900,
                phones_ms: Some(15),
                whisper_ms: Some(45),
                phonemes: vec![
                    (TimeDelta::zero(), first.into()),
                    (TimeDelta::milliseconds(350), second.into()),
                ],
                words: vec![(TimeDelta::zero(), words.into())],
                wav_path: "synthetic.wav".into(),
                retained: false,
                queued_windows: 0,
                unprocessed_secs: 0.0,
            }
        };
        data.apply(complete(
            LiveAudioSource::Microphone,
            "blue bird",
            "bluː",
            "bɜːd",
        ));
        click_with(&ctx, &mut panel, "Use latest words", Some((&data, mode)));
        let preview = draw_with(&ctx, &mut panel, vec![], Some((&data, mode)));
        match mode {
            TranscriptTextMode::Words => {
                assert!(preview.contains("blue bird"));
                assert!(!preview.contains("IPA: bluː bɜːd"));
            }
            TranscriptTextMode::WordsAndIpa => {
                assert!(preview.contains("blue bird"));
                assert!(preview.contains("IPA: bluː bɜːd"));
            }
            TranscriptTextMode::IpaOnly => {
                assert!(preview.contains("/bluː bɜːd/"));
                assert!(!preview.contains("blue bird"));
            }
        }
        data.apply(complete(
            LiveAudioSource::Playback,
            "other source",
            "other",
            "phones",
        ));
        assert!(data.latest_dot_words(started_at).is_none());
        let reviewed = click_with(&ctx, &mut panel, "Share this message", Some((&data, mode)));
        assert!(!reviewed.contains("other"));
        panel.manual.fake_dispatch = Some(match mode {
            TranscriptTextMode::Words => |msg| {
                assert_eq!(msg.into_fixture().text, "blue bird");
                let (tx, rx) = oneshot::channel();
                tx.send(Some(ExcerptState::Delivered)).unwrap();
                rx
            },
            TranscriptTextMode::WordsAndIpa => |msg| {
                assert_eq!(msg.into_fixture().text, "blue bird\nIPA: bluː bɜːd");
                let (tx, rx) = oneshot::channel();
                tx.send(Some(ExcerptState::Delivered)).unwrap();
                rx
            },
            TranscriptTextMode::IpaOnly => |msg| {
                assert_eq!(msg.into_fixture().text, "/bluː bɜːd/");
                let (tx, rx) = oneshot::channel();
                tx.send(Some(ExcerptState::Delivered)).unwrap();
                rx
            },
        });
        click_with(&ctx, &mut panel, "Send to Dot", Some((&data, mode)));
        panel.tick(&mut data.dot_batches, false);
        assert!(
            draw_with(&ctx, &mut panel, vec![], Some((&data, mode)))
                .contains("Message accepted by Dot")
        );
        assert!(!panel.is_armed() && !data.dot_batches.is_armed());
    }
}

#[test]
fn main_send_requires_verified_recipient_and_fresh_consent_without_popup() {
    use crate::dot_message::OneMessage;
    use teamy_dot_bridge_protocol::ExcerptState;
    let ctx = Context::default();
    let mut panel = DotDelivery::default();
    let mut batcher = TranscriptBatcher::default();
    let (updates, monitor) = test_monitor();
    panel.monitor = Some(monitor);
    let config = fixture(RelayState::Paired);
    assert!(OneMessage::prepare(&config, false, true, "synthetic").is_err());
    panel.connected = Some(config);
    assert!(!draw(&ctx, &mut panel, vec![]).contains("Send to Dot"));
    let config = fixture(RelayState::DeliveryReady);
    for (private, allow, text) in [
        (true, true, "fixture"),
        (false, false, "fixture"),
        (false, true, "   "),
        (false, true, "ʃ".repeat(1025).as_str()),
    ] {
        assert!(OneMessage::prepare(&config, private, allow, text).is_err());
    }
    updates
        .send(Ok(MonitorUpdate {
            config,
            verification: None,
        }))
        .unwrap();
    panel.tick(&mut batcher, false);
    click(&ctx, &mut panel, "Use latest words");
    let frame = click(&ctx, &mut panel, "Send to Dot");
    assert!(frame.contains("Synthetic blue umbrella"));
    assert!(!frame.contains("IPA:"));
    click(&ctx, &mut panel, "Share this message");
    click(&ctx, &mut panel, "Synthetic blue umbrella");
    draw(&ctx, &mut panel, vec![Event::Text(" edit".into())]);
    // No receiver installed yet. Dispatching either disabled click would panic.
    click(&ctx, &mut panel, "Send to Dot");
    click(&ctx, &mut panel, "Use latest words");
    panel.manual.fake_dispatch = Some(|message| {
        let excerpt = message.into_fixture();
        assert_eq!(excerpt.text, "Synthetic blue umbrella");
        assert_eq!(excerpt.sequence, 1);
        assert_ne!(excerpt.batch_id, excerpt.session_id);
        let (tx, rx) = oneshot::channel();
        tx.send(Some(ExcerptState::Delivered)).unwrap();
        rx
    });
    click(&ctx, &mut panel, "Share this message");
    click(&ctx, &mut panel, "Send to Dot");
    panel.tick(&mut batcher, false);
    let frame = draw(&ctx, &mut panel, vec![]);
    assert!(frame.contains("Message accepted by Dot"));
    assert!(!frame.contains("Synthetic blue umbrella"));
    assert!(!panel.is_armed() && !batcher.is_armed() && batcher.next_batch().is_none());
    click(&ctx, &mut panel, "Use latest words");
    click(&ctx, &mut panel, "Share this message");
    panel.tick(&mut batcher, true);
    assert!(!panel.ready());
    panel.connected = Some(fixture(RelayState::DeliveryReady));
    assert!(!draw(&ctx, &mut panel, vec![]).contains("Synthetic blue umbrella"));
}

#[test]
fn reconnect_drops_stale_receipts_and_uses_current_listener_state() {
    let mut panel = DotDelivery::default();
    let mut batcher = TranscriptBatcher::default();
    let (old, mut monitor) = test_monitor();
    let (tx, mut requests) = tokio_mpsc::channel(1);
    monitor.verify = tx;
    panel.monitor = Some(monitor);
    let mut config = fixture(RelayState::Paired);
    config.status.wake = WakeState::AwaitingApproval;
    panel.connected = Some(config.clone());
    panel.receipt.marker = Uuid::new_v4().to_string();
    panel
        .receipt
        .submit(&panel.monitor.as_ref().unwrap().verify);
    let _marker = requests.try_recv().unwrap();
    panel.disconnect(&mut batcher);
    assert!(!panel.receipt.busy() && panel.receipt.marker.is_empty());
    let (updates, monitor) = test_monitor();
    panel.monitor = Some(monitor);
    let ready = fixture(RelayState::DeliveryReady);
    assert!(
        old.send(Ok(MonitorUpdate {
            config: ready.clone(),
            verification: Some(Verification::Approved)
        }))
        .is_err()
    );
    config.status.wake = WakeState::WaitingForSubscription;
    updates
        .send(Ok(MonitorUpdate {
            config,
            verification: None,
        }))
        .unwrap();
    panel.tick(&mut batcher, false);
    assert!(!panel.ready());
    let ctx = Context::default();
    let waiting = draw(&ctx, &mut panel, vec![]);
    assert!(waiting.contains("resume the existing private voice listener"));
    assert!(!waiting.contains("Verify receipt"));
    updates
        .send(Ok(MonitorUpdate {
            config: ready,
            verification: None,
        }))
        .unwrap();
    panel.tick(&mut batcher, false);
    assert!(panel.ready() && !panel.is_armed());
    assert!(draw(&ctx, &mut panel, vec![]).contains("Saved destination verified"));
    panel.tick(&mut batcher, true);
    assert!(!panel.ready() && !panel.is_armed());
}

#[test]
fn text_mode_radios_switch_between_words_words_and_ipa_and_ipa_only_while_dot_sharing_is_armed() {
    use super::super::tests::arm_mock_session_for_ui_test;
    use std::time::Instant;

    let ctx = Context::default();
    let mut panel = DotDelivery::default();
    let mut batcher = TranscriptBatcher::default();
    let mut options = DeliveryOptions {
        continuous: true,
        text_mode: TranscriptTextMode::Words,
        ..Default::default()
    };
    let _harness = arm_mock_session_for_ui_test(&mut panel, &mut batcher, Instant::now(), 0);
    assert!(panel.is_armed());

    let run = |ctx: &Context,
               panel: &mut DotDelivery,
               options: &mut DeliveryOptions,
               events: Vec<Event>| {
        let mut labels = Vec::new();
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1040.0, 420.0))),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let _ = panel.show(ui, &DotBatcherSnapshot::default(), false, options, |_| None);
        });
        output.textures_delta.clear();
        for clipped in output.shapes {
            if let Shape::Text(t) = clipped.shape {
                labels.push((t.galley.text().to_owned(), t.pos + t.galley.size() * 0.5));
            }
        }
        Frame {
            labels,
            action: None,
        }
    };
    let click_label =
        |ctx: &Context, panel: &mut DotDelivery, options: &mut DeliveryOptions, label: &str| {
            let pos = run(ctx, panel, options, vec![]).center(label);
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            run(
                ctx,
                panel,
                options,
                vec![Event::PointerMoved(pos), button(true)],
            );
            run(ctx, panel, options, vec![button(false)])
        };

    // Open Dictation settings menu while armed and switch Words -> Words + IPA -> IPA only -> Words.
    click_label(&ctx, &mut panel, &mut options, "Dictation settings");
    click_label(&ctx, &mut panel, &mut options, "Words + IPA");
    assert_eq!(options.text_mode, TranscriptTextMode::WordsAndIpa);
    assert!(panel.is_armed());

    if !run(&ctx, &mut panel, &mut options, vec![]).contains("IPA only") {
        click_label(&ctx, &mut panel, &mut options, "Dictation settings");
    }
    click_label(&ctx, &mut panel, &mut options, "IPA only");
    assert_eq!(options.text_mode, TranscriptTextMode::IpaOnly);
    assert!(panel.is_armed());

    if !run(&ctx, &mut panel, &mut options, vec![]).contains("Words") {
        click_label(&ctx, &mut panel, &mut options, "Dictation settings");
    }
    click_label(&ctx, &mut panel, &mut options, "Words");
    assert_eq!(options.text_mode, TranscriptTextMode::Words);
    assert!(panel.is_armed());
}
