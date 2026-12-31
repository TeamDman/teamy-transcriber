use super::CopyRevision;
use super::FIRST_WINDOW_TIMEOUT;
use super::PasteTarget;
use super::StudioData;
use super::TRANSCRIPTION_DRAIN_TIMEOUT;
use crate::ui_egui::hotkeys::OverlayState;
use std::time::Duration;

/// Capture these at the finishing shortcut, before waiting for the model.
pub(super) struct FinishRequest {
    pub(super) generation: u64,
    pub(super) budget: Duration,
    pub(super) target: Option<PasteTarget>,
    pub(super) document: Option<CopyRevision>,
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

    /// Capture the final line count while holding the same Studio lock that
    /// determines completion. Pending audio and replacement drafts fail closed.
    pub(super) fn finish_document(
        &self,
        data: &mut StudioData,
        drained: bool,
        paste: bool,
    ) -> (Option<CopyRevision>, bool) {
        let document = self
            .document
            .filter(|d| d.same_document(data.active_document()));
        let completed = document
            .filter(|_| drained && !data.has_pending_transcription())
            .map(|doc| doc.after_drain(data.active_document()));
        #[cfg(feature = "dot")]
        let discarded = data.finish_dot_popup(completed.is_some());
        #[cfg(not(feature = "dot"))]
        let discarded = false;
        if !paste && document.is_some() {
            data.close_typed_document();
        }
        (completed, discarded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_microphone::Activation;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    #[test]
    fn late_completion_requires_the_same_document_and_a_finished_drain() {
        let mut overlay = OverlayState::default();
        overlay.delivery.paste_on_close = false;
        let mut request = FinishRequest::new(&overlay);
        let mut studio = StudioData::default();
        request.document = Some(CopyRevision::from(studio.active_document()));
        assert_eq!(
            request.finish_document(&mut studio, false, true),
            (None, false)
        );
        assert_eq!(
            request.finish_document(&mut studio, true, true),
            (request.document, false)
        );
        let mut replacement = StudioData::default();
        assert_eq!(
            request.finish_document(&mut replacement, true, true),
            (None, false)
        );
        assert_eq!(replacement.sharing_status(), (false, 0));
    }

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
