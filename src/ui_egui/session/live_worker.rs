//! The hotkey and the ordinary Studio button share a single session slot.
use super::Arc;
use super::CancellationToken;
use super::JoinHandle;
use super::Mutex;
use super::MutexGuard;
use super::Ordering;
use super::SessionController;
use super::SessionLaunch;
use super::SessionSettings;
use super::SessionStatus;
use super::StudioData;
use crate::live_microphone::Activation;

#[derive(Debug)]
pub(super) struct LiveWorker {
    pub(super) token: CancellationToken,
    pub(super) thread: JoinHandle<()>,
}

pub(super) type WorkerSlot = Arc<Mutex<Option<LiveWorker>>>;

impl SessionController {
    pub(super) fn worker(&self) -> MutexGuard<'_, Option<LiveWorker>> {
        self.worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn start_overlay(
        &mut self,
        settings: &SessionSettings,
        timer: Option<Arc<Activation>>,
    ) -> Result<(), String> {
        self.revoke_overlay();
        let clock = timer.unwrap_or_else(|| Arc::new(Activation::new()));
        if let Err(error) = self.check_start(settings.private) {
            clock.ended.store(true, Ordering::Release);
            return Err(error);
        }
        let launch = SessionLaunch::new(self, settings);
        let mut data = self.lock();
        data.activation = Some(Arc::clone(&clock));
        let outcome = launch.launch(&self.studio, &mut data, Some(Arc::clone(&clock)), None);
        if outcome.is_err() {
            clock.ended.store(true, Ordering::Release);
        }
        outcome
    }

    pub(crate) fn revoke_overlay(&self) {
        self.lock().overlay_offer = None;
    }

    /// Command palette edits do not pass through the settings drawer.
    /// Serialize them with the hotkey before checking for a live owner.
    pub(crate) fn toggle_retention(&self, setting: &mut bool) {
        self.revoke_overlay();
        if !self.is_running() {
            *setting = !*setting;
        }
    }

    /// Publish an idle permission snapshot. It contains no input, open
    /// device, listener or audio history. Each start needs its own hotkey.
    pub(crate) fn offer_overlay(&self, settings: &SessionSettings) {
        let eligible = self.check_start(settings.private).is_ok();
        let mut data = self.lock();
        if !eligible || data.session.is_active() {
            data.overlay_offer = None;
        } else if data
            .overlay_offer
            .as_ref()
            .is_none_or(|plan| plan.settings != *settings)
        {
            data.overlay_offer = Some(SessionLaunch::new(self, settings));
        }
    }
}

impl StudioData {
    pub(crate) fn activate_overlay(
        &mut self,
        studio: &Arc<Mutex<Self>>,
        clock: &Arc<Activation>,
    ) -> bool {
        // A dismiss can close the input before the worker publishes its
        // draining status. The old worker must never end the next clock.
        if self.session == SessionStatus::Draining
            || (self.session.is_active()
                && self
                    .activation
                    .as_ref()
                    .is_some_and(|current| current.stopped()))
        {
            return false;
        }
        if self.session.is_active() {
            self.activation = Some(Arc::clone(clock));
            return true;
        }
        if self
            .activation
            .as_ref()
            .is_some_and(|old| old.stopped() && !old.ended.load(Ordering::Acquire))
        {
            return false;
        }
        let Some(offer) = self.overlay_offer.take() else {
            return false;
        };
        self.activation = Some(Arc::clone(clock));
        if let Err(message) = offer.launch(studio, self, Some(Arc::clone(clock)), None) {
            clock.ended.store(true, Ordering::Release);
            self.last_error = Some(message);
        }
        true
    }
}
