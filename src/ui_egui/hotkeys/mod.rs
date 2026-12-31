//! Global keyboard shortcuts: domain types, persistent JSON storage, and lifecycle manager.

mod copy_revision;
pub(crate) use copy_revision::CopyRevision;
#[cfg(windows)]
mod win32_listener;
use crate::live_microphone::SpeechFlushSignal;
use crate::live_microphone::TranscriptRotateSignal;
use crate::paths::AppHome;
use crate::transcript::TranscriptTextMode;
use crate::ui_egui::overlay::DictationOverlay;
use crate::ui_egui::session::StudioData;
use crate::ui_egui::views::live::format_transcript_segments;
use chrono::DateTime;
use chrono::Local;
#[cfg(test)]
use chrono::Utc;
use eframe::egui::Context;
use eframe::egui::Key;
use eframe::egui::Modifiers;
use eyre::Context as _;
use eyre::Result;
use eyre::bail;
use facet::Facet;
use facet_json::RawJson;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;
use tracing::warn;
#[cfg(all(test, windows))]
pub(crate) use win32_listener::simulate_f23;

const HOTKEYS_FILE: &str = "hotkeys.json";
const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Action performed when a global hotkey fires.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Facet)]
#[repr(u8)]
pub enum HotkeyAction {
    #[default]
    CopyNewDocAndPaste,
    ToggleDictationOverlay,
}

impl HotkeyAction {
    /// Every selectable hotkey action in dropdown order.
    pub const ALL: [Self; 2] = [Self::CopyNewDocAndPaste, Self::ToggleDictationOverlay];

    /// Short dropdown label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CopyNewDocAndPaste => "Copy, new document & paste",
            Self::ToggleDictationOverlay => "Dictation overlay (open / finish)",
        }
    }

    /// Plain-English explanation shown in the Hotkeys view.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::CopyNewDocAndPaste => {
                "Copy the active transcript to the clipboard, start a fresh document, and paste into the focused app."
            }
            Self::ToggleDictationOverlay => {
                "First press opens a floating waveform and live transcript near your cursor. Second press finishes dictation using the popup’s settings. × cancels pending dictation."
            }
        }
    }
}

/// Bindable non-modifier key mapped to a Windows virtual-key code.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Facet)]
#[repr(u16)]
pub enum HotkeyKey {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    Space,
    Enter,
    Tab,
    Backspace,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Minus,
    Equals,
    Backtick,
    OpenBracket,
    CloseBracket,
    Backslash,
    Semicolon,
    Quote,
    Comma,
    Period,
    Slash,
}

impl HotkeyKey {
    /// Map an `egui::Key` pressed during capture to a bindable key.
    #[must_use]
    pub const fn from_egui_key(key: Key) -> Option<Self> {
        Some(match key {
            Key::A => Self::A,
            Key::B => Self::B,
            Key::C => Self::C,
            Key::D => Self::D,
            Key::E => Self::E,
            Key::F => Self::F,
            Key::G => Self::G,
            Key::H => Self::H,
            Key::I => Self::I,
            Key::J => Self::J,
            Key::K => Self::K,
            Key::L => Self::L,
            Key::M => Self::M,
            Key::N => Self::N,
            Key::O => Self::O,
            Key::P => Self::P,
            Key::Q => Self::Q,
            Key::R => Self::R,
            Key::S => Self::S,
            Key::T => Self::T,
            Key::U => Self::U,
            Key::V => Self::V,
            Key::W => Self::W,
            Key::X => Self::X,
            Key::Y => Self::Y,
            Key::Z => Self::Z,
            Key::Num0 => Self::Num0,
            Key::Num1 => Self::Num1,
            Key::Num2 => Self::Num2,
            Key::Num3 => Self::Num3,
            Key::Num4 => Self::Num4,
            Key::Num5 => Self::Num5,
            Key::Num6 => Self::Num6,
            Key::Num7 => Self::Num7,
            Key::Num8 => Self::Num8,
            Key::Num9 => Self::Num9,
            Key::F1 => Self::F1,
            Key::F2 => Self::F2,
            Key::F3 => Self::F3,
            Key::F4 => Self::F4,
            Key::F5 => Self::F5,
            Key::F6 => Self::F6,
            Key::F7 => Self::F7,
            Key::F8 => Self::F8,
            Key::F9 => Self::F9,
            Key::F10 => Self::F10,
            Key::F11 => Self::F11,
            Key::F12 => Self::F12,
            Key::F13 => Self::F13,
            Key::F14 => Self::F14,
            Key::F15 => Self::F15,
            Key::F16 => Self::F16,
            Key::F17 => Self::F17,
            Key::F18 => Self::F18,
            Key::F19 => Self::F19,
            Key::F20 => Self::F20,
            Key::F21 => Self::F21,
            Key::F22 => Self::F22,
            Key::F23 => Self::F23,
            Key::F24 => Self::F24,
            Key::Space => Self::Space,
            Key::Enter => Self::Enter,
            Key::Tab => Self::Tab,
            Key::Backspace => Self::Backspace,
            Key::Insert => Self::Insert,
            Key::Delete => Self::Delete,
            Key::Home => Self::Home,
            Key::End => Self::End,
            Key::PageUp => Self::PageUp,
            Key::PageDown => Self::PageDown,
            Key::ArrowUp => Self::ArrowUp,
            Key::ArrowDown => Self::ArrowDown,
            Key::ArrowLeft => Self::ArrowLeft,
            Key::ArrowRight => Self::ArrowRight,
            Key::Minus => Self::Minus,
            Key::Equals | Key::Plus => Self::Equals,
            Key::Backtick => Self::Backtick,
            Key::OpenBracket => Self::OpenBracket,
            Key::CloseBracket => Self::CloseBracket,
            Key::Backslash => Self::Backslash,
            Key::Semicolon => Self::Semicolon,
            Key::Quote => Self::Quote,
            Key::Comma => Self::Comma,
            Key::Period => Self::Period,
            Key::Slash => Self::Slash,
            _ => return None,
        })
    }

