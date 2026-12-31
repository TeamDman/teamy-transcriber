//! Windows global hotkey listener (`RegisterHotKey`) and `Ctrl+V` paste injector (`SendInput`).

mod finish_request;
mod paste_target;
use super::HotkeyAction;
use super::HotkeyBinding;
use super::HotkeyChord;
use super::OverlayPhase;
use super::RegistrationStatus;
use super::SharedHotkeyState;
use super::TranscriptCopyOptions;
use super::TriggerFeedback;
use super::copy_active_transcript_and_start_new_doc;
use super::format_copy_paste_feedback;
use super::open_dictation_overlay;
use crate::live_microphone::SpeechFlushSignal;
use crate::live_microphone::TranscriptRotateSignal;
use crate::ui_egui::overlay::OverlayNotifier;
#[cfg(test)]
use crate::ui_egui::session::SessionController;
use crate::ui_egui::session::StudioData;
use arboard::Clipboard;
use chrono::Local;
use chrono::Utc;
use eframe::egui::Context;
use finish_request::FinishRequest;
use paste_target::PasteTarget;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc;
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;
use tracing::debug;
use tracing::info;
use tracing::warn;
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Foundation::WPARAM;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS;
use windows::Win32::UI::Input::KeyboardAndMouse::INPUT;
use windows::Win32::UI::Input::KeyboardAndMouse::INPUT_0;
use windows::Win32::UI::Input::KeyboardAndMouse::INPUT_KEYBOARD;
use windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS;
use windows::Win32::UI::Input::KeyboardAndMouse::KEYBDINPUT;
use windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_KEYUP;
use windows::Win32::UI::Input::KeyboardAndMouse::MOD_ALT;
use windows::Win32::UI::Input::KeyboardAndMouse::MOD_CONTROL;
use windows::Win32::UI::Input::KeyboardAndMouse::MOD_NOREPEAT;
use windows::Win32::UI::Input::KeyboardAndMouse::MOD_SHIFT;
use windows::Win32::UI::Input::KeyboardAndMouse::MOD_WIN;
use windows::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey;
use windows::Win32::UI::Input::KeyboardAndMouse::SendInput;
use windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_LWIN;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_RWIN;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_V;
use windows::Win32::UI::WindowsAndMessaging::GetMessageW;
use windows::Win32::UI::WindowsAndMessaging::MSG;
use windows::Win32::UI::WindowsAndMessaging::PM_NOREMOVE;
use windows::Win32::UI::WindowsAndMessaging::PeekMessageW;
use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
use windows::Win32::UI::WindowsAndMessaging::WM_APP;
use windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY;
use windows::Win32::UI::WindowsAndMessaging::WM_QUIT;
use windows::Win32::UI::WindowsAndMessaging::WM_USER;

const WM_APP_SYNC_HOTKEYS: u32 = WM_APP + 1;
const KEY_RELEASE_TIMEOUT: Duration = Duration::from_millis(450);
const KEY_RELEASE_POLL: Duration = Duration::from_millis(10);
const CLIPBOARD_SETTLE_DELAY: Duration = Duration::from_millis(20);
const FLUSH_ACK_TIMEOUT: Duration = Duration::from_millis(400);
const TRANSCRIPTION_DRAIN_TIMEOUT: Duration = Duration::from_secs(6);
// A cold first recognition can spend most of six seconds in model startup
// alone. Only an overlay waiting for its first final gets this extra grace.
const FIRST_WINDOW_TIMEOUT: Duration = Duration::from_secs(20);
const DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(15);

