use crate::ui_egui::nav::PageKind;
use facet::Facet;

/// Result of switching an open Studio window to a specific page.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct WindowPageReport {
    /// Active Studio navigation page after the request was applied.
    pub page: PageKind,
    /// Win32 window handle reported by the Studio window, if known.
    pub hwnd: Option<isize>,
}
