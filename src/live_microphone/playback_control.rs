use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::PoisonError;
use std::time::Duration;
use teamy_cancellation::CancellationToken;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PlaybackSelection {
    #[default]
    Off,
    Device(Option<String>),
}

/// Each reconfiguration cancels the playback stream only, never the parent session.
#[derive(Debug, Default)]
pub(crate) struct PlaybackControl {
    state: Mutex<PlaybackState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct PlaybackState {
    selection: PlaybackSelection,
    revision: u64,
    token: Option<CancellationToken>,
}

impl PlaybackControl {
    fn lock(&self) -> MutexGuard<'_, PlaybackState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn select(&self, selection: PlaybackSelection) {
        let mut state = self.lock();
        if state.selection == selection {
            return;
        }
        state.selection = selection;
        state.revision += 1;
        if let Some(token) = state.token.take() {
            token.request_cancel("Studio computer audio changed");
        }
        drop(state);
        self.changed.notify_all();
    }

    pub(crate) fn is_enabled(&self) -> bool {
        !matches!(self.lock().selection, PlaybackSelection::Off)
    }

    pub(crate) fn notify(&self) {
        self.changed.notify_all();
    }

    pub(super) fn wait_next(
        &self,
        seen: &mut u64,
        wait_limit: Duration,
    ) -> Option<(Option<String>, CancellationToken)> {
        let mut state = self.lock();
        if *seen == state.revision {
            state = self
                .changed
                .wait_timeout(state, wait_limit)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if *seen == state.revision {
            return None;
        }
        *seen = state.revision;
        let PlaybackSelection::Device(endpoint) = &state.selection else {
            return None;
        };
        let endpoint = endpoint.clone();
        let token = CancellationToken::new();
        state.token = Some(token.clone());
        Some((endpoint, token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_only_playback_and_reopens_on_next_selection() {
        let control = PlaybackControl::default();
        let mut seen = 0;
        assert!(!control.is_enabled());
        assert!(
            control
                .wait_next(&mut seen, Duration::from_millis(1))
                .is_none()
        );
        control.select(PlaybackSelection::Device(None));
        assert!(control.is_enabled());
        let (endpoint, first) = control
            .wait_next(&mut seen, Duration::from_millis(1))
            .unwrap();
        assert!(endpoint.is_none());
        assert!(
            control
                .wait_next(&mut seen, Duration::from_millis(1))
                .is_none()
        );
        control.select(PlaybackSelection::Off);
        assert!(!control.is_enabled());
        assert!(first.is_cancelled());
        assert!(
            control
                .wait_next(&mut seen, Duration::from_millis(1))
                .is_none()
        );
        control.select(PlaybackSelection::Device(Some("new".into())));
        assert!(control.is_enabled());
        let (endpoint, second) = control
            .wait_next(&mut seen, Duration::from_millis(1))
            .unwrap();
        assert_eq!(endpoint.as_deref(), Some("new"));
        assert!(!second.is_cancelled());
    }
}