    /// Windows virtual-key code (`VK_*`) for `RegisterHotKey` and `GetAsyncKeyState`.
    #[must_use]
    pub const fn virtual_key_code(self) -> u32 {
        match self {
            Self::A => 0x41,
            Self::B => 0x42,
            Self::C => 0x43,
            Self::D => 0x44,
            Self::E => 0x45,
            Self::F => 0x46,
            Self::G => 0x47,
            Self::H => 0x48,
            Self::I => 0x49,
            Self::J => 0x4A,
            Self::K => 0x4B,
            Self::L => 0x4C,
            Self::M => 0x4D,
            Self::N => 0x4E,
            Self::O => 0x4F,
            Self::P => 0x50,
            Self::Q => 0x51,
            Self::R => 0x52,
            Self::S => 0x53,
            Self::T => 0x54,
            Self::U => 0x55,
            Self::V => 0x56,
            Self::W => 0x57,
            Self::X => 0x58,
            Self::Y => 0x59,
            Self::Z => 0x5A,
            Self::Num0 => 0x30,
            Self::Num1 => 0x31,
            Self::Num2 => 0x32,
            Self::Num3 => 0x33,
            Self::Num4 => 0x34,
            Self::Num5 => 0x35,
            Self::Num6 => 0x36,
            Self::Num7 => 0x37,
            Self::Num8 => 0x38,
            Self::Num9 => 0x39,
            Self::F1 => 0x70,
            Self::F2 => 0x71,
            Self::F3 => 0x72,
            Self::F4 => 0x73,
            Self::F5 => 0x74,
            Self::F6 => 0x75,
            Self::F7 => 0x76,
            Self::F8 => 0x77,
            Self::F9 => 0x78,
            Self::F10 => 0x79,
            Self::F11 => 0x7A,
            Self::F12 => 0x7B,
            Self::F13 => 0x7C,
            Self::F14 => 0x7D,
            Self::F15 => 0x7E,
            Self::F16 => 0x7F,
            Self::F17 => 0x80,
            Self::F18 => 0x81,
            Self::F19 => 0x82,
            Self::F20 => 0x83,
            Self::F21 => 0x84,
            Self::F22 => 0x85,
            Self::F23 => 0x86,
            Self::F24 => 0x87,
            Self::Space => 0x20,
            Self::Enter => 0x0D,
            Self::Tab => 0x09,
            Self::Backspace => 0x08,
            Self::Insert => 0x2D,
            Self::Delete => 0x2E,
            Self::Home => 0x24,
            Self::End => 0x23,
            Self::PageUp => 0x21,
            Self::PageDown => 0x22,
            Self::ArrowUp => 0x26,
            Self::ArrowDown => 0x28,
            Self::ArrowLeft => 0x25,
            Self::ArrowRight => 0x27,
            Self::Minus => 0xBD,
            Self::Equals => 0xBB,
            Self::Backtick => 0xC0,
            Self::OpenBracket => 0xDB,
            Self::CloseBracket => 0xDD,
            Self::Backslash => 0xDC,
            Self::Semicolon => 0xBA,
            Self::Quote => 0xDE,
            Self::Comma => 0xBC,
            Self::Period => 0xBE,
            Self::Slash => 0xBF,
        }
    }

    /// Human-readable key label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
            Self::E => "E",
            Self::F => "F",
            Self::G => "G",
            Self::H => "H",
            Self::I => "I",
            Self::J => "J",
            Self::K => "K",
            Self::L => "L",
            Self::M => "M",
            Self::N => "N",
            Self::O => "O",
            Self::P => "P",
            Self::Q => "Q",
            Self::R => "R",
            Self::S => "S",
            Self::T => "T",
            Self::U => "U",
            Self::V => "V",
            Self::W => "W",
            Self::X => "X",
            Self::Y => "Y",
            Self::Z => "Z",
            Self::Num0 => "0",
            Self::Num1 => "1",
            Self::Num2 => "2",
            Self::Num3 => "3",
            Self::Num4 => "4",
            Self::Num5 => "5",
            Self::Num6 => "6",
            Self::Num7 => "7",
            Self::Num8 => "8",
            Self::Num9 => "9",
            Self::F1 => "F1",
            Self::F2 => "F2",
            Self::F3 => "F3",
            Self::F4 => "F4",
            Self::F5 => "F5",
            Self::F6 => "F6",
            Self::F7 => "F7",
            Self::F8 => "F8",
            Self::F9 => "F9",
            Self::F10 => "F10",
            Self::F11 => "F11",
            Self::F12 => "F12",
            Self::F13 => "F13",
            Self::F14 => "F14",
            Self::F15 => "F15",
            Self::F16 => "F16",
            Self::F17 => "F17",
            Self::F18 => "F18",
            Self::F19 => "F19",
            Self::F20 => "F20",
            Self::F21 => "F21",
            Self::F22 => "F22",
            Self::F23 => "F23",
            Self::F24 => "F24",
            Self::Space => "Space",
            Self::Enter => "Enter",
            Self::Tab => "Tab",
            Self::Backspace => "Backspace",
            Self::Insert => "Insert",
            Self::Delete => "Delete",
            Self::Home => "Home",
            Self::End => "End",
            Self::PageUp => "PageUp",
            Self::PageDown => "PageDown",
            Self::ArrowUp => "Up",
            Self::ArrowDown => "Down",
            Self::ArrowLeft => "Left",
            Self::ArrowRight => "Right",
            Self::Minus => "-",
            Self::Equals => "=",
            Self::Backtick => "`",
            Self::OpenBracket => "[",
            Self::CloseBracket => "]",
            Self::Backslash => "\\",
            Self::Semicolon => ";",
            Self::Quote => "'",
            Self::Comma => ",",
            Self::Period => ".",
            Self::Slash => "/",
        }
    }
}

