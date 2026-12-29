//! The native Studio watcher only offers a local prompt. It never arms sharing.

use crate::dot_share_request;
use crate::paths::AppHome;
use eframe::egui::Context;
use eframe::egui::Ui;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::thread::Builder as ThreadBuilder;
use std::time::Duration;
use std::time::Instant;

#[derive(Debug, Default)]
pub(super) struct DotRequestWatcher {
    pending: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    prompt_until: Option<Instant>,
}

impl DotRequestWatcher {
    pub(super) fn start(app_home: AppHome, ctx: Context) -> Self {
        let watcher = Self::default();
        let pending = Arc::clone(&watcher.pending);
        let stop = Arc::clone(&watcher.stop);
        if let Err(error) = ThreadBuilder::new()
            .name("transcriber-dot-request".into())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    if dot_share_request::peek(&app_home) {
                        pending.store(true, Ordering::Release);
                        ctx.request_repaint();
                    }
                    for _ in 0..4 {
                        if stop.load(Ordering::Acquire) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            })
        {
            tracing::warn!(%error, "could not start Dot share-request watcher thread");
        }
        watcher
    }

    pub(super) fn poll(
        &mut self,
        app_home: &AppHome,
        suppress: bool,
        hidden_to_tray: bool,
        now: Instant,
    ) {
        if suppress {
            self.prompt_until = None;
            if self.pending.swap(false, Ordering::AcqRel) {
                let _consumed = dot_share_request::take(app_home);
            }
        } else if !hidden_to_tray
            && self.pending.swap(false, Ordering::AcqRel)
            && dot_share_request::take(app_home)
            && self.prompt_until.is_none_or(|until| until <= now)
        {
            self.prompt_until = Some(now + Duration::from_secs(30));
        }
    }

    pub(super) fn show_prompt(&mut self, ui: &mut Ui, settings_open: &mut bool) {
        if self
            .prompt_until
            .is_some_and(|until| until > Instant::now())
        {
            ui.horizontal_wrapped(|ui| {
                ui.label("A local tool requested Send to Dot. Open Settings to arm sharing.");
                if !*settings_open && ui.small_button("Open Settings").clicked() {
                    *settings_open = true;
                }
                if ui.small_button("Dismiss").clicked() {
                    self.prompt_until = None;
                }
            });
        }
    }

    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[test]
fn prompt_waits_for_visible_studio_and_suppressed_requests_are_consumed() -> eyre::Result<()> {
    use crate::dot_share_request::ShareRequest;
    let temp = tempfile::tempdir()?;
    let home = AppHome(temp.path().to_path_buf());
    let now = Instant::now();
    // Simulate a watcher notification without creating a native Studio or a thread.
    let mut watcher = DotRequestWatcher::default();
    assert!(matches!(
        dot_share_request::queue(&home)?,
        ShareRequest::Requested
    ));
    watcher.pending.store(true, Ordering::Release);
    watcher.poll(&home, false, true, now);
    assert!(watcher.prompt_until.is_none() && dot_share_request::peek(&home));
    watcher.poll(&home, false, false, now);
    assert_eq!(watcher.prompt_until, Some(now + Duration::from_secs(30)));
    assert!(!dot_share_request::peek(&home));

    assert!(matches!(
        dot_share_request::queue(&home)?,
        ShareRequest::Requested
    ));
    watcher.pending.store(true, Ordering::Release);
    watcher.poll(&home, true, false, now);
    assert!(watcher.prompt_until.is_none() && !dot_share_request::peek(&home));
    watcher.poll(&home, false, false, now);
    assert!(watcher.prompt_until.is_none());
    Ok(())
}
