//! Shared rolling waveform projection and world-time stable envelope grouping.
//!
//! Both Studio's `egui` waveform views and the floating Win32 dictation overlay
//! use this projection so bin grouping, display lag, pause splitting, and idle
//! freeze behave identically across front ends.

mod waveform_envelope_point;
mod waveform_viewport;

pub(crate) use waveform_envelope_point::WaveformEnvelopePoint;
pub(crate) use waveform_viewport::WaveformViewport;