/// A modifier + key combination bound to a global hotkey.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Facet)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "models the four standard OS hotkey modifier flags (Ctrl, Alt, Shift, Win)"
)]
pub struct HotkeyChord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: HotkeyKey,
}

impl HotkeyChord {
    /// Construct a chord from `egui` modifiers and key.
    #[must_use]
    pub const fn from_egui(modifiers: Modifiers, key: Key) -> Option<Self> {
        let Some(bound_key) = HotkeyKey::from_egui_key(key) else {
            return None;
        };
        Some(Self {
            ctrl: modifiers.ctrl,
            alt: modifiers.alt,
            shift: modifiers.shift,
            win: false,
            key: bound_key,
        })
    }

    /// Format the chord as a readable shortcut string (e.g. `"Ctrl + Shift + G"` or `"F9"`).
    #[must_use]
    pub fn display_label(self) -> String {
        let mut out = String::new();
        for (held, name) in [
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
            (self.win, "Win"),
        ] {
            if held {
                if !out.is_empty() {
                    out.push_str(" + ");
                }
                out.push_str(name);
            }
        }
        if !out.is_empty() {
            out.push_str(" + ");
        }
        out.push_str(self.key.label());
        out
    }
}

/// Format currently held `egui` modifiers during live key capture.
#[must_use]
pub fn format_held_modifiers(modifiers: Modifiers) -> String {
    let mut out = String::new();
    for (held, name) in [
        (modifiers.ctrl, "Ctrl"),
        (modifiers.alt, "Alt"),
        (modifiers.shift, "Shift"),
    ] {
        if held {
            if !out.is_empty() {
                out.push_str(" + ");
            }
            out.push_str(name);
        }
    }
    out
}

/// One persisted hotkey binding.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct HotkeyBinding {
    pub id: u32,
    pub action: HotkeyAction,
    pub chord: HotkeyChord,
}

/// Persisted list of user-configured global hotkeys.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HotkeyConfig {
    pub bindings: Vec<HotkeyBinding>,
}

#[derive(Facet)]
struct VersionHeader {
    #[facet(default = RawJson::new("0"))]
    schema_version: RawJson<'static>,
}

#[derive(Facet)]
#[facet(deny_unknown_fields)]
struct HotkeyConfigV1 {
    schema_version: u32,
    bindings: Vec<HotkeyBinding>,
}

impl HotkeyConfig {
    /// Load persisted hotkeys from `AppHome/hotkeys.json`, returning an empty config if missing.
    ///
    /// # Errors
    ///
    /// Returns an error if the file exists but cannot be read or parsed.
    pub fn load(app_home: &AppHome) -> Result<Self> {
        let path = app_home.file_path(HOTKEYS_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => Self::decode(&bytes)
                .wrap_err_with(|| format!("invalid hotkey config at {}", path.display())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).wrap_err_with(|| format!("reading {}", path.display())),
        }
    }

    /// Save hotkeys atomically to `AppHome/hotkeys.json`.
    ///
    /// # Errors
    ///
    /// Returns an error if the config directory or file cannot be written.
    pub fn save(&self, app_home: &AppHome) -> Result<()> {
        let encoded = self.encode()?;
        app_home.ensure_dir()?;
        let temporary = app_home.file_path(&format!(".hotkeys-{}.tmp", uuid::Uuid::new_v4()));
        let result: Result<()> = (|| {
            std::fs::write(&temporary, encoded)?;
            std::fs::rename(&temporary, app_home.file_path(HOTKEYS_FILE))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result.wrap_err("saving hotkey config")
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let header: VersionHeader = facet_json::from_slice(bytes)?;
        let version = header
            .schema_version
            .as_str()
            .trim()
            .parse::<u32>()
            .wrap_err("hotkey config schema_version must be an unsigned JSON integer")?;
        if version != CURRENT_SCHEMA_VERSION {
            bail!("unsupported hotkey config schema_version {version}");
        }
        let parsed: HotkeyConfigV1 = facet_json::from_slice(bytes)?;
        Ok(Self {
            bindings: parsed.bindings,
        })
    }

    fn encode(&self) -> Result<String> {
        Ok(facet_json::to_string_pretty(&HotkeyConfigV1 {
            schema_version: CURRENT_SCHEMA_VERSION,
            bindings: self.bindings.clone(),
        })?)
    }

    fn next_id(&self) -> u32 {
        self.bindings
            .iter()
            .map(|binding| binding.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }
}

/// Shared transcript formatting toggles mirrored from the Live view for background hotkey runs.
#[derive(Debug)]
pub struct TranscriptCopyOptions {
    text_mode: AtomicU8,
    show_timestamps: AtomicBool,
}

impl Default for TranscriptCopyOptions {
    fn default() -> Self {
        Self {
            text_mode: AtomicU8::new(TranscriptTextMode::WordsAndIpa.to_u8()),
            show_timestamps: AtomicBool::new(false),
        }
    }
}

impl TranscriptCopyOptions {
    /// Mirror the current Live view display options.
    pub fn update(&self, text_mode: TranscriptTextMode, show_timestamps: bool) {
        self.text_mode.store(text_mode.to_u8(), Ordering::Relaxed);
        self.show_timestamps
            .store(show_timestamps, Ordering::Relaxed);
    }

    /// Update the transcript text mode used in overlay preview and clipboard output.
    pub fn set_text_mode(&self, text_mode: TranscriptTextMode) {
        self.text_mode.store(text_mode.to_u8(), Ordering::Relaxed);
    }

    #[must_use]
    pub fn text_mode(&self) -> TranscriptTextMode {
        TranscriptTextMode::from_u8(self.text_mode.load(Ordering::Relaxed))
    }

    #[must_use]
    pub fn show_timestamps(&self) -> bool {
        self.show_timestamps.load(Ordering::Relaxed)
    }
}

/// Registration status for a single hotkey binding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RegistrationStatus {
    Active,
    Paused,
    Failed(String),
    Unsupported,
}

/// Human-readable feedback from the most recent global hotkey trigger.
#[derive(Clone, Debug)]
pub struct TriggerFeedback {
    pub at: DateTime<Local>,
    pub message: String,
    pub ok: bool,
}

/// Lifecycle phase of the floating dictation overlay popup.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OverlayPhase {
    #[default]
    Hidden,
    Listening,
    Finishing,
}

/// Snapshot of the floating dictation overlay state shared with the native overlay thread.
#[derive(Clone, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "overlay snapshot carries independent UI readiness and toggle flags"
)]
pub struct OverlayState {
    pub phase: OverlayPhase,
    pub(crate) activation: Option<Arc<crate::live_microphone::Activation>>,
    pub hotkey_label: String,
    pub open_generation: u64,
    pub request_start_session: bool,
    pub(crate) request_appendix: bool,
    pub(crate) appendix_available: bool,
    pub(crate) has_appendix: bool,
    pub(crate) text_mode: TranscriptTextMode,
    pub(crate) text_mode_override: Option<TranscriptTextMode>,
    pub(crate) delivery: crate::transcript_batcher::DeliveryOptions,
    pub(crate) delivery_changed: bool,
    pub(crate) delivery_text_mode_override: Option<TranscriptTextMode>,
    pub(crate) dot_ready: bool,
    pub(crate) dot_armed: bool,
    pub(crate) dot_arming: bool,
    pub(crate) arm_request: Option<bool>,
}

