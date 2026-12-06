//! Tab and tab-group models for the studio workspace.

use super::ids::TabGroupId;
use super::ids::TabId;
use crate::ui_egui::icons::Icon;
use eframe::egui::Color32;

/// The kind of studio view a tab displays.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PageKind {
    Live,
    Timeline,
    Waveforms,
    EventLog,
    Recordings,
    Diagnostics,
}

impl PageKind {
    /// Every page kind in menu order.
    pub const ALL: [Self; 6] = [
        Self::Live,
        Self::Timeline,
        Self::Waveforms,
        Self::EventLog,
        Self::Recordings,
        Self::Diagnostics,
    ];

    /// Human-readable page name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Live => "Live",
            Self::Timeline => "Timeline",
            Self::Waveforms => "Audio & Waveforms",
            Self::EventLog => "Event Log",
            Self::Recordings => "Recordings",
            Self::Diagnostics => "Diagnostics",
        }
    }

    /// Vector icon shown in the vertical tab rail and tab strip.
    #[must_use]
    pub const fn icon(self) -> Icon {
        match self {
            Self::Live => Icon::Live,
            Self::Timeline => Icon::Timeline,
            Self::Waveforms => Icon::Waveforms,
            Self::EventLog => Icon::EventLog,
            Self::Recordings => Icon::Recordings,
            Self::Diagnostics => Icon::Diagnostics,
        }
    }
}

/// One open studio tab.
#[derive(Clone, Debug)]
pub struct StudioTab {
    pub id: TabId,
    pub title: String,
    pub page: PageKind,
    pub pinned: bool,
    pub group_id: Option<TabGroupId>,
    pub closeable: bool,
}

impl StudioTab {
    /// Create an unpinned, ungrouped, closeable tab.
    #[must_use]
    pub fn new(id: TabId, title: impl Into<String>, page: PageKind) -> Self {
        Self {
            id,
            title: title.into(),
            page,
            pinned: false,
            group_id: None,
            closeable: true,
        }
    }
}

/// Presentation shared by a set of tabs in the rail and tab strip.
#[derive(Clone, Debug)]
pub struct TabGroup {
    pub id: TabGroupId,
    pub title: String,
    pub color: Color32,
    pub collapsed: bool,
}

impl TabGroup {
    /// Palette cycled by new groups.
    pub const COLORS: [Color32; 8] = [
        Color32::from_rgb(84, 153, 199),
        Color32::from_rgb(163, 118, 209),
        Color32::from_rgb(214, 105, 160),
        Color32::from_rgb(221, 108, 96),
        Color32::from_rgb(219, 145, 76),
        Color32::from_rgb(199, 173, 78),
        Color32::from_rgb(78, 178, 158),
        Color32::from_rgb(132, 154, 176),
    ];

    /// Create a named group with a palette color derived from its identifier.
    #[must_use]
    pub fn new(id: TabGroupId) -> Self {
        let palette_len = u64::try_from(Self::COLORS.len()).unwrap_or(1);
        let index = usize::try_from(id.0 % palette_len).unwrap_or_default();
        Self {
            id,
            title: format!("Group {}", id.0.saturating_add(1)),
            color: Self::COLORS[index],
            collapsed: false,
        }
    }

    /// Non-empty display title.
    #[must_use]
    pub fn label(&self) -> &str {
        if self.title.trim().is_empty() {
            "Tab group"
        } else {
            &self.title
        }
    }
}
