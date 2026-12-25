use super::studio_window_hub::StudioWindowHub;
use std::sync::Arc;

/// Drop guard that keeps a Studio window registered with [`StudioWindowHub`] until released.
#[derive(Debug)]
pub struct StudioWindowGuard {
    hub: Arc<StudioWindowHub>,
    registration_id: u64,
}

impl StudioWindowGuard {
    pub(super) const fn new(hub: Arc<StudioWindowHub>, registration_id: u64) -> Self {
        Self {
            hub,
            registration_id,
        }
    }

    /// Unique registration ID assigned by [`StudioWindowHub`].
    #[must_use]
    pub const fn registration_id(&self) -> u64 {
        self.registration_id
    }

    /// Update the registered Win32 HWND if it becomes known after initial registration.
    pub fn set_hwnd(&self, hwnd: isize) {
        self.hub.set_hwnd(self.registration_id, hwnd);
    }
}

impl Drop for StudioWindowGuard {
    fn drop(&mut self) {
        self.hub.unregister(self.registration_id);
    }
}