impl OverlayState {
    pub(crate) fn close(&mut self) {
        if let Some(clock) = &self.activation {
            clock.finish_input();
            if !clock.overlay_only.load(Ordering::Acquire) {
                clock.report();
            }
        }
        self.request_start_session = false;
        self.phase = OverlayPhase::Hidden;
    }

    pub(crate) fn owns_input(&self) -> bool {
        self.activation
            .as_ref()
            .is_some_and(|clock| clock.overlay_only.load(Ordering::Acquire))
    }

    pub(crate) fn draining_input(&self) -> bool {
        self.activation.as_ref().is_some_and(|clock| {
            clock.overlay_only.load(Ordering::Acquire) && !clock.ended.load(Ordering::Acquire)
        })
    }
}

impl Default for OverlayState {
    fn default() -> Self {
        Self {
            phase: OverlayPhase::default(),
            activation: None,
            hotkey_label: String::new(),
            open_generation: 0,
            request_start_session: false,
            request_appendix: false,
            appendix_available: false,
            has_appendix: false,
            text_mode: TranscriptTextMode::WordsAndIpa,
            text_mode_override: None,
            delivery: crate::transcript_batcher::DeliveryOptions::default(),
            delivery_changed: false,
            delivery_text_mode_override: None,
            dot_ready: false,
            dot_armed: false,
            dot_arming: false,
            arm_request: None,
        }
    }
}

/// Cycle the overlay transcript text mode (`Words -> Words+IPA -> IPA only -> Words`)
/// immediately during an active `Listening` session.
///
/// Updates `copy_options` (so the live preview and paste/copy-on-finish reflect the
/// change immediately), queues a pending override for Studio's Live view selector,
/// and queues a Dot delivery text-mode override so both paste-on-close and Dot
/// sharing honor the overlay selection.
pub(crate) fn cycle_overlay_text_mode(
    shared: &Arc<Mutex<SharedHotkeyState>>,
    copy_options: &TranscriptCopyOptions,
    expected_generation: u64,
) -> Option<TranscriptTextMode> {
    let mut state = shared.lock().ok()?;
    let overlay = &mut state.overlay;
    if overlay.phase != OverlayPhase::Listening || overlay.open_generation != expected_generation {
        return None;
    }
    let next = copy_options.text_mode().next();
    copy_options.set_text_mode(next);
    overlay.text_mode = next;
    overlay.text_mode_override = Some(next);
    overlay.delivery.text_mode = next;
    overlay.delivery_text_mode_override = Some(next);
    Some(next)
}

/// Synchronize native overlay delivery toggles and text-mode overrides into `options`.
pub(crate) fn sync_delivery_state(
    shared: &Arc<Mutex<SharedHotkeyState>>,
    options: &mut crate::transcript_batcher::DeliveryOptions,
    ready: bool,
    armed: bool,
    arming: bool,
) -> Option<bool> {
    let mut shared = shared.lock().ok()?;
    let overlay = &mut shared.overlay;
    if overlay.delivery_changed {
        options.paste_on_close = overlay.delivery.paste_on_close;
        options.continuous = overlay.delivery.continuous;
        overlay.delivery_changed = false;
    }
    if let Some(text_mode) = overlay.delivery_text_mode_override.take() {
        options.text_mode = text_mode;
    }
    overlay.delivery = *options;
    overlay.dot_ready = ready;
    overlay.dot_armed = armed;
    overlay.dot_arming = arming;
    overlay
        .arm_request
        .take()
        .filter(|enabled| !enabled || (ready && overlay.phase == OverlayPhase::Listening))
}

/// Bidirectionally synchronize Studio's Live view text mode with overlay clicks and `copy_options`.
pub(crate) fn sync_copy_options_state(
    shared: &Arc<Mutex<SharedHotkeyState>>,
    copy_options: &TranscriptCopyOptions,
    text_mode: &mut TranscriptTextMode,
    show_timestamps: bool,
) {
    if let Ok(mut state) = shared.lock() {
        if let Some(overlay_value) = state.overlay.text_mode_override.take() {
            *text_mode = overlay_value;
        }
        state.overlay.text_mode = *text_mode;
    }
    copy_options.update(*text_mode, show_timestamps);
}

#[derive(Debug, Default)]
pub(crate) struct SharedHotkeyState {
    pub bindings: Vec<HotkeyBinding>,
    pub paused: bool,
    pub statuses: HashMap<u32, RegistrationStatus>,
    pub last_feedback: Option<TriggerFeedback>,
    pub overlay: OverlayState,
}

