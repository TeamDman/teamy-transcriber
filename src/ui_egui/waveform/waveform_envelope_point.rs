//! One horizontal envelope sample produced by [`super::WaveformViewport`].

/// Continuous floating-point screen X coordinate and linear peak amplitude.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WaveformEnvelopePoint {
    pub x: f32,
    pub peak: f32,
}
