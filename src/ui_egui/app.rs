//! `eframe` application: clean single-view navigation, live session wiring, and views.

use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::ui_egui::audio_player::AudioPlayer;
use crate::ui_egui::control_bar;
use crate::ui_egui::hotkeys::HotkeyManager;
use crate::ui_egui::hotkeys::OverlayPhase;
use crate::ui_egui::nav::NavRailState;
use crate::ui_egui::nav::PageKind;
use crate::ui_egui::nav::nav_rail;
use crate::ui_egui::session::DeviceInventory;
use crate::ui_egui::session::DiagnosticsInfo;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::session::SessionSettings;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::session::studio_log_buffer;
use crate::ui_egui::studio_settings::StudioSettings;
use crate::ui_egui::theme::StudioTheme;
use crate::ui_egui::tray::StudioTray;
use crate::ui_egui::tray::TrayCommand;
use crate::ui_egui::views::StudioViews;
use crate::ui_egui::views::diagnostics;
use crate::ui_egui::views::event_log;
use crate::ui_egui::views::hotkeys;
use crate::ui_egui::views::live;
use crate::ui_egui::views::recordings;
use crate::ui_egui::views::timeline;
use crate::ui_egui::views::waveforms;
use crate::ui_egui::win32_window;
use crate::ui_egui::win32_window::WindowDpiGuard;
use crate::ui_egui::window_icon;
use eframe::egui::CentralPanel;
use eframe::egui::Context;
use eframe::egui::Frame;
use eframe::egui::Key;
use eframe::egui::Margin;
use eframe::egui::Modifiers;
use eframe::egui::Ui;
use eframe::egui::ViewportCommand;
use eframe::egui::vec2;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationScope;
use teamy_tracing::capture::LogBuffer;

/// Default opening inner window size in logical points.
const DEFAULT_WINDOW_INNER_SIZE: [f32; 2] = [1200.0, 780.0];
/// Compact minimum inner window size in logical points across all monitor DPIs.
const MIN_WINDOW_INNER_SIZE: [f32; 2] = [440.0, 320.0];

/// Launch the studio window.
///
/// # Errors
///
/// Returns an error when the native window or graphics backend cannot start.
pub fn run(
    app_home: &AppHome,
    cache_home: &CacheHome,
    cuda: CudaWhisperOptions,
    cancellation: &CancellationScope,
) -> eyre::Result<()> {
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size(DEFAULT_WINDOW_INNER_SIZE)
        .with_min_inner_size(MIN_WINDOW_INNER_SIZE)
        .with_title("Teamy Transcriber");
    if let Some(icon) = window_icon::load() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..eframe::NativeOptions::default()
    };
    let app_home = app_home.clone();
    let cache_home = cache_home.clone();
    let cancellation = cancellation.clone();
    eframe::run_native(
        "Teamy Transcriber",
        options,
        Box::new(move |cc| {
            Ok(Box::new(StudioApp::new(
                cc,
                app_home,
                cache_home,
                cuda,
                cancellation,
            )))
        }),
    )
    .map_err(|error| eyre::eyre!("studio window failed: {error}"))
}

struct StudioApp {
    active_page: PageKind,
    rail_state: NavRailState,
    views: StudioViews,
    session: SessionController,
    hotkeys: HotkeyManager,
    tray: StudioTray,
    hidden_to_tray: bool,
    restore_grace_until: Option<Instant>,
    player: AudioPlayer,
    settings: SessionSettings,
    devices: DeviceInventory,
    diagnostics: DiagnosticsInfo,
    log_buffer: LogBuffer,
    log_cursor: usize,
    app_home: AppHome,
    cancellation: CancellationScope,
    dpi_guard: WindowDpiGuard,
    last_pixels_per_point: Option<f32>,
    last_zoom_factor: f32,
    last_overlay_phase: OverlayPhase,
    overlay_started_generation: Option<u64>,
    last_listen_only_in_overlay: bool,
    saved_studio_settings: StudioSettings,
}

