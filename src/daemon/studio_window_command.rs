use super::studio_capture_region::StudioCaptureRegion;
use crate::ui_egui::nav::PageKind;
use facet::Facet;

/// Control command dispatched by [`super::DaemonHost`] to an attached Studio window.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
#[facet(tag = "kind", rename_all = "snake_case")]
#[repr(u8)]
pub enum StudioWindowCommand {
    /// Switch the Studio window's active navigation page.
    SelectPage { page: PageKind },
    /// Capture the Studio window's current rendered frame as PNG bytes.
    Capture { region: Option<StudioCaptureRegion> },
}