/// Prepare a fresh document if needed, rotate auto-saved transcripts for the overlay
/// session, and mark the native dictation overlay as Listening.
pub(crate) fn open_dictation_overlay(
    shared: &Arc<Mutex<SharedHotkeyState>>,
    studio: &Arc<Mutex<StudioData>>,
    rotate_signal: &Arc<TranscriptRotateSignal>,
    hotkey_label: String,
    clock: Arc<crate::live_microphone::Activation>,
) {
    let opened_at = clock.opened_utc;
    let mut handled = false;
    rotate_signal.request_rotate(opened_at);
    if let Ok(mut data) = studio.lock() {
        if !data.active_document().is_empty() {
            data.new_document();
        }
        data.return_to_live_document();
        handled = data.activate_overlay(studio, &clock);
        #[cfg(feature = "dot")]
        data.dot_batches.open_popup(opened_at.timestamp_micros());
    }
    if let Ok(mut state) = shared.lock() {
        state.overlay.phase = OverlayPhase::Listening;
        state.overlay.hotkey_label = hotkey_label;
        state.overlay.open_generation = state.overlay.open_generation.wrapping_add(1);
        state.overlay.activation = Some(clock);
        state.overlay.request_start_session = !handled;
        state.overlay.request_appendix = false;
    }
}

/// Execute `CopyNewDocAndPaste` against `StudioData`, only starting a new document if
/// copying to the clipboard succeeds.
pub(crate) fn copy_active_transcript_and_start_new_doc(
    studio: &Arc<Mutex<StudioData>>,
    options: &TranscriptCopyOptions,
    expected: Option<CopyRevision>,
    write_clipboard: impl FnOnce(&str) -> Result<(), String>,
) -> Result<Option<(usize, u64)>, String> {
    let (mut transcript, snapshot) = {
        let data = studio
            .lock()
            .map_err(|error| format!("studio state lock poisoned: {error}"))?;
        let doc = data.active_document();
        let snapshot = CopyRevision::from(doc);
        if expected.is_some_and(|approved| approved != snapshot) {
            return Err(
                "Document or appendix changed while finishing. Review it in Studio.".into(),
            );
        }
        let active_utterances = &doc.utterances;
        let show_timestamps = options.show_timestamps();
        let segments =
            format_transcript_segments(active_utterances, options.text_mode(), show_timestamps);
        (
            crate::composition::compose_interwoven_with_timestamps(
                &segments,
                doc.appendix.entries(),
                show_timestamps,
            ),
            snapshot,
        )
    };
    if transcript.is_empty() {
        return Ok(None);
    }
    if !transcript.ends_with('\n') {
        transcript.push('\n');
    }
    write_clipboard(&transcript)?;
    let new_sequence = {
        let mut data = studio
            .lock()
            .map_err(|error| format!("studio state lock poisoned: {error}"))?;
        let current = data.active_document();
        if CopyRevision::from(current) != snapshot {
            return Err("Document changed during copy. Snapshot copied only. Review the current text before pasting.".into());
        }
        data.new_document();
        data.active_document().sequence
    };
    Ok(Some((snapshot.lines, new_sequence)))
}

/// Format a concise status message after `CopyNewDocAndPaste` runs.
#[must_use]
pub(crate) fn format_copy_paste_feedback(
    line_count: usize,
    new_sequence: u64,
    pasted: bool,
) -> String {
    if line_count == 0 {
        let suffix = if pasted { " and pasted" } else { "" };
        return format!("Copied typed appendix and started Doc {new_sequence}{suffix}");
    }
    let mut out = String::new();
    let unit = if line_count == 1 { "line" } else { "lines" };
    if pasted {
        let _ = write!(
            out,
            "Copied {line_count} {unit}, started Doc {new_sequence}, and pasted"
        );
    } else {
        let _ = write!(
            out,
            "Copied {line_count} {unit} and started Doc {new_sequence}"
        );
    }
    out
}

/// Owns persisted hotkey bindings, the native dictation overlay, and the global listener.
pub struct HotkeyManager {
    app_home: AppHome,
    config: HotkeyConfig,
    shared: Arc<Mutex<SharedHotkeyState>>,
    copy_options: Arc<TranscriptCopyOptions>,
    overlay: DictationOverlay,
    last_error: Option<String>,
    #[cfg(windows)]
    listener: Option<win32_listener::Win32HotkeyListener>,
}

impl std::fmt::Debug for HotkeyManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HotkeyManager")
            .field("binding_count", &self.config.bindings.len())
            .field("last_error", &self.last_error)
            .finish_non_exhaustive()
    }
}

impl HotkeyManager {
    /// Load saved hotkeys from `app_home` and start the global listener.
    #[must_use]
    pub fn new(
        app_home: AppHome,
        studio: Arc<Mutex<StudioData>>,
        flush_signal: Arc<SpeechFlushSignal>,
        rotate_signal: Arc<TranscriptRotateSignal>,
        ctx: Context,
    ) -> Self {
        let (config, load_error) = match HotkeyConfig::load(&app_home) {
            Ok(config) => (config, None),
            Err(error) => {
                warn!("failed to load hotkeys.json: {error:#}");
                (HotkeyConfig::default(), Some(error.to_string()))
            }
        };
        let shared = Arc::new(Mutex::new(SharedHotkeyState {
            bindings: config.bindings.clone(),
            paused: false,
            statuses: HashMap::new(),
            last_feedback: None,
            overlay: OverlayState::default(),
        }));
        let copy_options = Arc::new(TranscriptCopyOptions::default());
        let overlay = DictationOverlay::start(
            Arc::clone(&shared),
            Arc::clone(&studio),
            Arc::clone(&copy_options),
            ctx.clone(),
        );

        #[cfg(windows)]
        let listener = win32_listener::Win32HotkeyListener::start(
            Arc::clone(&shared),
            studio,
            flush_signal,
            rotate_signal,
            Arc::clone(&copy_options),
            overlay.notifier(),
            ctx,
        );
        #[cfg(not(windows))]
        let _ = (studio, flush_signal, rotate_signal, ctx);

        let manager = Self {
            app_home,
            config,
            shared,
            copy_options,
            overlay,
            last_error: load_error,
            #[cfg(windows)]
            listener,
        };
        manager.notify_listener();
        manager
    }

