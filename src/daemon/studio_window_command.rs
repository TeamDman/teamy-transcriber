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
    /// Select a saved transcript only if this owner is using the requested folder.
    SelectHistory {
        folder: std::path::PathBuf,
        id: String,
    },
    /// Read or edit typed additions without touching speech, sharing, or focus.
    Compose {
        command: crate::composition::ComposerCommand,
    },
    /// Capture the Studio window's current rendered frame as PNG bytes.
    Capture { region: Option<StudioCaptureRegion> },
}
