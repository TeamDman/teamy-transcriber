//! Per-pane header bar with the tab strip, split controls, and context menu.

use super::ids::PaneId;
use super::ids::SplitSide;
use super::ids::TabId;
use super::split::split_label;
use super::tab::PageKind;
use super::workspace::WorkspaceState;
use crate::ui_egui::icons::Icon;
use crate::ui_egui::icons::icon_button;
use crate::ui_egui::icons::icon_menu_button;
use crate::ui_egui::icons::inline_icon;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::CornerRadius;
use eframe::egui::Frame;
use eframe::egui::Margin;
use eframe::egui::Rect;
use eframe::egui::RichText;
use eframe::egui::Sense;
use eframe::egui::Stroke;
use eframe::egui::Ui;
use eframe::egui::Vec2;

/// Drag gesture started from a tab chip.
#[derive(Debug, Default)]
pub struct TabDragState {
    pub tab: Option<TabId>,
}

/// Geometry reported by the header so the app can resolve tab-strip drops.
#[derive(Debug)]
pub struct PaneHeaderResponse {
    pub begin_drag: Option<TabId>,
    pub tab_strip_rect: Rect,
    pub tab_rects: Vec<(TabId, Rect)>,
}

impl Default for PaneHeaderResponse {
    fn default() -> Self {
        Self {
            begin_drag: None,
            tab_strip_rect: Rect::NOTHING,
            tab_rects: Vec::new(),
        }
    }
}

/// Render one pane's header and mutate workspace state for direct actions.
pub fn show_pane_header(
    ui: &mut Ui,
    workspace: &mut WorkspaceState,
    pane: PaneId,
) -> PaneHeaderResponse {
    let mut response = PaneHeaderResponse::default();
    Frame::new()
        .fill(StudioTheme::PANEL_ALT)
        .stroke(Stroke::new(1.0, StudioTheme::BORDER))
        .inner_margin(Margin::symmetric(6, 4))
        .corner_radius(CornerRadius::same(4))
        .show(ui, |ui| {
            let strip = ui
                .horizontal(|ui| {
                    let tabs = workspace
                        .panes
                        .get(&pane)
                        .map_or_else(Vec::new, |state| state.tabs.clone());
                    for tab in tabs {
                        let chip = show_tab_chip(ui, workspace, pane, tab, &mut response);
                        response.tab_rects.push((tab, chip));
                    }
                    new_tab_menu(ui, workspace, pane);
                    ui.with_layout(
                        eframe::egui::Layout::right_to_left(eframe::egui::Align::Center),
                        |ui| {
                            pane_menu_button(ui, workspace, pane);
                            if icon_button(
                                ui,
                                Icon::SplitDown,
                                22.0,
                                14.0,
                                StudioTheme::MUTED,
                                false,
                                "Split down (Ctrl+Shift+\\)",
                            )
                            .clicked()
                            {
                                split_with_timeline(workspace, pane, SplitSide::Bottom);
                            }
                            if icon_button(
                                ui,
                                Icon::SplitRight,
                                22.0,
                                14.0,
                                StudioTheme::MUTED,
                                false,
                                "Split right (Ctrl+\\)",
                            )
                            .clicked()
                            {
                                split_with_timeline(workspace, pane, SplitSide::Right);
                            }
                        },
                    );
                })
                .response;
            response.tab_strip_rect = strip.rect;
            strip.context_menu(|ui| {
                pane_menu(ui, workspace, pane);
            });
        });
    response
}

fn show_tab_chip(
    ui: &mut Ui,
    workspace: &mut WorkspaceState,
    pane: PaneId,
    tab: TabId,
    response: &mut PaneHeaderResponse,
) -> Rect {
    let Some(metadata) = workspace.tab(tab).cloned() else {
        return Rect::NOTHING;
    };
    let active = workspace.panes.get(&pane).and_then(|state| state.active) == Some(tab);
    let color = metadata
        .group_id
        .and_then(|group| workspace.groups.get(&group))
        .map(|group| group.color);
    let tint = if active {
        StudioTheme::TEXT
    } else {
        StudioTheme::MUTED
    };
    ui.horizontal(|ui| {
        if let Some(color) = color {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(4.0, 14.0), Sense::hover());
            ui.painter().rect_filled(rect, 1.0, color);
        }
        if metadata.pinned {
            inline_icon(ui, Icon::Pin, 12.0, StudioTheme::ACCENT);
        }
        let text = RichText::new(&metadata.title).color(tint);
        let chip = ui.selectable_label(active, text);
        if chip.clicked() {
            workspace.activate_tab(tab);
        }
        if chip.middle_clicked() {
            workspace.close_tab(tab);
        }
        if chip.drag_started() {
            response.begin_drag = Some(tab);
        }
        chip.context_menu(|ui| {
            if ui
                .button(if metadata.pinned {
                    "Unpin tab"
                } else {
                    "Pin tab"
                })
                .clicked()
            {
                workspace.toggle_pinned(tab);
                ui.close();
            }
            if ui.button("Close tab").clicked() {
                workspace.close_tab(tab);
                ui.close();
            }
            if metadata.group_id.is_some() && ui.button("Remove from group").clicked() {
                workspace.ungroup_tab(tab);
                ui.close();
            }
        });
        if metadata.closeable
            && icon_button(
                ui,
                Icon::Close,
                16.0,
                10.0,
                StudioTheme::MUTED,
                false,
                "Close tab",
            )
            .clicked()
        {
            workspace.close_tab(tab);
        }
        chip.rect
    })
    .inner
}

fn new_tab_menu(ui: &mut Ui, workspace: &mut WorkspaceState, pane: PaneId) {
    icon_menu_button(
        ui,
        Icon::Plus,
        20.0,
        12.0,
        StudioTheme::MUTED,
        "Open a new tab",
        |ui| {
            for page in PageKind::ALL {
                if ui.button(page.label()).clicked() {
                    workspace.open_tab(page, page.label(), pane);
                    ui.close();
                }
            }
        },
    );
}

fn pane_menu_button(ui: &mut Ui, workspace: &mut WorkspaceState, pane: PaneId) {
    icon_menu_button(
        ui,
        Icon::MoreHorizontal,
        22.0,
        14.0,
        StudioTheme::MUTED,
        "Pane layout options",
        |ui| {
            pane_menu(ui, workspace, pane);
        },
    );
}

fn pane_menu(ui: &mut Ui, workspace: &mut WorkspaceState, pane: PaneId) {
    for side in SplitSide::ALL {
        if ui.button(split_label(side)).clicked() {
            split_with_timeline(workspace, pane, side);
            ui.close();
        }
    }
    ui.separator();
    if ui.button("Join pane").clicked() {
        workspace.join_pane(pane);
        ui.close();
    }
    if ui.button("Close pane").clicked() {
        workspace.close_pane(pane);
        ui.close();
    }
}

fn split_with_timeline(workspace: &mut WorkspaceState, pane: PaneId, side: SplitSide) {
    if let Some(new_pane) = workspace.split_pane(pane, side) {
        workspace.open_tab(PageKind::Timeline, "Timeline", new_pane);
    }
}