pub(super) struct Win32HotkeyListener {
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

impl Win32HotkeyListener {
    pub(super) fn start(
        shared: Arc<Mutex<SharedHotkeyState>>,
        studio: Arc<Mutex<StudioData>>,
        flush_signal: Arc<SpeechFlushSignal>,
        rotate_signal: Arc<TranscriptRotateSignal>,
        copy_options: Arc<TranscriptCopyOptions>,
        overlay_notifier: OverlayNotifier,
        ctx: Context,
    ) -> Option<Self> {
        let (ready_tx, ready_rx) = mpsc::channel::<u32>();
        let handle = thread::Builder::new()
            .name("hotkey-listener".to_owned())
            .spawn(move || {
                run_message_loop(
                    &ready_tx,
                    &shared,
                    &studio,
                    &flush_signal,
                    &rotate_signal,
                    &copy_options,
                    &overlay_notifier,
                    &ctx,
                );
            })
            .ok()?;

        let thread_id = ready_rx.recv().ok()?;
        Some(Self {
            thread_id,
            handle: Some(handle),
        })
    }

    pub(super) fn request_sync(&self) {
        // SAFETY: `self.thread_id` is a live thread whose Win32 message queue was initialized
        // before `start` returned.
        let _ = unsafe {
            PostThreadMessageW(self.thread_id, WM_APP_SYNC_HOTKEYS, WPARAM(0), LPARAM(0))
        };
    }