    /// Native popup changes are consumed once. Never serialize session consent.
    pub(crate) fn sync_delivery(
        &self,
        options: &mut crate::transcript_batcher::DeliveryOptions,
        ready: bool,
        armed: bool,
        arming: bool,
    ) -> Option<bool> {
        sync_delivery_state(&self.shared, options, ready, armed, arming)
    }

    /// Snapshot of the floating dictation overlay state.
    #[must_use]
    pub fn overlay_state(&self) -> OverlayState {
        self.shared
            .lock()
            .map_or_default(|state| state.overlay.clone())
    }

    /// Consume a pending request to ensure live capture is running for the overlay.
    #[must_use]
    pub(crate) fn take_overlay_start_request(&self, generation: u64, overlay_only: bool) -> bool {
        self.shared.lock().is_ok_and(|mut state| {
            let overlay = &mut state.overlay;
            if overlay.open_generation != generation
                || overlay.phase != OverlayPhase::Listening
                || !std::mem::take(&mut overlay.request_start_session)
            {
                return false;
            }
            if let Some(timer) = &overlay.activation {
                timer.overlay_only.store(overlay_only, Ordering::Release);
            }
            true
        })
    }

    pub(crate) fn take_appendix_request(&self, generation: u64) -> bool {
        self.shared.lock().is_ok_and(|mut s| {
            s.overlay.phase == OverlayPhase::Listening
                && s.overlay.open_generation == generation
                && std::mem::take(&mut s.overlay.request_appendix)
        })
    }

    /// Dismiss the floating dictation overlay without pasting.
    pub fn dismiss_overlay(&self) {
        if let Ok(mut state) = self.shared.lock() {
            state.overlay.close();
        }
        self.overlay.notifier().notify();
    }

    /// Synchronize Live view transcript formatting options (`Words` / `Words + IPA` / `IPA only`,
    /// `Timestamps`) bidirectionally with the floating overlay's text-mode pill.
    pub fn sync_copy_options(&self, text_mode: &mut TranscriptTextMode, show_timestamps: bool) {
        sync_copy_options_state(&self.shared, &self.copy_options, text_mode, show_timestamps);
    }

    /// Temporarily pause or resume global hotkeys (used while capturing a new keybinding).
    pub fn set_paused(&self, paused: bool) {
        let changed = self.shared.lock().is_ok_and(|mut state| {
            if state.paused == paused {
                false
            } else {
                state.paused = paused;
                true
            }
        });
        if changed {
            self.notify_listener();
        }
    }

    /// Current persisted hotkey bindings.
    #[must_use]
    pub fn bindings(&self) -> &[HotkeyBinding] {
        &self.config.bindings
    }

    /// Most recent config/validation error, if any.
    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Clear any displayed config/validation error.
    pub fn clear_error(&mut self) {
        self.last_error = None;
    }

    /// Registration status for `binding_id`.
    #[must_use]
    pub fn registration_status(&self, binding_id: u32) -> RegistrationStatus {
        let Ok(state) = self.shared.lock() else {
            return RegistrationStatus::Unsupported;
        };
        if state.paused {
            return RegistrationStatus::Paused;
        }
        state
            .statuses
            .get(&binding_id)
            .cloned()
            .unwrap_or(RegistrationStatus::Unsupported)
    }

    /// Most recent trigger feedback, if a global hotkey has fired this session.
    #[must_use]
    pub fn last_feedback(&self) -> Option<TriggerFeedback> {
        self.shared
            .lock()
            .ok()
            .and_then(|state| state.last_feedback.clone())
    }

    /// Add a new hotkey binding, persist it, and register it globally.
    pub fn add_binding(&mut self, action: HotkeyAction, chord: HotkeyChord) -> bool {
        if self
            .config
            .bindings
            .iter()
            .any(|existing| existing.chord == chord)
        {
            self.last_error = Some(format!("{} is already bound.", chord.display_label()));
            return false;
        }
        let id = self.config.next_id();
        self.config
            .bindings
            .push(HotkeyBinding { id, action, chord });
        self.persist_and_sync();
        true
    }

    /// Rebind an existing hotkey to a new key chord, persist it, and re-register globally.
    pub fn rebind(&mut self, id: u32, chord: HotkeyChord) -> bool {
        if self
            .config
            .bindings
            .iter()
            .any(|existing| existing.id != id && existing.chord == chord)
        {
            self.last_error = Some(format!("{} is already bound.", chord.display_label()));
            return false;
        }
        let Some(binding) = self.config.bindings.iter_mut().find(|item| item.id == id) else {
            return false;
        };
        binding.chord = chord;
        self.persist_and_sync();
        true
    }

    /// Change the action on an existing hotkey binding and persist it.
    pub fn set_action(&mut self, id: u32, action: HotkeyAction) {
        let Some(binding) = self.config.bindings.iter_mut().find(|item| item.id == id) else {
            return;
        };
        if binding.action == action {
            return;
        }
        binding.action = action;
        self.persist_and_sync();
    }

    /// Remove a hotkey binding, persist, and unregister it globally.
    pub fn remove_binding(&mut self, id: u32) {
        let before = self.config.bindings.len();
        self.config.bindings.retain(|binding| binding.id != id);
        if self.config.bindings.len() != before {
            self.persist_and_sync();
        }
    }

    /// Stop the background listener and native overlay cleanly.
    pub fn shutdown(&mut self) {
        #[cfg(windows)]
        if let Some(mut listener) = self.listener.take() {
            listener.shutdown();
        }
        self.overlay.shutdown();
    }