impl StudioApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        app_home: AppHome,
        cache_home: CacheHome,
        cuda: CudaWhisperOptions,
        cancellation: CancellationScope,
    ) -> Self {
        StudioTheme::apply(&cc.egui_ctx);
        let zoom_factor = cc.egui_ctx.zoom_factor();
        let dpi_guard = win32_window::install_dpi_guard(cc, MIN_WINDOW_INNER_SIZE, zoom_factor);
        let devices = DeviceInventory::refresh();
        let diagnostics = DiagnosticsInfo::collect(&app_home, &cache_home, cuda);
        let mut settings = SessionSettings::default();
        let saved_studio_settings = match StudioSettings::load(&app_home) {
            Ok(saved) => saved,
            Err(error) => {
                tracing::warn!(error = %error, "Failed to load studio settings");
                StudioSettings::default()
            }
        };
        saved_studio_settings.apply_to(&mut settings);
        let mut session = SessionController::new(app_home.clone(), cache_home, cuda);
        session.auto_start(&devices, &diagnostics, &mut settings);
        let hotkeys = HotkeyManager::new(
            app_home.clone(),
            Arc::clone(session.studio()),
            Arc::clone(session.flush_signal()),
            cc.egui_ctx.clone(),
        );
        let tray = StudioTray::start(cc.egui_ctx.clone(), dpi_guard.hwnd_bits());
        let last_overlay_phase = hotkeys.overlay_state().phase;
        let last_listen_only_in_overlay = settings.listen_only_in_overlay;
        Self {
            active_page: PageKind::default(),
            rail_state: NavRailState::default(),
            views: StudioViews::default(),
            session,
            hotkeys,
            tray,
            hidden_to_tray: false,
            restore_grace_until: None,
            player: AudioPlayer::new(),
            settings,
            devices,
            diagnostics,
            log_buffer: studio_log_buffer(),
            log_cursor: 0,
            app_home,
            cancellation,
            dpi_guard,
            last_pixels_per_point: None,
            last_zoom_factor: zoom_factor,
            last_overlay_phase,
            overlay_started_generation: None,
            last_listen_only_in_overlay,
            saved_studio_settings,
        }
    }

    fn sync_window_min_size_for_dpi(&mut self, ctx: &Context) {
        let zoom_factor = ctx.zoom_factor();
        if (zoom_factor - self.last_zoom_factor).abs() > 0.001 {
            self.last_zoom_factor = zoom_factor;
            self.dpi_guard.update_zoom_factor(zoom_factor);
        }
        let ppp = ctx.pixels_per_point();
        if self
            .last_pixels_per_point
            .is_none_or(|prev| (prev - ppp).abs() > 0.001)
        {
            self.last_pixels_per_point = Some(ppp);
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(vec2(
                MIN_WINDOW_INNER_SIZE[0],
                MIN_WINDOW_INNER_SIZE[1],
            )));
        }
    }

    fn handle_shortcuts(&mut self, ctx: &Context) {
        if self.views.hotkeys.is_capturing() {
            return;
        }
        let ctrl = Modifiers::CTRL;
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::NONE
        };
        if ctx.input_mut(|input| input.consume_key(ctrl_shift, Key::Tab)) {
            self.active_page = self.active_page.prev();
        } else if ctx.input_mut(|input| input.consume_key(ctrl, Key::Tab)) {
            self.active_page = self.active_page.next();
        }
        for (key, index) in [
            (Key::Num1, 0),
            (Key::Num2, 1),
            (Key::Num3, 2),
            (Key::Num4, 3),
            (Key::Num5, 4),
            (Key::Num6, 5),
            (Key::Num7, 6),
        ] {
            if ctx.input_mut(|input| input.consume_key(ctrl, key))
                && let Some(page) = PageKind::from_shortcut_index(index)
            {
                self.active_page = page;
            }
        }
    }

    fn show_active_view(&mut self, ui: &mut Ui) {
        match self.active_page {
            PageKind::Live => {
                live::show(
                    ui,
                    &mut self.views.live,
                    self.session.studio(),
                    &self.diagnostics,
                    self.settings.mode,
                    self.settings.listen_only_in_overlay,
                );
            }
            PageKind::Timeline => {
                timeline::show(
                    ui,
                    &mut self.views.timeline,
                    self.session.studio(),
                    &mut self.player,
                );
            }
            PageKind::Waveforms => {
                waveforms::show(
                    ui,
                    &mut self.views.waveforms,
                    self.session.studio(),
                    &mut self.player,
                );
            }
            PageKind::EventLog => {
                event_log::show(ui, &mut self.views.event_log, &self.log_buffer);
            }
            PageKind::Recordings => {
                recordings::show(
                    ui,
                    &mut self.views.recordings,
                    &self.app_home,
                    &mut self.player,
                );
            }
            PageKind::Hotkeys => {
                hotkeys::show(ui, &mut self.views.hotkeys, &mut self.hotkeys);
            }
            PageKind::Diagnostics => {
                diagnostics::show(
                    ui,
                    &mut self.views.diagnostics,
                    &mut self.devices,
                    &self.diagnostics,
                    self.session.studio(),
                );
            }
        }
    }

    fn has_visible_live_waveform(&self) -> bool {
        self.session.is_running()
            && self.session.lock().session == SessionStatus::Live
            && StudioViews::page_shows_waveform(self.active_page)
    }

    fn handle_tray_and_minimize(&mut self, ctx: &Context) {
        for command in self.tray.poll() {
            match command {
                TrayCommand::ShowWindow => {
                    self.hidden_to_tray = false;
                    self.restore_grace_until = Some(Instant::now() + Duration::from_millis(300));
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                TrayCommand::Exit => {
                    self.session.stop();
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        let in_restore_grace = self
            .restore_grace_until
            .is_some_and(|until| Instant::now() < until);
        let minimized = ctx.input(|input| input.viewport().minimized.unwrap_or(false));
        if minimized && !self.hidden_to_tray && !in_restore_grace {
            self.hidden_to_tray = true;
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
    }
    fn model_idle_timeout(&self) -> Option<Duration> {
        let minutes = self.settings.model_idle_unload_minutes;
        (minutes > 0).then(|| Duration::from_secs(u64::from(minutes) * 60))
    }

    fn tick_background(&mut self, ctx: &Context) {
        self.handle_tray_and_minimize(ctx);
        self.session.poll();
        self.session.poll_idle_unload(self.model_idle_timeout());
        let overlay = self.hotkeys.overlay_state();
        let overlay_active = matches!(
            overlay.phase,
            OverlayPhase::Listening | OverlayPhase::Finishing
        );
        let overlay_was_active = matches!(
            self.last_overlay_phase,
            OverlayPhase::Listening | OverlayPhase::Finishing
        );
        let _ = self.hotkeys.take_overlay_start_request();
        if overlay.phase == OverlayPhase::Listening
            && !self.session.is_running()
            && self.overlay_started_generation != Some(overlay.open_generation)
        {
            self.overlay_started_generation = Some(overlay.open_generation);
            if let Err(error) = self.session.start(&self.settings) {
                self.session.lock().last_error = Some(error);
            }
        }
        let listen_only = self.settings.listen_only_in_overlay;
        if listen_only
            && !self.last_listen_only_in_overlay
            && overlay.phase == OverlayPhase::Hidden
            && self.session.is_running()
        {
            self.session.stop();
        }
        if listen_only && overlay_was_active && !overlay_active {
            self.session.stop();
        }
        self.last_overlay_phase = overlay.phase;
        self.last_listen_only_in_overlay = listen_only;
        self.hotkeys.sync_copy_options(
            self.views.live.transcript.show_phonemes,
            self.views.live.transcript.show_timestamps,
        );
        let current_settings = StudioSettings::from_session(&self.settings);
        if current_settings != self.saved_studio_settings {
            match current_settings.save(&self.app_home) {
                Ok(()) => self.saved_studio_settings = current_settings,
                Err(error) => tracing::warn!(error = %error, "Failed to save studio settings"),
            }
        }
        if self.cancellation.is_cancelled() {
            self.session.stop();
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }
}

impl eframe::App for StudioApp {
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.tick_background(ctx);
        if !self.session.is_running() && self.session.models_loaded() {
            ctx.request_repaint_after(Duration::from_secs(15));
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.sync_window_min_size_for_dpi(&ctx);
        self.tick_background(&ctx);
        if self.active_page != PageKind::Hotkeys && self.views.hotkeys.is_capturing() {
            self.views.hotkeys.cancel_capture();
            self.hotkeys.set_paused(false);
        }
        let mut data = self.session.lock();
        data.ingest_logs(&self.log_buffer, &mut self.log_cursor);
        drop(data);
        self.handle_shortcuts(&ctx);

        eframe::egui::Panel::top("studio-controls")
            .frame(
                Frame::new()
                    .fill(StudioTheme::PANEL)
                    .inner_margin(Margin::symmetric(10, 6)),
            )
            .show_separator_line(true)
            .show(ui, |ui| {
                control_bar::show(ui, &mut self.settings, &mut self.devices, &mut self.session);
            });

        let rail_rect = nav_rail::reserve_rail_strip(ui, self.active_page);

        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(StudioTheme::PANEL)
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ui, |ui| {
                self.show_active_view(ui);
            });

        nav_rail::show_drawer(ui, rail_rect, &mut self.active_page, &mut self.rail_state);

        let minimized = ctx.input(|input| input.viewport().minimized.unwrap_or(false));
        let main_visible = !minimized && !self.hidden_to_tray;
        if main_visible && (self.has_visible_live_waveform() || self.rail_state.is_animating()) {
            ctx.request_repaint();
        } else {
            let busy = self.session.is_running() || self.player.is_playing();
            ctx.request_repaint_after(Duration::from_millis(if busy { 33 } else { 250 }));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.hotkeys.shutdown();
        self.tray.shutdown();
        self.session.shutdown(Duration::from_secs(2));
        self.player.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_defaults_to_live_view_with_collapsed_rail_and_ipa_enabled() {
        assert_eq!(PageKind::default(), PageKind::Live);
        let rail = NavRailState::default();
        assert_eq!(rail.current_width(), NavRailState::COLLAPSED_WIDTH);
        let views = StudioViews::default();
        assert!(views.live.transcript.show_phonemes);
    }
}