    pub(super) fn shutdown(&mut self) {
        // SAFETY: Posting `WM_QUIT` terminates `GetMessageW` cleanly on the listener thread.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "hotkey message loop forwards shared session, flush, rotation, overlay, and UI handles"
)]
fn run_message_loop(
    ready_tx: &mpsc::Sender<u32>,
    shared: &Arc<Mutex<SharedHotkeyState>>,
    studio: &Arc<Mutex<StudioData>>,
    flush_signal: &Arc<SpeechFlushSignal>,
    rotate_signal: &Arc<TranscriptRotateSignal>,
    copy_options: &Arc<TranscriptCopyOptions>,
    overlay_notifier: &OverlayNotifier,
    ctx: &Context,
) {
    // Force creation of this thread's Win32 message queue before exposing our thread ID.
    let mut msg = MSG::default();
    // SAFETY: `PeekMessageW` with `PM_NOREMOVE` initializes the calling thread's message queue.
    let _ = unsafe { PeekMessageW(&raw mut msg, None, WM_USER, WM_USER, PM_NOREMOVE) };
    // SAFETY: `GetCurrentThreadId` has no preconditions.
    let thread_id = unsafe { GetCurrentThreadId() };
    let _ = ready_tx.send(thread_id);

    let mut registered: HashMap<i32, HotkeyBinding> = HashMap::new();
    sync_registrations(shared, &mut registered, ctx);

    loop {
        // SAFETY: `GetMessageW` blocks until a thread message (`WM_HOTKEY`, `WM_APP_SYNC_HOTKEYS`,
        // or `WM_QUIT`) arrives in this thread's queue.
        let status = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
        if status.0 <= 0 {
            break;
        }
        match msg.message {
            WM_APP_SYNC_HOTKEYS => {
                sync_registrations(shared, &mut registered, ctx);
            }
            WM_HOTKEY => {
                if let Ok(hotkey_id) = i32::try_from(msg.wParam.0)
                    && let Some(binding) = registered.get(&hotkey_id).cloned()
                {
                    handle_hotkey_trigger(
                        &binding,
                        shared,
                        studio,
                        flush_signal,
                        rotate_signal,
                        copy_options,
                        overlay_notifier,
                        ctx,
                    );
                }
            }
            _ => {}
        }
    }

    unregister_all(&mut registered);
}

fn sync_registrations(
    shared: &Arc<Mutex<SharedHotkeyState>>,
    registered: &mut HashMap<i32, HotkeyBinding>,
    ctx: &Context,
) {
    unregister_all(registered);

    let (bindings, paused) = match shared.lock() {
        Ok(state) => (state.bindings.clone(), state.paused),
        Err(_) => return,
    };

    let mut statuses = HashMap::with_capacity(bindings.len());
    if paused {
        for binding in &bindings {
            statuses.insert(binding.id, RegistrationStatus::Paused);
        }
    } else {
        for binding in bindings {
            let Ok(hotkey_id) = i32::try_from(binding.id) else {
                statuses.insert(
                    binding.id,
                    RegistrationStatus::Failed("Hotkey ID out of range".to_owned()),
                );
                continue;
            };
            let modifiers = chord_modifiers(binding.chord) | MOD_NOREPEAT;
            let vk = binding.chord.key.virtual_key_code();
            // SAFETY: Registers a thread-owned hotkey with valid ID, modifier flags, and VK code.
            let result = unsafe { RegisterHotKey(None, hotkey_id, modifiers, vk) };
            match result {
                Ok(()) => {
                    statuses.insert(binding.id, RegistrationStatus::Active);
                    registered.insert(hotkey_id, binding);
                }
                Err(error) => {
                    let message = format!(
                        "Could not register {} ({})",
                        binding.chord.display_label(),
                        error.message()
                    );
                    warn!("{message}");
                    statuses.insert(binding.id, RegistrationStatus::Failed(message));
                }
            }
        }
    }

    if let Ok(mut state) = shared.lock() {
        state.statuses = statuses;
    }
    ctx.request_repaint();
}

fn unregister_all(registered: &mut HashMap<i32, HotkeyBinding>) {
    for hotkey_id in registered.keys().copied() {
        // SAFETY: `hotkey_id` was previously registered on this thread via `RegisterHotKey`.
        let _ = unsafe { UnregisterHotKey(None, hotkey_id) };
    }
    registered.clear();
}

fn chord_modifiers(chord: HotkeyChord) -> HOT_KEY_MODIFIERS {
    let mut flags = HOT_KEY_MODIFIERS(0);
    if chord.ctrl {
        flags |= MOD_CONTROL;
    }
    if chord.alt {
        flags |= MOD_ALT;
    }
    if chord.shift {
        flags |= MOD_SHIFT;
    }
    if chord.win {
        flags |= MOD_WIN;
    }
    flags
}

#[expect(
    clippy::too_many_arguments,
    reason = "hotkey trigger dispatches actions using shared studio, flush, rotation, and overlay handles"
)]
fn handle_hotkey_trigger(
    binding: &HotkeyBinding,
    shared: &Arc<Mutex<SharedHotkeyState>>,
    studio: &Arc<Mutex<StudioData>>,
    flush_signal: &Arc<SpeechFlushSignal>,
    rotate_signal: &Arc<TranscriptRotateSignal>,
    copy_options: &Arc<TranscriptCopyOptions>,
    overlay_notifier: &OverlayNotifier,
    ctx: &Context,
) {
    match binding.action {
        HotkeyAction::CopyNewDocAndPaste => {
            let feedback = execute_copy_new_doc_and_paste(
                binding.chord,
                studio,
                copy_options,
                ctx,
                PasteTarget::current(),
                || true,
            );
            if let Ok(mut state) = shared.lock() {
                state.last_feedback = Some(feedback);
            }
            ctx.request_repaint();
        }
        HotkeyAction::ToggleDictationOverlay => {
            toggle_dictation_overlay(
                binding.chord,
                shared,
                studio,
                flush_signal,
                rotate_signal,
                copy_options,
                overlay_notifier,
                ctx,
            );
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "overlay toggle coordinates shared hotkey, studio, flush, rotation, clipboard, and UI handles"
)]
fn toggle_dictation_overlay(
    chord: HotkeyChord,
    shared: &Arc<Mutex<SharedHotkeyState>>,
    studio: &Arc<Mutex<StudioData>>,
    flush_signal: &Arc<SpeechFlushSignal>,
    rotate_signal: &Arc<TranscriptRotateSignal>,
    copy_options: &Arc<TranscriptCopyOptions>,
    overlay_notifier: &OverlayNotifier,
    ctx: &Context,
) {
    // RegisterHotKey posts the opening event on key-down. Waiting for
    // release belongs only to paste injection at the other end.
    let clock = Arc::new(crate::live_microphone::Activation::new());
    let phase = shared
        .lock()
        .map_or(OverlayPhase::Hidden, |state| state.overlay.phase);

    match phase {
        OverlayPhase::Hidden => {
            info!(hotkey = %chord.display_label(), "Opening dictation overlay");
            open_dictation_overlay(shared, studio, rotate_signal, chord.display_label(), clock);
            overlay_notifier.notify();
            ctx.request_repaint();
        }
        OverlayPhase::Listening => {
            info!(hotkey = %chord.display_label(), "Finishing dictation overlay and flushing speech");
            let mut request = if let Ok(mut state) = shared.lock() {
                state.overlay.phase = OverlayPhase::Finishing;
                if let Some(timer) = &state.overlay.activation {
                    timer.finish_input();
                }
                FinishRequest::new(&state.overlay)
            } else {
                return;
            };
            overlay_notifier.notify();
            ctx.request_repaint();

            request.document = studio
                .lock()
                .ok()
                .map(|data| data.active_document().sequence);
            let shared = Arc::clone(shared);
            let studio = Arc::clone(studio);
            let flush_signal = Arc::clone(flush_signal);
            let rotate_signal = Arc::clone(rotate_signal);
            let copy_options = Arc::clone(copy_options);
            let overlay_notifier = overlay_notifier.clone();
            let ctx = ctx.clone();
            let _ = thread::Builder::new()
                .name("hotkey-overlay-commit".to_owned())
                .spawn(move || {
                    finish_overlay_and_paste(
                        &request,
                        chord,
                        &shared,
                        &studio,
                        &flush_signal,
                        &rotate_signal,
                        &copy_options,
                        &overlay_notifier,
                        &ctx,
                    );
                });
        }
        OverlayPhase::Finishing => {
            debug!("dictation overlay is already finishing transcription; ignoring repeat press");
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "overlay drain worker coordinates shared hotkey, studio, flush, rotation, clipboard, and UI handles"
)]
fn finish_overlay_and_paste(
    request: &FinishRequest,
    chord: HotkeyChord,
    shared: &Arc<Mutex<SharedHotkeyState>>,
    studio: &Arc<Mutex<StudioData>>,
    flush_signal: &Arc<SpeechFlushSignal>,
    rotate_signal: &Arc<TranscriptRotateSignal>,
    copy_options: &Arc<TranscriptCopyOptions>,
    overlay_notifier: &OverlayNotifier,
    ctx: &Context,
) {
    // A cold overlay-only launch may still be admitting its first audio.
    // Closing its input drains the queue through the real final window. A
    // zero-recorder flush acknowledgment alone cannot certify this.
    let generation = request.generation;
    if is_overlay_cancelled(shared, generation) {
        return;
    }
    let wait_for_end = shared.lock().is_ok_and(|s| s.overlay.owns_input());
    let target_epoch = (!wait_for_end).then(|| flush_signal.request_flush());
    let flushed = || target_epoch.is_none_or(|epoch| flush_signal.is_flushed(epoch));
    let flush_deadline = Instant::now() + FLUSH_ACK_TIMEOUT;
    while !flushed() && Instant::now() < flush_deadline {
        if is_overlay_cancelled(shared, generation) {
            return;
        }
        thread::sleep(DRAIN_POLL_INTERVAL);
    }

    // Give telemetry a brief moment to record any freshly flushed window as queued.
    thread::sleep(Duration::from_millis(25));

    let drain_deadline = Instant::now() + request.budget;
    let drained = loop {
        if Instant::now() >= drain_deadline {
            break false;
        }
        if is_overlay_cancelled(shared, generation) {
            return;
        }
        let pending = studio
            .lock()
            .is_ok_and(|data| data.has_pending_transcription());
        if !pending && shared.lock().is_ok_and(|s| !s.overlay.draining_input()) {
            break Instant::now() < drain_deadline;
        }
        thread::sleep(DRAIN_POLL_INTERVAL);
    };

    if is_overlay_cancelled(shared, generation) {
        return;
    }

    let Some(paste) = shared.lock().ok().and_then(|s| {
        (s.overlay.open_generation == generation && s.overlay.phase == OverlayPhase::Finishing)
            .then_some(s.overlay.delivery.paste_on_close)
    }) else {
        return;
    };
    let ended = shared.lock().is_ok_and(|s| !s.overlay.draining_input());
    let (committed, dot_discarded) = studio.lock().map_or((false, false), |mut data| {
        let same_document = request.document == Some(data.active_document().sequence);
        let complete =
            same_document && drained && ended && !data.has_pending_transcription() && flushed();
        #[cfg(feature = "dot")]
        let discarded = data.finish_dot_popup(complete);
        #[cfg(not(feature = "dot"))]
        let discarded = false;
        if !paste && same_document {
            data.close_typed_document();
        }
        (complete, discarded)
    });
    let mut feedback = if paste && committed {
        execute_copy_new_doc_and_paste(chord, studio, copy_options, ctx, request.target, || {
            !is_overlay_cancelled(shared, generation)
        })
    } else {
        TriggerFeedback {
            at: Local::now(),
            message: if committed {
                "Dictation finished without clipboard or paste"
            } else {
                "Check the pending dictation in Studio. Nothing pasted."
            }
            .into(),
            ok: true,
        }
    };
    if !committed {
        if dot_discarded {
            feedback
                .message
                .push_str(" · Flush incomplete, pending Dot text discarded");
        } else {
            feedback.message.push_str(" · Dictation flush incomplete");
        }
        feedback.ok = false;
    }
    if let Ok(mut state) = shared.lock() {
        if state.overlay.open_generation != generation {
            return;
        }
        state.overlay.close();
        state.last_feedback = Some(feedback);
    }
    // Keep the finished push-to-talk overlay transcript isolated from any later
    // continuous Studio speech until the next session or overlay begins.
    rotate_signal.request_rotate(Utc::now());
    overlay_notifier.notify();
    ctx.request_repaint();
}

fn is_overlay_cancelled(shared: &Arc<Mutex<SharedHotkeyState>>, generation: u64) -> bool {
    shared.lock().ok().is_none_or(|state| {
        state.overlay.phase == OverlayPhase::Hidden || state.overlay.open_generation != generation
    })
}

fn execute_copy_new_doc_and_paste(
    chord: HotkeyChord,
    studio: &Arc<Mutex<StudioData>>,
    copy_options: &Arc<TranscriptCopyOptions>,
    ctx: &Context,
    target: Option<PasteTarget>,
    still_active: impl Fn() -> bool,
) -> TriggerFeedback {
    // The user may have switched applications while the model was warming.
    // Don't copy, change documents or paste into a newly focused window.
    let valid = || still_active() && target.is_some_and(|t| t.matches(PasteTarget::current()));
    if !valid() {
        return TriggerFeedback {
            at: Local::now(),
            message: "Paste target changed. Review the text in Studio.".into(),
            ok: false,
        };
    }
    let (line_count, new_sequence) =
        match copy_active_transcript_and_start_new_doc(studio, copy_options, |text| {
            write_clipboard_with_retry(text, valid)
        }) {
            Ok(Some(outcome)) => outcome,
            Ok(None) => {
                debug!("global hotkey skipped: active document is empty");
                return TriggerFeedback {
                    at: Local::now(),
                    message: "Skipped: active document is empty".to_owned(),
                    ok: false,
                };
            }
            Err(error) => {
                warn!("global hotkey clipboard write failed: {error}");
                return TriggerFeedback {
                    at: Local::now(),
                    message: format!("Clipboard error: {error}"),
                    ok: false,
                };
            }
        };

    ctx.request_repaint();

    let pasted = if target.is_some_and(PasteTarget::is_studio) {
        debug!("foreground window is teamy-transcriber; skipping synthetic Ctrl+V");
        false
    } else {
        wait_for_hotkey_release(chord);
        thread::sleep(CLIPBOARD_SETTLE_DELAY);
        valid() && send_ctrl_v()
    };

    TriggerFeedback {
        at: Local::now(),
        message: format_copy_paste_feedback(line_count, new_sequence, pasted),
        ok: true,
    }
}

fn write_clipboard_with_retry(text: &str, valid: impl Fn() -> bool) -> Result<(), String> {
    let mut last_error = String::new();
    for attempt in 0..3 {
        if !valid() {
            return Err("Paste target changed. Text kept in Studio.".into());
        }
        match Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text.to_owned())) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = error.to_string();
                if attempt < 2 {
                    thread::sleep(Duration::from_millis(15));
                }
            }
        }
    }
    Err(last_error)
}

