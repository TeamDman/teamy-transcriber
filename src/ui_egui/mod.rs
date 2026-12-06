//! Shared `egui` toolkit re-exports for the desktop front end.
//!
//! Capture, telemetry, and transcription code stay UI-agnostic; the `egui`
//! application builds its views on this single import path.
pub use eframe::egui;
pub use egui_extras;
