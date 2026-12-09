//! Shared `egui` toolkit re-exports for the desktop front end.
//!
//! Capture, telemetry, and transcription code stay UI-agnostic; the `egui`
//! application builds its views on this single import path.
mod app;
pub mod audio_player;
pub mod chrome;
pub mod control_bar;
pub mod fonts;
pub mod icons;
pub mod session;
pub mod theme;
pub mod views;
mod win32_window;
pub use app::run;
pub use eframe::egui;
pub use egui_extras;