fn is_vk_down(vk: i32) -> bool {
    // SAFETY: `GetAsyncKeyState` accepts any virtual-key code and has no side effects.
    let state = unsafe { GetAsyncKeyState(vk) };
    state < 0
}

fn wait_for_hotkey_release(chord: HotkeyChord) {
    let trigger_vk = i32::try_from(chord.key.virtual_key_code()).unwrap_or(0);
    let watched = [
        trigger_vk,
        i32::from(VK_CONTROL.0),
        i32::from(VK_MENU.0),
        i32::from(VK_SHIFT.0),
        i32::from(VK_LWIN.0),
        i32::from(VK_RWIN.0),
    ];
    let deadline = Instant::now() + KEY_RELEASE_TIMEOUT;
    while Instant::now() < deadline {
        if watched.iter().all(|&vk| vk == 0 || !is_vk_down(vk)) {
            return;
        }
        thread::sleep(KEY_RELEASE_POLL);
    }
}

fn keyboard_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_ctrl_v() -> bool {
    let mut events = Vec::with_capacity(7);
    // If Alt, Shift, or Win is still physically held after the release timeout,
    // emit synthetic key-up events so the target app sees a clean Ctrl+V.
    for modifier in [VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN] {
        if is_vk_down(i32::from(modifier.0)) {
            events.push(keyboard_input(modifier, KEYEVENTF_KEYUP));
        }
    }
    events.push(keyboard_input(VK_CONTROL, KEYBD_EVENT_FLAGS(0)));
    events.push(keyboard_input(VK_V, KEYBD_EVENT_FLAGS(0)));
    events.push(keyboard_input(VK_V, KEYEVENTF_KEYUP));
    events.push(keyboard_input(VK_CONTROL, KEYEVENTF_KEYUP));

    let Ok(cb_size) = i32::try_from(size_of::<INPUT>()) else {
        return false;
    };
    // SAFETY: `events` is a contiguous slice of valid `INPUT` structs with `cb_size == size_of::<INPUT>()`.
    let sent = unsafe { SendInput(&events, cb_size) };
    usize::try_from(sent).is_ok_and(|count| count == events.len())
}

