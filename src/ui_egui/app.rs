//! `eframe` application: workspace chrome, views, and live session wiring.

use crate::native_whisper::cuda::CudaWhisperOptions;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::ui_egui::audio_player::AudioPlayer;
use crate::ui_egui::chrome::ids::PaneId;
use crate::ui_egui::chrome::ids::SplitSide;
use crate::ui_egui::chrome::ids::TabId;
use crate::ui_egui::chrome::split::nearest_side;
use crate::ui_egui::chrome::split::paint_drop_preview;
use crate::ui_egui::chrome::split::pointer_in_split_zone;
use crate::ui_egui::chrome::split::show_split_handles;
use crate::ui_egui::chrome::tab::PageKind;
use crate::ui_egui::chrome::tab_rail;
use crate::ui_egui::chrome::toolbar;
use crate::ui_egui::chrome::toolbar::PaneHeaderResponse;
use crate::ui_egui::chrome::toolbar::TabDragState;
use crate::ui_egui::chrome::workspace::PaneState;
use crate::ui_egui::chrome::workspace::WorkspaceState;
use crate::ui_egui::control_bar;
use crate::ui_egui::session::DeviceInventory;
use crate::ui_egui::session::DiagnosticsInfo;
use crate::ui_egui::session::SessionController;
use crate::ui_egui::session::SessionSettings;
use crate::ui_egui::session::SessionStatus;
use crate::ui_egui::session::studio_log_buffer;
use crate::ui_egui::theme::StudioTheme;
use crate::ui_egui::views::TabView;
use crate::ui_egui::views::diagnostics;
use crate::ui_egui::views::event_log;
use crate::ui_egui::views::live;
use crate::ui_egui::views::recordings;
use crate::ui_egui::views::timeline;
use crate::ui_egui::views::waveforms;
use crate::ui_egui::win32_window;
use crate::ui_egui::win32_window::WindowDpiGuard;
use eframe::egui::Align2;
use eframe::egui::CentralPanel;
use eframe::egui::Context;
use eframe::egui::FontId;
use eframe::egui::Frame;
use eframe::egui::Key;
use eframe::egui::Modifiers;
use eframe::egui::Pos2;
use eframe::egui::Stroke;
use eframe::egui::StrokeKind;
use eframe::egui::Ui;
use eframe::egui::UiBuilder;
use eframe::egui::ViewportCommand;
use eframe::egui::pos2;
use eframe::egui::vec2;
use std::collections::BTreeMap;
use std::time::Duration;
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
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size(DEFAULT_WINDOW_INNER_SIZE)
            .with_min_inner_size(MIN_WINDOW_INNER_SIZE)
            .with_title("Teamy Transcriber Studio"),
        ..eframe::NativeOptions::default()
    };
    let app_home = app_home.clone();
    let cache_home = cache_home.clone();
    let cancellation = cancellation.clone();
    eframe::run_native(
        "Teamy Transcriber Studio",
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
    workspace: WorkspaceState,
    views: BTreeMap<TabId, TabView>,
    session: SessionController,
    player: AudioPlayer,
    settings: SessionSettings,
    devices: DeviceInventory,
    diagnostics: DiagnosticsInfo,
    log_buffer: LogBuffer,
    log_cursor: usize,
    drag: TabDragState,
    pane_headers: BTreeMap<PaneId, PaneHeaderResponse>,
    pane_rects: Vec<(PaneId, eframe::egui::Rect)>,
    app_home: AppHome,
    cancellation: CancellationScope,
    dpi_guard: WindowDpiGuard,
    last_pixels_per_point: Option<f32>,
    last_zoom_factor: f32,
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
        let (workspace, views) = build_default_workspace();
        let mut settings = SessionSettings::default();
        let mut session = SessionController::new(app_home.clone(), cache_home, cuda);
        session.auto_start(&devices, &diagnostics, &mut settings);
        Self {
            workspace,
            views,
            session,
            player: AudioPlayer::new(),
            settings,
            devices,
            diagnostics,
            log_buffer: studio_log_buffer(),
            log_cursor: 0,
            drag: TabDragState::default(),
            pane_headers: BTreeMap::new(),
            pane_rects: Vec::new(),
            app_home,
            cancellation,
            dpi_guard,
            last_pixels_per_point: None,
            last_zoom_factor: zoom_factor,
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
        let ctrl = Modifiers::CTRL;
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::NONE
        };
        if ctx.input_mut(|input| input.consume_key(ctrl_shift, Key::Backslash)) {
            self.split_active(SplitSide::Bottom);
        } else if ctx.input_mut(|input| input.consume_key(ctrl, Key::Backslash)) {
            self.split_active(SplitSide::Right);
        }
        if ctx.input_mut(|input| input.consume_key(ctrl_shift, Key::Tab)) {
            self.workspace.cycle_tab(false);
        } else if ctx.input_mut(|input| input.consume_key(ctrl, Key::Tab)) {
            self.workspace.cycle_tab(true);
        }
        if ctx.input_mut(|input| input.consume_key(ctrl, Key::T)) {
            self.open_tab_in_pane(self.workspace.active_pane, PageKind::Timeline);
        }
        if ctx.input_mut(|input| input.consume_key(ctrl, Key::W)) {
            self.close_active_tab();
        }
        if ctx.input_mut(|input| input.consume_key(ctrl, Key::B)) {
            self.workspace.rail_collapsed = !self.workspace.rail_collapsed;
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
        ] {
            if ctx.input_mut(|input| input.consume_key(ctrl, key)) {
                self.workspace.activate_tab_index(index);
            }
        }
    }

    fn split_active(&mut self, side: SplitSide) {
        let pane = self.workspace.active_pane;
        if let Some(new_pane) = self.workspace.split_pane(pane, side) {
            self.open_tab_in_pane(new_pane, PageKind::Timeline);
        }
    }

    fn open_tab_in_pane(&mut self, pane: PaneId, kind: PageKind) {
        if let Some(id) = self.workspace.open_tab(kind, kind.label(), pane) {
            self.views.insert(id, TabView::for_page(kind));
        }
    }

    fn close_active_tab(&mut self) {
        if let Some(tab) = self.workspace.active_tab() {
            self.workspace.close_tab(tab);
            self.views.remove(&tab);
        }
    }

    fn show_pane(&mut self, ui: &mut Ui, pane: PaneId) {
        Frame::new()
            .fill(StudioTheme::PANEL)
            .stroke(Stroke::new(1.0, StudioTheme::BORDER))
            .inner_margin(4)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let header = toolbar::show_pane_header(ui, &mut self.workspace, pane);
                if let Some(tab) = header.begin_drag {
                    self.drag.tab = Some(tab);
                }
                self.pane_headers.insert(pane, header);
                ui.add_space(2.0);
                let active = self
                    .workspace
                    .panes
                    .get(&pane)
                    .and_then(PaneState::active_tab);
                let Some(active) = active else {
                    self.show_empty_pane(ui, pane);
                    return;
                };
                let Some(kind) = self.workspace.tabs.get(&active).map(|tab| tab.page) else {
                    return;
                };
                self.views
                    .entry(active)
                    .or_insert_with(|| TabView::for_page(kind));
                let Some(view) = self.views.get_mut(&active) else {
                    return;
                };
                match view {
                    TabView::Live(state) => {
                        live::show(
                            ui,
                            state,
                            self.session.studio(),
                            &self.diagnostics,
                            self.settings.mode,
                        );
                    }
                    TabView::Timeline(state) => {
                        timeline::show(ui, state, self.session.studio(), &mut self.player);
                    }
                    TabView::Waveforms(state) => {
                        waveforms::show(ui, state, self.session.studio(), &mut self.player);
                    }
                    TabView::EventLog(state) => {
                        event_log::show(ui, state, &self.log_buffer);
                    }
                    TabView::Recordings(state) => {
                        recordings::show(ui, state, &self.app_home, &mut self.player);
                    }
                    TabView::Diagnostics(state) => {
                        diagnostics::show(
                            ui,
                            state,
                            &mut self.devices,
                            &self.diagnostics,
                            self.session.studio(),
                        );
                    }
                }
            });
    }

    fn show_empty_pane(&mut self, ui: &mut Ui, pane: PaneId) {
        ui.vertical_centered(|ui| {
            ui.add_space(24.0);
            ui.label(eframe::egui::RichText::new("This pane is empty").color(StudioTheme::MUTED));
            ui.menu_button("+ New Tab", |ui| {
                for page in PageKind::ALL {
                    if ui.button(page.label()).clicked() {
                        self.open_tab_in_pane(pane, page);
                        ui.close();
                    }
                }
            });
        });
    }

    fn show_drag_overlay(&mut self, ui: &mut Ui) {
        let Some(tab) = self.drag.tab else {
            return;
        };
        let Some(pointer) = ui.ctx().input(|input| input.pointer.interact_pos()) else {
            return;
        };
        let Some((pane, rect)) = self
            .pane_rects
            .iter()
            .find(|(_, rect)| rect.contains(pointer))
            .copied()
        else {
            if ui.ctx().input(|input| input.pointer.any_released()) {
                self.drag.tab = None;
            }
            return;
        };
        let over_tabs = self
            .pane_headers
            .get(&pane)
            .is_some_and(|header| header.tab_strip_rect.contains(pointer));
        let insertion = if over_tabs {
            self.pane_headers.get(&pane).map(|header| {
                let index = header
                    .tab_rects
                    .iter()
                    .position(|(_, chip)| pointer.x < chip.center().x)
                    .unwrap_or(header.tab_rects.len());
                let x = header
                    .tab_rects
                    .get(index)
                    .map_or(pointer.x, |(_, chip)| chip.left());
                (x, header.tab_strip_rect.top())
            })
        } else {
            None
        };
        if let Some((x, y)) = insertion {
            ui.painter().line_segment(
                [pos2(x, y), pos2(x, y + 20.0)],
                Stroke::new(2.0, StudioTheme::ACCENT),
            );
        } else if pointer_in_split_zone(rect, pointer) {
            let side = nearest_side(rect, pointer);
            let preview = paint_drop_preview(ui, rect, side, StudioTheme::ACCENT);
            ui.painter().text(
                preview.center(),
                Align2::CENTER_CENTER,
                super::chrome::split::split_label(side),
                FontId::proportional(12.0),
                StudioTheme::TEXT,
            );
        } else {
            ui.painter().rect_stroke(
                rect.shrink(2.0),
                4.0,
                Stroke::new(2.0, StudioTheme::ACCENT),
                StrokeKind::Inside,
            );
        }
        if let Some(metadata) = self.workspace.tab(tab) {
            ui.painter().text(
                pointer + vec2(14.0, 14.0),
                Align2::LEFT_TOP,
                &metadata.title,
                FontId::proportional(12.0),
                StudioTheme::TEXT,
            );
        }
        if ui.ctx().input(|input| input.pointer.any_released()) {
            self.drag.tab = None;
            self.drop_tab(tab, pane, pointer, over_tabs);
        }
    }

    fn drop_tab(&mut self, tab: TabId, pane: PaneId, pointer: Pos2, over_tabs: bool) {
        if over_tabs {
            let index = self.pane_headers.get(&pane).map_or(usize::MAX, |header| {
                header
                    .tab_rects
                    .iter()
                    .position(|(_, chip)| pointer.x < chip.center().x)
                    .unwrap_or(header.tab_rects.len())
            });
            self.workspace.move_tab(tab, pane, index);
        } else if let Some((_, rect)) = self
            .pane_rects
            .iter()
            .find(|(candidate, _)| *candidate == pane)
            .copied()
        {
            if pointer_in_split_zone(rect, pointer) {
                let side = nearest_side(rect, pointer);
                self.workspace.drag_tab_to_split(tab, pane, side);
            } else {
                self.workspace.move_tab(tab, pane, usize::MAX);
            }
        }
    }

    fn has_visible_live_waveform(&self) -> bool {
        if !self.session.is_running() {
            return false;
        }
        let is_live = self.session.lock().session == SessionStatus::Live;
        if !is_live {
            return false;
        }
        self.workspace.panes.values().any(|pane| {
            pane.active_tab()
                .and_then(|tab_id| self.workspace.tabs.get(&tab_id))
                .is_some_and(|tab| matches!(tab.page, PageKind::Live | PageKind::Waveforms))
        })
    }
}

