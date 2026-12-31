use super::FIRST_WINDOW_TIMEOUT;
use super::PasteTarget;
use super::TRANSCRIPTION_DRAIN_TIMEOUT;
use crate::ui_egui::hotkeys::OverlayState;
use std::time::Duration;

/// Capture these at the finishing shortcut, before waiting for the model.
pub(super) struct FinishRequest {
    pub(super) generation: u64,
    pub(super) budget: Duration,
    pub(super) target: Option<PasteTarget>,
    pub(super) document: Option<u64>,
}

impl FinishRequest {
    pub(super) fn new(overlay: &OverlayState) -> Self {
        let first = overlay.owns_input()
            && overlay
                .activation
                .as_ref()
                .is_some_and(|clock| clock.finalized.get().is_none());
        Self {
            generation: overlay.open_generation,
            budget: if first {
                FIRST_WINDOW_TIMEOUT
            } else {
                TRANSCRIPTION_DRAIN_TIMEOUT
            },
            target: overlay
                .delivery
                .paste_on_close
                .then(PasteTarget::current)
                .flatten(),
            document: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_microphone::Activation;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    #[test]
    fn only_the_first_owned_overlay_window_gets_cold_start_grace() {
        let clock = Arc::new(Activation::new());
        let mut overlay = OverlayState {
            activation: Some(Arc::clone(&clock)),
            ..Default::default()
        };
        overlay.delivery.paste_on_close = false;
        assert_eq!(FinishRequest::new(&overlay).budget, Duration::from_secs(6));
        clock.overlay_only.store(true, Ordering::Release);
        let cold = FinishRequest::new(&overlay).budget;
        assert!(cold > Duration::from_millis(5_475 + 2_000));
        assert_eq!(cold, Duration::from_secs(20));
        clock.mark(&clock.finalized);
        assert_eq!(FinishRequest::new(&overlay).budget, Duration::from_secs(6));
    }
}
