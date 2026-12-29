//! Small CPU-only egui 0.36.2 rasterizer from Teamy Git, MPL-2.0.
//! No path dependency on another checkout or graphics-device fallback.
#![forbid(unsafe_code)]
mod software_painter;
mod texture;
mod triangle;
pub(super) use software_painter::SoftwarePainter;