impl eframe::App for StudioApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.sync_window_min_size_for_dpi(&ctx);
        self.session.poll();
        let mut data = self.session.lock();
        data.ingest_logs(&self.log_buffer, &mut self.log_cursor);
        drop(data);
        if self.cancellation.is_cancelled() {
            self.session.stop();
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        self.handle_shortcuts(&ctx);
        eframe::egui::Panel::top("studio-controls")
            .frame(
                Frame::new()
                    .fill(StudioTheme::PANEL)
                    .inner_margin(eframe::egui::Margin::symmetric(10, 6)),
            )
            .show(ui, |ui| {
                control_bar::show(ui, &mut self.settings, &mut self.devices, &mut self.session);
            });
        let rail_width = if self.workspace.rail_collapsed {
            46.0
        } else {
            220.0
        };
        eframe::egui::Panel::left("studio-rail")
            .resizable(false)
            .exact_size(rail_width)
            .show(ui, |ui| {
                let response = tab_rail::show_tab_rail(ui, &mut self.workspace);
                if let Some(tab) = response.activate {
                    self.workspace.activate_tab(tab);
                }
            });
        CentralPanel::default()
            .frame(Frame::new().fill(StudioTheme::BG))
            .show(ui, |ui| {
                let bounds = ui.available_rect_before_wrap();
                self.pane_rects = self.workspace.pane_rects(bounds);
                self.pane_headers.clear();
                let rects = self.pane_rects.clone();
                for (pane, rect) in rects {
                    ui.scope_builder(
                        UiBuilder::new()
                            .max_rect(rect)
                            .id_salt(("studio-pane", pane)),
                        |ui| self.show_pane(ui, pane),
                    );
                }
                let handles = self.workspace.split_handles(bounds);
                let workspace = &mut self.workspace;
                show_split_handles(
                    ui,
                    &handles,
                    StudioTheme::ACCENT,
                    |path, split_bounds, pointer| {
                        workspace.resize_split(path, split_bounds, pointer);
                    },
                );
                self.show_drag_overlay(ui);
            });
        let tabs = &self.workspace.tabs;
        self.views.retain(|id, _| tabs.contains_key(id));
        let minimized = ctx.input(|input| input.viewport().minimized.unwrap_or(false));
        if !minimized && self.has_visible_live_waveform() {
            ctx.request_repaint();
        } else {
            let busy = self.session.is_running() || self.player.is_playing();
            ctx.request_repaint_after(Duration::from_millis(if busy { 33 } else { 250 }));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.session.shutdown(Duration::from_secs(2));
        self.player.shutdown();
    }
}

fn build_default_workspace() -> (WorkspaceState, BTreeMap<TabId, TabView>) {
    let mut workspace = WorkspaceState::new();
    workspace.rail_collapsed = true;
    let mut views = BTreeMap::new();
    let main_pane = workspace.active_pane;
    for page in PageKind::ALL {
        if let Some(id) = workspace.open_tab(page, page.label(), main_pane) {
            views.insert(id, TabView::for_page(page));
        }
    }
    if let Some(first) = workspace
        .panes
        .get(&main_pane)
        .and_then(|pane| pane.tabs.first())
    {
        workspace.activate_tab(*first);
    }
    (workspace, views)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_workspace_lands_on_clean_live_tab_with_diagnostic_tabs_accessible() {
        let (workspace, views) = build_default_workspace();
        assert_eq!(workspace.panes.len(), 1);
        assert!(workspace.rail_collapsed);
        assert_eq!(workspace.tabs.len(), PageKind::ALL.len());
        assert_eq!(views.len(), PageKind::ALL.len());
        let main = workspace.panes.values().next().unwrap();
        assert_eq!(
            main.active
                .and_then(|tab| workspace.tabs.get(&tab))
                .map(|tab| tab.page),
            Some(PageKind::Live)
        );
    }
}
