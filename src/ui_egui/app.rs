//! `eframe` application: clean single-view navigation, live session wiring, and views.

mod recovery_exit;
use crate::daemon::DaemonClient;
use crate::daemon::StudioWindowCommand;
use crate::daemon::StudioWindowReply;
use crate::daemon::WindowCloseDecision;
use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::ui_egui::audio_player::AudioPlayer;
use crate::ui_egui::command_palette;
use crate::ui_egui::command_palette::CommandPaletteState;
use crate::ui_egui::command_palette::StudioCommand;
use crate::ui_egui::command_palette::StudioCommandContext;
use crate::ui_egui::control_bar;
use crate::ui_egui::control_bar_state::ControlBarState;
use crate::ui_egui::daemon_bridge::StudioDaemonBridge;
#[cfg(feature = "dot")]
use crate::ui_egui::dot_delivery::DotBatcherSnapshot;
#[cfg(feature = "dot")]
use crate::ui_egui::dot_delivery::DotDelivery;
#[cfg(feature = "dot")]
use crate::ui_egui::dot_request_watcher::DotRequestWatcher;
use crate::ui_egui::hotkeys::HotkeyManager;
use crate::ui_egui::hotkeys::OverlayPhase;
use crate::ui_egui::nav::NavRailState;
use crate::ui_egui::nav::PageKind;
use crate::ui_egui::nav::nav_rail;
use crate::ui_egui::screen_rect::ScreenRect;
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
use crate::ui_egui::views::backlog;
use crate::ui_egui::views::daemon;
use crate::ui_egui::views::daemon_view_action::DaemonViewAction;
use crate::ui_egui::views::diagnostics;
use crate::ui_egui::views::diagnostics_view_action::DiagnosticsViewAction;
use crate::ui_egui::views::event_log;
use crate::ui_egui::views::hotkeys;
use crate::ui_egui::views::live;
use crate::ui_egui::views::live_view_action::LiveViewAction;
use crate::ui_egui::views::recordings;
use crate::ui_egui::views::timeline;
use crate::ui_egui::views::waveforms;
use crate::ui_egui::win32_window;
use crate::ui_egui::win32_window::WindowDpiGuard;
use crate::ui_egui::window_capture::WindowCapture;
use crate::ui_egui::window_icon;
use crate::ui_egui::window_placement::WindowPlacement;
use eframe::egui::CentralPanel;
use eframe::egui::Context;
use eframe::egui::Frame;
use eframe::egui::Key;
use eframe::egui::Margin;
use eframe::egui::Modifiers;
use eframe::egui::RawInput;
use eframe::egui::Stroke;
use eframe::egui::Ui;
use eframe::egui::ViewportBuilder;
use eframe::egui::ViewportCommand;
use eframe::egui::vec2;
use recovery_exit::ExitGate;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationScope;
use teamy_tracing::capture::LogBuffer;
use tokio::sync::oneshot;

/// Default opening inner window size in logical points.
const DEFAULT_WINDOW_INNER_SIZE: [f32; 2] = [1200.0, 780.0];
/// Compact minimum inner window size in logical points across all monitor DPIs.
const MIN_WINDOW_INNER_SIZE: [f32; 2] = [440.0, 320.0];
/// Delay before persisting rapidly changing UI settings (such as speaker name text edits).
const SETTINGS_SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
/// Delay before persisting window move/resize geometry to disk.
const WINDOW_PLACEMENT_SAVE_DEBOUNCE: Duration = Duration::from_millis(750);

/// Strip legacy window geometry loaded from `eframe`'s `app.ron`.
///
/// `eframe 0.36.2` still loads any persisted `"window"` entry even when `persist_window`
/// is `false`, and `egui-winit` passes that position as `LogicalPosition` which `winit 0.30.13`
/// scales by the primary monitor's DPI (pushing secondary-monitor windows offscreen in mixed-DPI
/// setups). Clearing those fields lets Win32 create the hidden window cleanly before
/// [`WindowPlacement`] restores exact physical-pixel coordinates.
fn clear_eframe_persisted_window_geometry(mut builder: ViewportBuilder) -> ViewportBuilder {
    builder.position = None;
    builder.inner_size = Some(DEFAULT_WINDOW_INNER_SIZE.into());
    builder.maximized = None;
    builder.fullscreen = None;
    builder
}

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
    run_with_capture(app_home, cache_home, cuda, cancellation, true)
}

