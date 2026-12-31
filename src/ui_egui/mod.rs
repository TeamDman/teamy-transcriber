//! `eframe`/`egui` live studio application.
//!
//! `egui` is re-exported from `eframe::egui` so every module inside the
//! application builds its views on this single import path.
mod app;
pub mod audio_player;
pub mod command_palette;
pub mod control_bar;
pub mod control_bar_state;
pub mod daemon_bridge;
#[cfg(feature = "dot")]
mod dot_delivery;
pub mod dot_delivery_cursor;
#[cfg(feature = "dot")]
mod dot_request_watcher;
pub mod fonts;
pub(crate) mod headless;
pub mod hotkeys;
pub mod icons;
pub(crate) mod monitor_work_area;
pub mod nav;
pub mod overlay;
pub(crate) mod screen_rect;
pub mod session;
mod speech_picker;
pub mod studio_settings;
pub mod theme;
pub mod transcript_directory;
pub mod tray;
pub mod utterance_dot_state;
pub mod views;
pub(crate) mod waveform;
pub(crate) mod win32_window;
pub(crate) mod window_capture;
pub mod window_icon;
pub(crate) mod window_placement;
pub use app::run;
pub(crate) use app::run_with_capture;
pub use eframe::egui;
pub use egui_extras;
