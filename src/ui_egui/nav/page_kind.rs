//! Studio navigation destinations shown in the left icon rail.

use crate::ui_egui::icons::Icon;
use arbitrary::Arbitrary;
use facet::Facet;

/// Top-level studio views selectable from the left navigation rail.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Facet, Arbitrary)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum PageKind {
    #[default]
    Live,
    Timeline,
    Waveforms,
    EventLog,
    Recordings,
    Hotkeys,
    Diagnostics,
    Backlog,
    History,
    Daemon,
}

cloud_terrastodon_registry::register_thing!(PageKind);

impl PageKind {
    /// Every page kind in rail order.
    pub const ALL: [Self; 10] = [
        Self::Live,
        Self::Timeline,
        Self::Waveforms,
        Self::EventLog,
        Self::Recordings,
        Self::Hotkeys,
        Self::Diagnostics,
        Self::Backlog,
        Self::History,
        Self::Daemon,
    ];

    /// Stable kebab-case slug matching CLI and IPC spellings.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Timeline => "timeline",
            Self::Waveforms => "waveforms",
            Self::EventLog => "event-log",
            Self::Recordings => "recordings",
            Self::Hotkeys => "hotkeys",
            Self::Diagnostics => "diagnostics",
            Self::Backlog => "backlog",
            Self::History => "history",
            Self::Daemon => "daemon",
        }
    }

    /// Human-readable page name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Live => "Live",
            Self::Timeline => "Timeline",
            Self::Waveforms => "Audio & Waveforms",
            Self::EventLog => "Event Log",
            Self::Recordings => "Recordings",
            Self::Hotkeys => "Hotkeys",
            Self::Diagnostics => "Diagnostics",
            Self::Backlog => "Backlog",
            Self::History => "History",
            Self::Daemon => "Daemon",
        }
    }

    /// Vector icon shown in the vertical navigation rail.
    #[must_use]
    pub const fn icon(self) -> Icon {
        match self {
            Self::Live => Icon::Live,
            Self::Timeline => Icon::Timeline,
            Self::Waveforms => Icon::Waveforms,
            Self::EventLog => Icon::EventLog,
            Self::Recordings => Icon::Recordings,
            Self::Hotkeys => Icon::Hotkeys,
            Self::Diagnostics => Icon::Diagnostics,
            Self::Backlog => Icon::Backlog,
            Self::History => Icon::History,
            Self::Daemon => Icon::Daemon,
        }
    }

    /// Next page in rail order, wrapping back to the top.
    #[must_use]
    pub const fn next(self) -> Self {
        let index = self.index();
        Self::ALL[(index + 1) % Self::ALL.len()]
    }

    /// Previous page in rail order, wrapping around to the bottom.
    #[must_use]
    pub const fn prev(self) -> Self {
        let index = self.index();
        Self::ALL[(index + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    /// Zero-based rail position.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Live => 0,
            Self::Timeline => 1,
            Self::Waveforms => 2,
            Self::EventLog => 3,
            Self::Recordings => 4,
            Self::Hotkeys => 5,
            Self::Diagnostics => 6,
            Self::Backlog => 7,
            Self::History => 8,
            Self::Daemon => 9,
        }
    }

    /// Resolve a zero-based keyboard shortcut slot (`Ctrl+1..=Ctrl+9`, `Ctrl+0` for slot 9).
    #[must_use]
    pub fn from_shortcut_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_cycle_and_map_to_icons_cleanly() {
        assert_eq!(PageKind::default(), PageKind::Live);
        assert_eq!(PageKind::Live.next(), PageKind::Timeline);
        assert_eq!(PageKind::Diagnostics.next(), PageKind::Backlog);
        assert_eq!(PageKind::Backlog.next(), PageKind::History);
        assert_eq!(PageKind::History.next(), PageKind::Daemon);
        assert_eq!(PageKind::Daemon.next(), PageKind::Live);
        assert_eq!(PageKind::Live.prev(), PageKind::Daemon);
        assert_eq!(PageKind::Daemon.slug(), "daemon");
        assert_eq!(PageKind::Daemon.label(), "Daemon");
        assert_eq!(PageKind::Daemon.icon(), Icon::Daemon);
        assert_eq!(PageKind::from_shortcut_index(0), Some(PageKind::Live));
        assert_eq!(PageKind::from_shortcut_index(5), Some(PageKind::Hotkeys));
        assert_eq!(
            PageKind::from_shortcut_index(6),
            Some(PageKind::Diagnostics)
        );
        assert_eq!(PageKind::from_shortcut_index(7), Some(PageKind::Backlog));
        assert_eq!(PageKind::from_shortcut_index(8), Some(PageKind::History));
        assert_eq!(PageKind::from_shortcut_index(9), Some(PageKind::Daemon));
        assert_eq!(PageKind::from_shortcut_index(10), None);
        for (index, page) in PageKind::ALL.iter().enumerate() {
            assert_eq!(page.index(), index);
            assert!(page.label().is_ascii());
            assert!(Icon::ALL.contains(&page.icon()));
        }
    }
}