pub(crate) fn run_with_capture(
    app_home: &AppHome,
    cache_home: &CacheHome,
    cuda: CudaWhisperOptions,
    cancellation: &CancellationScope,
    capture_enabled: bool,
) -> eyre::Result<()> {
    win32_window::detach_standalone_studio_console();
    if let Ok(Some(true)) = DaemonClient::try_focus_running_studio_blocking(app_home) {
        tracing::info!("Focused running Teamy Transcriber Studio window via resident daemon");
        return Ok(());
    }
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size(DEFAULT_WINDOW_INNER_SIZE)
        .with_min_inner_size(MIN_WINDOW_INNER_SIZE)
        .with_title("Teamy Transcriber");
    if let Some(icon) = window_icon::load() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        persist_window: false,
        window_builder: Some(Box::new(clear_eframe_persisted_window_geometry)),
        ..eframe::NativeOptions::default()
    };
    let _settings_lock = StudioSettings::lock_home(app_home, false)?;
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
                capture_enabled,
            )))
        }),
    )
    .map_err(|error| eyre::eyre!("studio window failed: {error}"))
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "StudioApp tracks independent window, tray, overlay, and exit lifecycle flags"
)]
struct StudioApp {
    active_page: PageKind,
    control_bar: ControlBarState,
    command_palette: CommandPaletteState,
    #[cfg(feature = "dot")]
    dot_delivery: DotDelivery,
    #[cfg(feature = "dot")]
    dot_requests: DotRequestWatcher,
    rail_state: NavRailState,
    views: StudioViews,
    daemon: StudioDaemonBridge,
    pending_page_replies: Vec<(PageKind, oneshot::Sender<StudioWindowReply>)>,
    session: SessionController,
    hotkeys: HotkeyManager,
    tray: StudioTray,
    hidden_to_tray: bool,
    hidden_for_resident_daemon: bool,
    exit_gate: ExitGate,
    shutdown_handled: bool,
    last_daemon_idle_minutes: u32,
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
    settings_dirty_since: Option<Instant>,
    saved_window_placement: Option<WindowPlacement>,
    pending_window_placement: Option<WindowPlacement>,
    placement_dirty_since: Option<Instant>,
    last_normal_rect: Option<ScreenRect>,
    pending_initial_maximize: bool,
}

fn restore_saved_window_placement(
    app_home: &AppHome,
    dpi_guard: &WindowDpiGuard,
) -> (Option<WindowPlacement>, bool) {
    let saved_window_placement = match WindowPlacement::load(app_home) {
        Ok(saved) => saved,
        Err(error) => {
            tracing::warn!(%error, "Failed to load saved Studio window placement");
            None
        }
    };
    let mut pending_initial_maximize = false;
    #[cfg(windows)]
    if let Some(hwnd) = dpi_guard.hwnd_bits() {
        match win32_window::restore_initial_window_placement(hwnd, saved_window_placement.as_ref())
        {
            Ok(should_maximize) => pending_initial_maximize = should_maximize,
            Err(error) => {
                tracing::warn!(%error, "Could not restore initial Studio placement");
            }
        }
    }
    #[cfg(not(windows))]
    let _ = dpi_guard;
    (saved_window_placement, pending_initial_maximize)
}