    fn persist_and_sync(&mut self) {
        self.last_error = match self.config.save(&self.app_home) {
            Ok(()) => None,
            Err(error) => {
                warn!("failed to save hotkeys.json: {error:#}");
                Some(error.to_string())
            }
        };
        if let Ok(mut state) = self.shared.lock() {
            state.bindings.clone_from(&self.config.bindings);
        }
        self.notify_listener();
    }

    fn notify_listener(&self) {
        #[cfg(windows)]
        if let Some(listener) = &self.listener {
            listener.request_sync();
        }
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_egui::session::StudioSource;
    use crate::ui_egui::session::TranscriptUtterance;
    use crate::ui_egui::utterance_dot_state::UtteranceDotState;
    use chrono::TimeDelta;

    #[test]
    fn hotkey_config_round_trips_on_disk() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!(
            "teamy-transcriber-hotkeys-test-{}",
            uuid::Uuid::new_v4()
        ));
        let app_home = AppHome(temp_dir.clone());
        assert_eq!(HotkeyConfig::load(&app_home)?, HotkeyConfig::default());

        let config = HotkeyConfig {
            bindings: vec![
                HotkeyBinding {
                    id: 1,
                    action: HotkeyAction::CopyNewDocAndPaste,
                    chord: HotkeyChord {
                        ctrl: true,
                        alt: false,
                        shift: true,
                        win: false,
                        key: HotkeyKey::G,
                    },
                },
                HotkeyBinding {
                    id: 2,
                    action: HotkeyAction::CopyNewDocAndPaste,
                    chord: HotkeyChord {
                        ctrl: false,
                        alt: false,
                        shift: false,
                        win: false,
                        key: HotkeyKey::F9,
                    },
                },
            ],
        };
        config.save(&app_home)?;
        let loaded = HotkeyConfig::load(&app_home)?;
        assert_eq!(loaded, config);

        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn chord_display_labels_are_clean_and_predictable() {
        let combo = HotkeyChord {
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
            key: HotkeyKey::Space,
        };
        assert_eq!(combo.display_label(), "Ctrl + Shift + Space");

        let single = HotkeyChord {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key: HotkeyKey::F9,
        };
        assert_eq!(single.display_label(), "F9");
    }

    #[test]
    fn copy_and_new_doc_action_skips_empty_and_rotates_non_empty_doc() {
        let studio = Arc::new(Mutex::new(StudioData::default()));
        let options = TranscriptCopyOptions::default();

        assert_eq!(
            copy_active_transcript_and_start_new_doc(&studio, &options, None, |_| Ok(())),
            Ok(None)
        );

        let before = CopyRevision::from(studio.lock().unwrap().active_document());
        studio
            .lock()
            .expect("studio lock")
            .documents
            .last_mut()
            .expect("default studio has an active document")
            .utterances
            .push(TranscriptUtterance {
                utterance_seq: 1,
                speaker: None,
                at: Utc::now(),
                source: StudioSource::Microphone,
                words: "Hello Gemini".to_owned(),
                phonemes: "həloʊ".to_owned(),
                dot_state: UtteranceDotState::NotTargeted,
                detailed_transcript_path: None,
            });

        // A window finalized during drain is eligible. Speech added
        // between completion and the snapshot must not enter the paste.
        let after = CopyRevision::from(studio.lock().unwrap().active_document());
        assert_eq!(
            before.after_drain(studio.lock().unwrap().active_document()),
            after
        );
        let mut touched = false;
        let error =
            copy_active_transcript_and_start_new_doc(&studio, &options, Some(before), |_| {
                touched = true;
                Ok(())
            })
            .unwrap_err();
        assert!(error.contains("changed") && !touched);

        // Clipboard failure must not rotate away the active document.
        let _err = copy_active_transcript_and_start_new_doc(&studio, &options, None, |_| {
            Err("busy".to_owned())
        })
        .expect_err("clipboard error should bubble up");
        assert_eq!(studio.lock().expect("studio lock").documents.len(), 1);

        let mut copied = String::new();
        let outcome = copy_active_transcript_and_start_new_doc(&studio, &options, None, |text| {
            copied = text.to_owned();
            Ok(())
        })
        .expect("clipboard write should succeed");
        assert_eq!(outcome, Some((1, 2)));
        assert_eq!(copied, "Hello Gemini\n  /həloʊ/\n");

        let data = studio.lock().expect("studio lock");
        assert_eq!(data.documents.len(), 2);
        assert!(data.active_document().is_empty());
    }

