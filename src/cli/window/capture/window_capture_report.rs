use facet::Facet;
use std::path::PathBuf;

/// Result of capturing a Studio window frame to a PNG file.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct WindowCaptureReport {
    /// Absolute or caller-relative path where the PNG was atomically saved.
    pub path: PathBuf,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Encoded PNG file size in bytes.
    pub bytes: usize,
    /// Win32 window handle reported by the capturing Studio window, if known.
    pub hwnd: Option<isize>,
}