impl StudioApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        app_home: AppHome,
        cache_home: CacheHome,
        cuda: CudaWhisperOptions,
        cancellation: CancellationScope,
        capture_enabled: bool,
    ) -> Self {
        StudioTheme::apply(&cc.egui_ctx);
        let zoom_factor = cc.egui_ctx.zoom_factor();
        let dpi_guard = win32_window::install_dpi_guard(cc, MIN_WINDOW_INNER_SIZE, zoom_factor);
        let (saved_window_placement, pending_initial_maximize) =
            restore_saved_window_placement(&app_home, &dpi_guard);
        let last_normal_rect = saved_window_placement.map(WindowPlacement::normal_rect);
        let devices = if capture_enabled {
            DeviceInventory::refresh()
        } else {
            DeviceInventory::default()
        };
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
        settings.theme.activate(&cc.egui_ctx);
        let daemon = StudioDaemonBridge::start_or_attach(
            &app_home,
            &cache_home,
            settings.model_idle_unload_minutes,
            dpi_guard.hwnd_bits(),
            cc.egui_ctx.clone(),
            false,
        );
        let mut session = match daemon.in_process_host() {
            Some(host) => SessionController::with_daemon(app_home.clone(), cache_home, cuda, host),
            None => SessionController::new(app_home.clone(), cache_home, cuda),
        };
        if capture_enabled {
            session.auto_start(&devices, &diagnostics, &mut settings);
        } else {
            session.disable_capture();
        }
        session.offer_overlay(&settings);
        let hotkeys = HotkeyManager::new(
            app_home.clone(),
            Arc::clone(session.studio()),
            Arc::clone(session.flush_signal()),
            Arc::clone(session.rotate_signal()),
            cc.egui_ctx.clone(),
        );
        let tray = StudioTray::start(cc.egui_ctx.clone(), dpi_guard.hwnd_bits());
        #[cfg(windows)]
        dpi_guard.set_minimize_to_tray(settings.minimize_to_tray && tray.available());
        let last_overlay_phase = hotkeys.overlay_state().phase;
        let last_listen_only_in_overlay = settings.listen_only_in_overlay;
        Self {
            active_page: PageKind::default(),
            control_bar: ControlBarState::default(),
            command_palette: CommandPaletteState::default(),
            #[cfg(feature = "dot")]
            dot_delivery: DotDelivery::default(),
            #[cfg(feature = "dot")]
            dot_requests: DotRequestWatcher::start(app_home.clone(), cc.egui_ctx.clone()),
            rail_state: NavRailState::default(),
            views: StudioViews::default(),
            daemon,
            pending_page_replies: Vec::new(),
            session,
            hotkeys,
            tray,
            hidden_to_tray: false,
            hidden_for_resident_daemon: false,
            exit_gate: ExitGate::Open,
            shutdown_handled: false,
            last_daemon_idle_minutes: settings.model_idle_unload_minutes,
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
            settings_dirty_since: None,
            saved_window_placement,
            pending_window_placement: saved_window_placement,
            placement_dirty_since: None,
            last_normal_rect,
            pending_initial_maximize,
        }
    }

    fn sync_window_placement(&mut self, now: Instant) {
        #[cfg(windows)]
        if let Some(hwnd) = self.dpi_guard.hwnd_bits()
            && let Some(current) =
                win32_window::capture_window_placement(hwnd, self.last_normal_rect)
        {
            if !current.maximized() {
                self.last_normal_rect = Some(current.normal_rect());
            }
            if self.pending_window_placement != Some(current) {
                self.pending_window_placement = Some(current);
                if self.saved_window_placement == Some(current) {
                    self.placement_dirty_since = None;
                } else {
                    self.placement_dirty_since = Some(now);
                }
            }
        }
        #[cfg(not(windows))]
        let _ = now;

        if let (Some(placement), Some(dirty_since)) =
            (self.pending_window_placement, self.placement_dirty_since)
            && self.saved_window_placement != Some(placement)
            && now.saturating_duration_since(dirty_since) >= WINDOW_PLACEMENT_SAVE_DEBOUNCE
        {
            match placement.save(&self.app_home) {
                Ok(()) => {
                    self.saved_window_placement = Some(placement);
                    self.placement_dirty_since = None;
                }
                Err(error) => {
                    tracing::warn!(%error, "Failed to save Studio window placement");
                    self.placement_dirty_since = Some(now);
                }
            }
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
        if ctx.input_mut(|input| {
            input.consume_key(ctrl, Key::K) || input.consume_key(ctrl_shift, Key::P)
        }) {
            self.command_palette.toggle();
            return;
        }
        if self.command_palette.is_open() {
            return;
        }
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
            (Key::Num8, 7),
            (Key::Num9, 8),
            (Key::Num0, 9),
        ] {
            if ctx.input_mut(|input| input.consume_key(ctrl, key))
                && let Some(page) = PageKind::from_shortcut_index(index)
            {
                self.active_page = page;
            }
        }
    }

    fn command_context(&self) -> StudioCommandContext {
        let data = self.session.lock();
        StudioCommandContext {
            is_running: self.session.is_running(),
            is_draining: data.session == SessionStatus::Draining,
            has_active_plain_transcript: data.active_transcript.is_some(),
            has_active_detailed_transcript: data.active_detailed_transcript.is_some(),
            has_active_utterances: !data.active_document().is_empty(),
            settings_open: self.control_bar.settings_open,
            keep_recording: self.settings.keep_recording,
            keep_transcripts: self.settings.keep_transcripts,
            log_console_available: self.tray.supports_log_console(),
        }
    }

    fn execute_command(&mut self, command: StudioCommand, ctx: &Context) {
        match command {
            StudioCommand::ToggleRecording => {
                if self.session.is_running() {
                    self.session.stop();
                } else if let Err(error) = self.session.start(&self.settings) {
                    self.session.lock().last_error = Some(error);
                }
            }
            StudioCommand::StartRecording => {
                if !self.session.is_running()
                    && let Err(error) = self.session.start(&self.settings)
                {
                    self.session.lock().last_error = Some(error);
                }
            }
            StudioCommand::StopRecording => {
                if self.session.is_running() {
                    self.session.stop();
                }
            }
            StudioCommand::CopyActiveTranscriptPlain => {
                let text = {
                    let data = self.session.lock();
                    let doc = data.active_document();
                    let segments = live::format_plain_segments(&doc.utterances);
                    crate::composition::compose_interwoven(&segments, doc.appendix.entries())
                };
                if !text.is_empty() {
                    ctx.copy_text(text);
                }
            }
            StudioCommand::CopyActivePlainTranscriptPath => {
                let path = self.session.lock().active_transcript.clone();
                if let Some(path) = path {
                    ctx.copy_text(path.display().to_string());
                    self.control_bar.mark_plain_path_copied();
                }
            }
            StudioCommand::CopyActiveDetailedTranscriptPath => {
                let path = self.session.lock().active_detailed_transcript.clone();
                if let Some(path) = path {
                    ctx.copy_text(path.display().to_string());
                    self.control_bar.error = None;
                }
            }
            StudioCommand::OpenActivePlainTranscriptInVsCode => {
                let path = self.session.lock().active_transcript.clone();
                if let Some(path) = path {
                    self.control_bar.open_in_vs_code(path, ctx.clone());
                }
            }
            StudioCommand::OpenActiveDetailedTranscriptInVsCode => {
                let path = self.session.lock().active_detailed_transcript.clone();
                if let Some(path) = path {
                    self.control_bar.open_in_vs_code(path, ctx.clone());
                }
            }
            StudioCommand::OpenTranscriptFolder => {
                let (home, directory) = self.session.transcript_destination(&self.settings);
                self.control_bar
                    .open_transcript_folder(home, directory, ctx.clone());
            }
            StudioCommand::ToggleSettingsDrawer => {
                self.control_bar.toggle_settings();
            }
            StudioCommand::ToggleKeepRecordings => {
                self.session
                    .toggle_retention(&mut self.settings.keep_recording);
            }
            StudioCommand::ToggleKeepTranscripts => {
                self.session
                    .toggle_retention(&mut self.settings.keep_transcripts);
            }
            StudioCommand::ToggleLogConsole => {
                self.tray.toggle_log_console();
            }
            StudioCommand::OpenPage(page) => {
                self.active_page = page;
            }
            StudioCommand::StartNewDocument => {
                self.session.lock().new_document();
            }
        }
    }

    fn show_live_view(&mut self, ui: &mut Ui) {
        #[cfg(feature = "dot")]
        let (ready, armed) = (self.dot_delivery.ready(), self.dot_delivery.is_armed());
        #[cfg(not(feature = "dot"))]
        let (ready, armed) = (false, false);
        let private = self.settings.private || self.session.lock().is_private();
        let saving = self.session.recovery(private).snapshot();
        if saving.attention() {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    StudioTheme::for_ui(ui).warning,
                    if saving.high_water {
                        "Capture paused at the recovery limit. Keep Studio open."
                    } else {
                        "Some audio or text needs attention. Keep Studio open."
                    },
                );
                if ui.button("Review recovery").clicked() {
                    self.views.private.selected = private;
                    self.active_page = PageKind::Recordings;
                }
            });
        }
        if let Some(action) = live::show(
            ui,
            &mut self.views.live,
            self.session.studio(),
            &self.diagnostics,
            self.settings.mode,
            self.settings.listen_only_in_overlay,
            ready,
            armed,
        ) {
            let ctx = ui.ctx().clone();
            match action {
                LiveViewAction::History => {
                    self.active_page = PageKind::History;
                }
                LiveViewAction::OpenPathInExplorer(path) => {
                    self.control_bar.open_in_explorer(path, ctx);
                }
                LiveViewAction::OpenPathInVsCode(path) => {
                    self.control_bar.open_in_vs_code(path, ctx);
                }
                LiveViewAction::ReplayUnsentToDot => {
                    #[cfg(feature = "dot")]
                    self.dot_delivery.replay_unsent(&mut self.session.lock());
                }
            }
        }
    }

    fn show_active_view(&mut self, ui: &mut Ui) {
        match self.active_page {
            PageKind::Live => self.show_live_view(ui),
            PageKind::History => {
                let active = self.session.lock().active_transcript.clone();
                self.views
                    .history
                    .show(ui, &mut self.control_bar, active.as_deref());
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
                if self
                    .views
                    .private
                    .show(ui, &self.app_home, &mut self.player, &mut self.session)
                {
                    return;
                }
                recordings::show(
                    ui,
                    &mut self.views.recordings,
                    &self.app_home,
                    &mut self.player,
                    &mut self.session,
                );
            }
            PageKind::Hotkeys => {
                hotkeys::show(ui, &mut self.views.hotkeys, &mut self.hotkeys);
            }
            PageKind::Diagnostics => {
                if let Some(action) = diagnostics::show(
                    ui,
                    &mut self.views.diagnostics,
                    &mut self.devices,
                    &self.diagnostics,
                    self.session.studio(),
                    &self.daemon,
                ) {
                    match action {
                        DiagnosticsViewAction::OpenDaemon => {
                            self.active_page = PageKind::Daemon;
                        }
                    }
                }
            }
            PageKind::Backlog => {
                backlog::show(ui, &mut self.views.backlog, &self.daemon);
            }
            PageKind::Daemon => {
                if let Some(action) = daemon::show(
                    ui,
                    &mut self.views.daemon,
                    &self.daemon,
                    self.session.is_running(),
                    self.session.has_local_cached_models(),
                ) {
                    let ctx = ui.ctx().clone();
                    match action {
                        DaemonViewAction::OpenBacklog => {
                            self.active_page = PageKind::Backlog;
                        }
                        DaemonViewAction::UnloadStudioModels => {
                            let _ = self.session.unload_local_models();
                        }
                        DaemonViewAction::OpenPathInExplorer(path) => {
                            self.control_bar.open_in_explorer(path, ctx);
                        }
                        DaemonViewAction::OpenPathInVsCode(path) => {
                            self.control_bar.open_in_vs_code(path, ctx);
                        }
                    }
                }
            }
        }
    }

    fn show_overlay_editor(&mut self, ctx: &Context) {
        let overlay = self.hotkeys.overlay_state();
        let target = {
            let data = self.session.lock();
            (overlay.phase == OverlayPhase::Listening
                && data.composer_folder.is_some()
                && !data.is_private())
            .then_some((overlay.open_generation, data.active_document().appendix.id))
        };
        if self.views.editor_target != target {
            self.views.editor_target = None;
            self.views.overlay_editor = super::views::appendix::Editor::default();
        }
        if let Some((generation, document)) = target {
            if self.hotkeys.take_appendix_request(generation) {
                // The overlay always belongs to the active document.
                self.session.lock().return_to_live_document();
                self.views.editor_target = target;
                self.views.overlay_editor.visible = true;
                self.views.overlay_editor.focus = true;
            }
            if self.views.overlay_editor.visible {
                self.views
                    .overlay_editor
                    .popup(ctx, self.session.studio(), generation, document);
            }
        }
    }

    fn schedule_repaint(&self, ctx: &Context) {
        let minimized = ctx.input(|input| input.viewport().minimized.unwrap_or(false));
        let main_visible = !minimized && !self.hidden_to_tray;
        if main_visible && (self.has_visible_live_waveform() || self.rail_state.is_animating()) {
            ctx.request_repaint();
        } else {
            let busy = self.session.is_running() || self.player.is_playing();
            ctx.request_repaint_after(Duration::from_millis(if busy { 33 } else { 250 }));
        }
    }

    fn has_visible_live_waveform(&self) -> bool {
        (self.session.is_running()
            && self.session.lock().session == SessionStatus::Live
            && StudioViews::page_shows_waveform(self.active_page))
            || (self.active_page == PageKind::Daemon && self.views.daemon.has_active_observers())
    }

    fn show_window(&mut self, ctx: &Context) {
        self.hidden_for_resident_daemon = false;
        self.hidden_to_tray = false;
        self.daemon.set_studio_window_visible(true);
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        #[cfg(windows)]
        if let Some(hwnd) = self.dpi_guard.hwnd_bits()
            && let Err(error) = win32_window::ensure_window_on_screen(hwnd)
        {
            tracing::warn!(%error, "Could not ensure restored Studio window is on screen");
        }
        ctx.send_viewport_cmd(ViewportCommand::Focus);
    }

    fn sync_transcript_folder(&mut self) {
        let mut data = self.session.lock();
        let folder = crate::history::TranscriptFolder::resolve(
            &self.app_home,
            &self.settings.transcript_directory,
            self.settings.private || data.is_private(),
        )
        .ok();
        data.composer_folder.clone_from(&folder);
        drop(data);
        self.views.history.set_folder(folder);
        if self.active_page != PageKind::History {
            self.views.history.leave();
        }
        if self.active_page != PageKind::Daemon {
            self.views.daemon.detach_all_observers();
        }
    }

    fn poll_window_control(&mut self, ctx: &Context) {
        self.sync_transcript_folder();
        let hwnd = self.dpi_guard.hwnd_bits();
        if let Some(hwnd_bits) = hwnd {
            self.daemon.update_window_hwnd(hwnd_bits);
        }
        for request in self.daemon.poll_window_commands() {
            if request.reply.is_closed() {
                continue;
            }
            match request.command {
                StudioWindowCommand::SelectPage { page } => {
                    self.active_page = page;
                    ctx.request_repaint();
                    self.pending_page_replies.push((page, request.reply));
                }
                StudioWindowCommand::SelectHistory { folder, id } => {
                    if self
                        .session
                        .lock()
                        .composer_folder
                        .as_ref()
                        .map(|f| &f.path)
                        != Some(&folder)
                    {
                        let _ = request.reply.send(StudioWindowReply::Error {
                            message: "Studio is private or its transcript folder changed".into(),
                        });
                        continue;
                    }
                    self.active_page = PageKind::History;
                    self.views.history.select(ctx, id);
                    self.pending_page_replies
                        .push((PageKind::History, request.reply));
                    ctx.request_repaint();
                }
                StudioWindowCommand::Recovery { action, private } => {
                    self.session
                        .request_recovery(ctx, private, action, Some(request.reply));
                }
                StudioWindowCommand::Compose { command } => {
                    let result = if self.hotkeys.overlay_state().phase == OverlayPhase::Finishing {
                        Err("Dictation is finishing. Refresh composer status.".into())
                    } else {
                        self.session
                            .lock()
                            .handle_composer(&self.app_home, &self.settings, command)
                    };
                    let reply = match result {
                        Ok(status) => StudioWindowReply::Composer { status },
                        Err(message) => StudioWindowReply::Error { message },
                    };
                    let _ = request.reply.send(reply);
                    ctx.request_repaint();
                }
                StudioWindowCommand::Capture { region } => {
                    WindowCapture::request(ctx, hwnd, region, request.reply);
                }
            }
        }
    }

    fn flush_page_replies(&mut self) {
        let hwnd = self.dpi_guard.hwnd_bits();
        for (page, reply) in self.pending_page_replies.drain(..) {
            let _ = reply.send(StudioWindowReply::PageSelected { page, hwnd });
        }
    }

    fn handle_tray_and_minimize(&mut self, ctx: &Context) {
        if self.daemon.take_focus_window_request() {
            self.show_window(ctx);
        }
        let mut exit = false;
        for command in self.tray.poll() {
            match command {
                TrayCommand::ShowWindow => {
                    self.show_window(ctx);
                }
                TrayCommand::OpenTranscriptFolder => {
                    self.execute_command(StudioCommand::OpenTranscriptFolder, ctx);
                }
                TrayCommand::Exit => exit = true,
            }
        }
        self.check_exit(ctx, exit);
        #[cfg(windows)]
        self.sync_windows_tray_visibility();
        // Minimizing Studio to the system tray keeps the app open (and global hotkeys active);
        // only closing Studio while external daemon work keeps it resident relinquishes the window.
        self.daemon.set_studio_window_visible(
            studio_window_counts_as_open(self.hidden_for_resident_daemon)
                || self.session.unsaved()
                || self.session.recovery_busy(),
        );
    }

    #[cfg(windows)]
    fn sync_windows_tray_visibility(&mut self) {
        self.hidden_to_tray = self.hidden_for_resident_daemon || self.dpi_guard.hidden_to_tray();
    }
    fn model_idle_timeout(&self) -> Option<Duration> {
        let minutes = self.settings.model_idle_unload_minutes;
        (minutes > 0).then(|| Duration::from_secs(u64::from(minutes) * 60))
    }

    #[cfg(feature = "dot")]
    fn sync_dot_delivery(&mut self) {
        let request = self.hotkeys.sync_delivery(
            &mut self.settings.delivery,
            !self.settings.private && self.dot_delivery.ready(),
            self.dot_delivery.is_armed(),
            self.dot_delivery.arming(),
        );
        let mut data = self.session.lock();
        self.dot_delivery
            .configure_studio(&mut data, self.settings.delivery);
        if let Some(enable) = request.filter(|_| !self.settings.private) {
            self.dot_delivery.popup_request_studio(&mut data, enable);
        }
        self.dot_delivery
            .tick_studio(&mut data, self.settings.private);
    }

    fn sync_overlay_capture(&mut self) {
        let overlay = self.hotkeys.overlay_state();
        let overlay_active = matches!(
            overlay.phase,
            OverlayPhase::Listening | OverlayPhase::Finishing
        );
        let overlay_was_active = matches!(
            self.last_overlay_phase,
            OverlayPhase::Listening | OverlayPhase::Finishing
        );
        // The hotkey normally owns the launch. Only a transition (e.g. a
        // previous session still draining) can require a later UI handoff.
        if overlay.phase == OverlayPhase::Listening && !overlay.request_start_session {
            self.overlay_started_generation = Some(overlay.open_generation);
        }
        if overlay.phase == OverlayPhase::Listening
            && overlay.request_start_session
            && !self.session.is_running()
            && self.overlay_started_generation != Some(overlay.open_generation)
            && self.exit_gate == ExitGate::Open
            && self.hotkeys.take_overlay_start_request(
                overlay.open_generation,
                self.settings.listen_only_in_overlay,
            )
        {
            self.overlay_started_generation = Some(overlay.open_generation);
            if let Err(error) = self
                .session
                .start_overlay(&self.settings, overlay.activation.clone())
            {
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
        // The native hotkey has already closed an input it owns. Allow its
        // worker to finish without cancelling a slow model or a later press.
        if listen_only && overlay_was_active && !overlay_active && !overlay.owns_input() {
            self.session.stop();
        }
        if self.exit_gate == ExitGate::Open && !overlay_active {
            self.session.offer_overlay(&self.settings);
        }
        self.last_overlay_phase = overlay.phase;
        self.last_listen_only_in_overlay = listen_only;
    }

    fn tick_background(&mut self, ctx: &Context) {
        self.handle_tray_and_minimize(ctx);
        let now = Instant::now();
        #[cfg(feature = "dot")]
        self.dot_requests.poll(
            &self.app_home,
            self.settings.private || self.dot_delivery.is_armed(),
            self.hidden_to_tray,
            now,
        );
        self.session.poll();
        if self.session.recovery_busy() {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        self.control_bar
            .speech
            .poll(&mut self.diagnostics, self.session.is_running(), ctx);
        self.control_bar
            .poll(&mut self.settings, &mut self.session, ctx);
        #[cfg(feature = "dot")]
        self.sync_dot_delivery();
        #[cfg(not(feature = "dot"))]
        let _ = self
            .hotkeys
            .sync_delivery(&mut self.settings.delivery, false, false, false);
        if self.session.is_idle_unload_due(self.model_idle_timeout())
            && !self.control_bar.is_unloading_models()
        {
            self.control_bar.start_model_unload(
                &mut self.session,
                &self.daemon,
                ctx.clone(),
                false,
            );
        }
        self.sync_overlay_capture();
        self.hotkeys.sync_copy_options(
            &mut self.views.live.transcript.text_mode,
            self.views.live.transcript.show_timestamps,
        );
        let current_settings = StudioSettings::from_session(&self.settings);
        if current_settings == self.saved_studio_settings {
            self.settings_dirty_since = None;
        } else {
            let dirty_since = *self.settings_dirty_since.get_or_insert(now);
            if now.saturating_duration_since(dirty_since) >= SETTINGS_SAVE_DEBOUNCE {
                match current_settings.save(&self.app_home) {
                    Ok(()) => {
                        self.saved_studio_settings = current_settings;
                        self.settings_dirty_since = None;
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "Failed to save studio settings");
                        self.settings_dirty_since = Some(now);
                    }
                }
            }
        }
        if self.settings.model_idle_unload_minutes != self.last_daemon_idle_minutes {
            self.last_daemon_idle_minutes = self.settings.model_idle_unload_minutes;
            self.daemon
                .set_idle_timeout_minutes(self.last_daemon_idle_minutes);
        }
        self.sync_window_placement(now);
    }
}

/// Whether Studio should count as an open window for the in-process daemon's idle-exit policy.
///
/// Minimizing to the system tray keeps Studio open for the user (and its global hotkeys).
/// Only closing the window while external daemon sessions/backlog keep the process resident
/// relinquishes the Studio window slot so the daemon can exit once external work finishes.
const fn studio_window_counts_as_open(hidden_for_resident_daemon: bool) -> bool {
    !hidden_for_resident_daemon
}

fn studio_header(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    let colors = StudioTheme::for_ui(ui);
    let inner = Frame::new()
        .fill(colors.panel)
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            contents(ui);
        });
    let rect = inner.response.rect;
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, colors.border),
    );
}
impl eframe::App for StudioApp {
    fn raw_input_hook(&mut self, _ctx: &Context, input: &mut RawInput) {
        WindowCapture::on_input(input);
    }

    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.tick_background(ctx);
        #[cfg(feature = "dot")]
        if self.dot_delivery.is_active() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if self.settings_dirty_since.is_some() {
            ctx.request_repaint_after(SETTINGS_SAVE_DEBOUNCE);
        }
        if self.placement_dirty_since.is_some() {
            ctx.request_repaint_after(WINDOW_PLACEMENT_SAVE_DEBOUNCE);
        }
        if !self.session.is_running() && self.session.models_loaded() {
            ctx.request_repaint_after(Duration::from_secs(15));
        }
        if self.hidden_for_resident_daemon {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let colors = StudioTheme::for_ui(ui);
        let ctx = ui.ctx().clone();
        let previous_theme = self.settings.theme;
        if std::mem::take(&mut self.pending_initial_maximize) {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
        }
        self.sync_window_min_size_for_dpi(&ctx);
        self.poll_window_control(&ctx);
        self.tick_background(&ctx);
        if self.active_page != PageKind::Hotkeys && self.views.hotkeys.is_capturing() {
            self.views.hotkeys.cancel_capture();
            self.hotkeys.set_paused(false);
        }
        let mut data = self.session.lock();
        data.ingest_logs(&self.log_buffer, &mut self.log_cursor);
        drop(data);
        self.handle_shortcuts(&ctx);

        // The top Panel clips to its previously stored size during resize. A
        // regular frame measures the wrapped controls before the page takes space.
        let prev_spacing_y = ui.spacing().item_spacing.y;
        ui.spacing_mut().item_spacing.y = 0.0;
        studio_header(ui, |ui| {
            ui.spacing_mut().item_spacing.y = prev_spacing_y;
            #[cfg(feature = "dot")]
            let dot_armed = self.dot_delivery.is_armed();
            #[cfg(feature = "dot")]
            let dot_delivery = &mut self.dot_delivery;
            #[cfg(feature = "dot")]
            let mut dot_action = None;
            control_bar::show(
                ui,
                &mut self.control_bar,
                &mut self.settings,
                &mut self.devices,
                &mut self.session,
                &self.daemon,
                &mut self.command_palette,
                #[cfg(feature = "dot")]
                dot_armed,
                #[cfg(not(feature = "dot"))]
                false,
                #[cfg(not(feature = "dot"))]
                |_, _, _| {},
                #[cfg(feature = "dot")]
                |ui, settings, session| {
                    let dot_snapshot = DotBatcherSnapshot::from_studio(&session.lock());
                    dot_action = dot_delivery.show(
                        ui,
                        &dot_snapshot,
                        settings.private,
                        &mut settings.delivery,
                        |since| session.lock().latest_dot_words(since),
                    );
                },
            );
            #[cfg(windows)]
            self.dpi_guard
                .set_minimize_to_tray(self.settings.minimize_to_tray && self.tray.available());
            #[cfg(feature = "dot")]
            {
                if !self.settings.private && !self.dot_delivery.is_armed() {
                    self.dot_requests
                        .show_prompt(ui, &mut self.control_bar.settings_open);
                }
                let mut data = self.session.lock();
                self.dot_delivery
                    .configure_studio(&mut data, self.settings.delivery);
                if let Some(action) = dot_action {
                    self.dot_delivery.apply_studio_action(&mut data, action);
                }
            }
        });
        self.sync_transcript_folder();
        let rail_rect = nav_rail::reserve_rail_strip(ui, self.active_page);
        ui.spacing_mut().item_spacing.y = prev_spacing_y;

        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(colors.panel)
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = prev_spacing_y;
                self.show_active_view(ui);
            });
        self.flush_page_replies();
        self.show_overlay_editor(&ctx);

        nav_rail::show_drawer(ui, rail_rect, &mut self.active_page, &mut self.rail_state);

        let command_context = self.command_context();
        if let Some(command) =
            command_palette::show(&ctx, &mut self.command_palette, &command_context)
        {
            self.execute_command(command, &ctx);
        }

        // Complete the current frame with its original style. The next root
        // and child passes start with the user's new egui theme preference.
        if self.settings.theme != previous_theme {
            self.settings.theme.activate(&ctx);
        }

        self.show_exit_guard(&ctx);
        if self.exit_gate == ExitGate::Open && self.last_overlay_phase == OverlayPhase::Hidden {
            self.session.offer_overlay(&self.settings);
        }
        self.schedule_repaint(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        #[cfg(feature = "dot")]
        self.dot_requests.stop();
        let current_settings = StudioSettings::from_session(&self.settings);
        if current_settings != self.saved_studio_settings
            && let Err(error) = current_settings.save(&self.app_home)
        {
            tracing::warn!(error = %error, "Failed to save studio settings on exit");
        }
        if let Some(placement) = self.pending_window_placement
            && self.saved_window_placement != Some(placement)
            && let Err(error) = placement.save(&self.app_home)
        {
            tracing::warn!(%error, "Failed to save Studio window placement on exit");
        }
        #[cfg(feature = "dot")]
        self.dot_delivery
            .disconnect_studio(&mut self.session.lock());
        #[cfg(feature = "dot")]
        self.dot_delivery.flush_cursor_writer();
        self.hotkeys.shutdown();
        self.tray.shutdown();
        self.session.shutdown(Duration::from_secs(2));
        self.daemon.shutdown();
        self.player.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_measures_its_new_height_on_the_first_resize_frame() {
        let ctx = Context::default();
        let mut heights = Vec::new();
        for width in [1758.0, 440.0, 1758.0] {
            let viewport = eframe::egui::Rect::from_min_size(
                eframe::egui::Pos2::ZERO,
                eframe::egui::vec2(width, 320.0),
            );
            let input = eframe::egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            };
            let mut frame = ctx.run_ui(input, |ui| {
                let mut last = None;
                studio_header(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for _ in 0..12 {
                            let control = ui.add_sized(
                                [140.0, 20.0],
                                eframe::egui::Button::new("Header control"),
                            );
                            assert!(ui.clip_rect().contains_rect(control.rect));
                            last = Some(control.rect);
                        }
                    });
                });
                let page = ui.label("Main page");
                assert!(last.unwrap().bottom() < page.rect.top());
                if heights.len() < 3 {
                    heights.push(page.rect.top());
                }
            });
            frame.textures_delta.clear();
        }
        assert!(heights[1] > heights[0]);
        assert_eq!(heights[0], heights[2]);
    }

    #[test]
    fn clear_eframe_persisted_window_geometry_strips_stale_position_and_state() {
        let polluted = ViewportBuilder::default()
            .with_title("Teamy Transcriber")
            .with_min_inner_size(MIN_WINDOW_INNER_SIZE)
            .with_position([7986.0, 1676.0])
            .with_inner_size([878.0, 1048.0])
            .with_maximized(true)
            .with_fullscreen(true);

        let cleaned = clear_eframe_persisted_window_geometry(polluted);
        assert_eq!(cleaned.position, None);
        assert_eq!(cleaned.inner_size, Some(DEFAULT_WINDOW_INNER_SIZE.into()));
        assert_eq!(cleaned.maximized, None);
        assert_eq!(cleaned.fullscreen, None);
        assert_eq!(cleaned.title.as_deref(), Some("Teamy Transcriber"));
        assert_eq!(cleaned.min_inner_size, Some(MIN_WINDOW_INNER_SIZE.into()));
    }

    #[test]
    fn studio_defaults_to_live_view_with_collapsed_rail_and_ipa_enabled() {
        use crate::transcript::TranscriptTextMode;
        assert_eq!(PageKind::default(), PageKind::Live);
        let rail = NavRailState::default();
        assert_eq!(rail.current_width(), NavRailState::COLLAPSED_WIDTH);
        let views = StudioViews::default();
        assert_eq!(
            views.live.transcript.text_mode,
            TranscriptTextMode::WordsAndIpa
        );
        assert!(!ControlBarState::default().settings_open);
        assert!(!CommandPaletteState::default().is_open());
    }

    #[test]
    fn minimizing_to_tray_keeps_studio_counted_as_open_for_daemon_idle_shutdown() {
        assert!(studio_window_counts_as_open(false));
        assert!(!studio_window_counts_as_open(true));
    }
}