    #[test]
    fn opening_dictation_overlay_requests_transcript_rotation_and_new_session_start() {
        let shared = Arc::new(Mutex::new(SharedHotkeyState::default()));
        let studio = Arc::new(Mutex::new(StudioData::default()));
        let rotate_signal = Arc::new(TranscriptRotateSignal::default());

        open_dictation_overlay(
            &shared,
            &studio,
            &rotate_signal,
            "F9".to_owned(),
            Arc::new(crate::live_microphone::Activation::new()),
        );

        let state = shared.lock().expect("shared hotkey state lock");
        assert_eq!(state.overlay.phase, OverlayPhase::Listening);
        assert!(state.overlay.request_start_session);
        assert_eq!(state.overlay.open_generation, 1);
        drop(state);

        // Windows finishing at or after overlay open trigger transcript pair rotation.
        assert!(
            rotate_signal
                .take_if_due(Utc::now() + TimeDelta::seconds(1))
                .is_some()
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the simulated overlay interactions and their assertions form one ordered session"
    )]
    fn cycling_overlay_text_mode_updates_copy_paste_studio_and_dot_delivery() {
        let shared = Arc::new(Mutex::new(SharedHotkeyState::default()));
        let studio = Arc::new(Mutex::new(StudioData::default()));
        let rotate_signal = Arc::new(TranscriptRotateSignal::default());
        let copy_options = Arc::new(TranscriptCopyOptions::default());
        let mut studio_text_mode = TranscriptTextMode::WordsAndIpa;

        open_dictation_overlay(
            &shared,
            &studio,
            &rotate_signal,
            "F9".to_owned(),
            Arc::new(crate::live_microphone::Activation::new()),
        );
        let generation = shared.lock().expect("shared lock").overlay.open_generation;

        // Stale generation click is ignored.
        assert_eq!(
            cycle_overlay_text_mode(&shared, &copy_options, generation.wrapping_add(1)),
            None
        );
        assert_eq!(copy_options.text_mode(), TranscriptTextMode::WordsAndIpa);

        // Push an utterance with both words and IPA.
        let push_sample = |seq: u64, words: &str, phonemes: &str| {
            studio
                .lock()
                .expect("studio lock")
                .documents
                .last_mut()
                .expect("active document")
                .utterances
                .push(TranscriptUtterance {
                    utterance_seq: seq,
                    speaker: None,
                    at: Utc::now(),
                    source: StudioSource::Microphone,
                    words: words.to_owned(),
                    phonemes: phonemes.to_owned(),
                    dot_state: UtteranceDotState::NotTargeted,
                    detailed_transcript_path: None,
                });
        };

        // Click 1: WordsAndIpa -> IpaOnly immediately for preview, copy/paste, Studio, and Dot.
        assert_eq!(
            cycle_overlay_text_mode(&shared, &copy_options, generation),
            Some(TranscriptTextMode::IpaOnly)
        );
        assert_eq!(copy_options.text_mode(), TranscriptTextMode::IpaOnly);
        assert_eq!(
            shared
                .lock()
                .expect("shared lock")
                .overlay
                .delivery_text_mode_override,
            Some(TranscriptTextMode::IpaOnly)
        );
        push_sample(1, "Blue bird", "bluː bɜːd");
        let mut copied_ipa_only = String::new();
        assert_eq!(
            copy_active_transcript_and_start_new_doc(&studio, &copy_options, None, |text| {
                copied_ipa_only = text.to_owned();
                Ok(())
            }),
            Ok(Some((1, 2)))
        );
        assert_eq!(copied_ipa_only, "/bluː bɜːd/\n");
        assert!(!copied_ipa_only.contains("Blue bird"));

        // Words-only utterance in IpaOnly mode skips copy without leaking English words or rotating doc.
        push_sample(2, "English only without phonemes", "");
        let mut leaked = false;
        assert_eq!(
            copy_active_transcript_and_start_new_doc(&studio, &copy_options, None, |_| {
                leaked = true;
                Ok(())
            }),
            Ok(None)
        );
        assert!(!leaked);
        assert_eq!(
            studio
                .lock()
                .expect("studio lock")
                .active_document()
                .sequence,
            2
        );

        // Studio Live view selector syncs cleanly to IpaOnly without overwriting the overlay cycle.
        sync_copy_options_state(&shared, &copy_options, &mut studio_text_mode, false);
        assert_eq!(studio_text_mode, TranscriptTextMode::IpaOnly);
        assert_eq!(copy_options.text_mode(), TranscriptTextMode::IpaOnly);

        // Dot delivery options consume the overlay text-mode override without touching other fields.
        let mut delivery_options = crate::transcript_batcher::DeliveryOptions {
            paste_on_close: false,
            continuous: true,
            ..Default::default()
        };
        assert_eq!(
            sync_delivery_state(&shared, &mut delivery_options, true, true, false),
            None
        );
        assert_eq!(delivery_options.text_mode, TranscriptTextMode::IpaOnly);
        assert!(!delivery_options.paste_on_close);
        assert!(delivery_options.continuous);

        // Click 2: IpaOnly -> Words immediately.
        assert_eq!(
            cycle_overlay_text_mode(&shared, &copy_options, generation),
            Some(TranscriptTextMode::Words)
        );
        assert_eq!(copy_options.text_mode(), TranscriptTextMode::Words);
        let mut copied_words_only = String::new();
        assert_eq!(
            copy_active_transcript_and_start_new_doc(&studio, &copy_options, None, |text| {
                copied_words_only = text.to_owned();
                Ok(())
            }),
            Ok(Some((1, 3)))
        );
        assert_eq!(copied_words_only, "English only without phonemes\n");

        // Click 3: Words -> WordsAndIpa immediately.
        assert_eq!(
            cycle_overlay_text_mode(&shared, &copy_options, generation),
            Some(TranscriptTextMode::WordsAndIpa)
        );
        assert_eq!(copy_options.text_mode(), TranscriptTextMode::WordsAndIpa);
        push_sample(3, "Blue bird", "bluː bɜːd");
        let mut copied_with_ipa = String::new();
        assert_eq!(
            copy_active_transcript_and_start_new_doc(&studio, &copy_options, None, |text| {
                copied_with_ipa = text.to_owned();
                Ok(())
            }),
            Ok(Some((1, 4)))
        );
        assert_eq!(copied_with_ipa, "Blue bird\n  /bluː bɜːd/\n");

        // Studio syncs back to WordsAndIpa, then a Studio selector switch propagates back to overlay/copy.
        sync_copy_options_state(&shared, &copy_options, &mut studio_text_mode, false);
        assert_eq!(studio_text_mode, TranscriptTextMode::WordsAndIpa);
        studio_text_mode = TranscriptTextMode::IpaOnly;
        sync_copy_options_state(&shared, &copy_options, &mut studio_text_mode, false);
        assert_eq!(copy_options.text_mode(), TranscriptTextMode::IpaOnly);
        assert_eq!(
            shared.lock().expect("shared lock").overlay.text_mode,
            TranscriptTextMode::IpaOnly
        );

        // Once Finishing, overlay mode clicks are ignored.
        shared.lock().expect("shared lock").overlay.phase = OverlayPhase::Finishing;
        assert_eq!(
            cycle_overlay_text_mode(&shared, &copy_options, generation),
            None
        );
    }
}