#[cfg(test)]
pub(crate) fn simulate_f23(shared: &Arc<Mutex<SharedHotkeyState>>, session: &SessionController) {
    // No real key registration, HWND or paste. Exercise the normal dispatcher.
    shared.lock().unwrap().overlay.delivery.paste_on_close = false;
    handle_hotkey_trigger(
        &HotkeyBinding {
            id: 1,
            action: HotkeyAction::ToggleDictationOverlay,
            chord: HotkeyChord::from_egui(eframe::egui::Modifiers::NONE, eframe::egui::Key::F23)
                .unwrap(),
        },
        shared,
        session.studio(),
        session.flush_signal(),
        session.rotate_signal(),
        &Arc::new(TranscriptCopyOptions::default()),
        &OverlayNotifier::default(),
        &Context::default(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Key;
    use eframe::egui::Modifiers;

    #[test]
    fn no_target_cannot_touch_clipboard_or_document() {
        let studio = Arc::new(Mutex::new(StudioData::default()));
        let before = studio.lock().unwrap().active_document().sequence;
        let feedback = execute_copy_new_doc_and_paste(
            HotkeyChord::from_egui(Modifiers::NONE, Key::F23).unwrap(),
            &studio,
            &Arc::new(TranscriptCopyOptions::default()),
            &Context::default(),
            None,
            || true,
        );
        assert!(!feedback.ok);
        assert!(feedback.message.contains("target changed"));
        assert_eq!(studio.lock().unwrap().active_document().sequence, before);
    }

    #[test]
    #[ignore = "real-time synthetic first decode beyond the old six-second deadline"]
    fn f23_slow_first_job_finishes_without_clipboard_or_sharing() {
        use crate::live_microphone::Activation;
        use std::sync::atomic::Ordering;

        let clock = Arc::new(Activation::new());
        clock.overlay_only.store(true, Ordering::Release);
        let shared = Arc::new(Mutex::new(SharedHotkeyState::default()));
        let mut state = shared.lock().unwrap();
        state.overlay.activation = Some(Arc::clone(&clock));
        state.overlay.phase = OverlayPhase::Listening;
        state.overlay.delivery.paste_on_close = false;
        drop(state);
        let studio = Arc::new(Mutex::new(StudioData::default()));
        toggle_dictation_overlay(
            HotkeyChord::from_egui(Modifiers::NONE, Key::F23).unwrap(),
            &shared,
            &studio,
            &Arc::new(SpeechFlushSignal::default()),
            &Arc::new(TranscriptRotateSignal::default()),
            &Arc::new(TranscriptCopyOptions::default()),
            &OverlayNotifier::default(),
            &Context::default(),
        );
        assert!(clock.input_stop.is_cancelled());
        thread::sleep(Duration::from_millis(6_400));
        assert_eq!(
            shared.lock().unwrap().overlay.phase,
            OverlayPhase::Finishing
        );
        clock.mark(&clock.finalized);
        clock.ended.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(3);
        while shared.lock().unwrap().overlay.phase != OverlayPhase::Hidden {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let state = shared.lock().unwrap();
        let feedback = state.last_feedback.as_ref().unwrap();
        assert!(feedback.ok);
        assert!(feedback.message.contains("without clipboard or paste"));
        assert_eq!(studio.lock().unwrap().sharing_status(), (false, 0));
    }

    #[test]
    fn f23_dispatch_opens_one_overlay_without_arming_or_pasting() {
        let shared = Arc::new(Mutex::new(SharedHotkeyState::default()));
        let studio = Arc::new(Mutex::new(StudioData::default()));
        let binding = HotkeyBinding {
            id: 1,
            action: HotkeyAction::ToggleDictationOverlay,
            chord: HotkeyChord::from_egui(Modifiers::NONE, Key::F23).expect("F23 binding"),
        };

        // Same dispatch as WM_HOTKEY, with no HWND, registered keys or capture worker.
        handle_hotkey_trigger(
            &binding,
            &shared,
            &studio,
            &Arc::new(SpeechFlushSignal::default()),
            &Arc::new(TranscriptRotateSignal::default()),
            &Arc::new(TranscriptCopyOptions::default()),
            &OverlayNotifier::default(),
            &Context::default(),
        );

        let state = shared.lock().expect("hotkey state");
        assert_eq!(state.overlay.phase, OverlayPhase::Listening);
        assert_eq!(state.overlay.hotkey_label, "F23");
        assert_eq!(state.overlay.open_generation, 1);
        assert!(state.overlay.request_start_session);
        assert_eq!(state.overlay.arm_request, None);
        assert!(!state.overlay.dot_armed);
        assert!(state.last_feedback.is_none());
        drop(state);
        assert_eq!(studio.lock().expect("fixture").sharing_status(), (false, 0));
    }
}
