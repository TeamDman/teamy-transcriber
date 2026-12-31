use crate::live_microphone::recovery::RecoveryReport;
use crate::ui_egui::nav::PageKind;
use facet::Facet;

/// Response produced by a Studio window handling a [`super::StudioWindowCommand`].
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
#[facet(tag = "kind", rename_all = "snake_case")]
#[repr(u8)]
pub enum StudioWindowReply {
    /// Confirmation that the active Studio page changed.
    PageSelected { page: PageKind, hwnd: Option<isize> },
    /// Encoded PNG frame captured from `eframe`'s `ViewportCommand::Screenshot`.
    Captured {
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
        hwnd: Option<isize>,
    },
    /// Metadata about the active typed appendix, never its contents.
    Composer {
        status: crate::composition::ComposerStatus,
    },
    /// Only counts, opaque recording IDs and explicit stream states.
    Recovery { report: RecoveryReport },
    /// Error message describing why the command could not be fulfilled.
    Error { message: String },
}
