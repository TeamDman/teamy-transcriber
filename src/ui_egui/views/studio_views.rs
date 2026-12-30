//! Persistent view states owned by the studio across page switches.

use super::backlog_view_state::BacklogViewState;
use super::daemon_view_state::DaemonViewState;
use super::diagnostics;
use super::event_log;
use super::hotkeys;
use super::live;
use super::private_library::PrivateLibrary;
use super::recordings;
use super::timeline;
use super::waveforms;
use crate::ui_egui::nav::PageKind;

/// One persistent state per studio destination.
#[derive(Debug, Default)]
pub struct StudioViews {
    pub live: live::LiveViewState,
    pub(crate) history: super::history::HistoryView,
    pub(crate) overlay_editor: super::appendix::Editor,
    pub(crate) editor_target: Option<(u64, uuid::Uuid)>,
    pub timeline: timeline::TimelineViewState,
    pub waveforms: waveforms::WaveformsViewState,
    pub event_log: event_log::EventLogViewState,
    pub(crate) private: PrivateLibrary,
    pub recordings: recordings::RecordingsViewState,
    pub hotkeys: hotkeys::HotkeysViewState,
    pub diagnostics: diagnostics::DiagnosticsViewState,
    pub backlog: BacklogViewState,
    pub daemon: DaemonViewState,
}

impl StudioViews {
    /// Whether `page` displays live rolling audio waveforms when active.
    #[must_use]
    pub const fn page_shows_waveform(page: PageKind) -> bool {
        matches!(page, PageKind::Live | PageKind::Waveforms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_views_default_lands_on_live_with_ipa_enabled() {
        use crate::transcript::TranscriptTextMode;
        let views = StudioViews::default();
        assert_eq!(
            views.live.transcript.text_mode,
            TranscriptTextMode::WordsAndIpa
        );
        assert!(StudioViews::page_shows_waveform(PageKind::Live));
        assert!(StudioViews::page_shows_waveform(PageKind::Waveforms));
        assert!(!StudioViews::page_shows_waveform(PageKind::Timeline));
    }
}
