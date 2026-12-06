//! Collapsible vertical tab rail with pinned, grouped, and loose tabs.

use super::ids::TabGroupId;
use super::ids::TabId;
use super::tab::PageKind;
use super::tab::TabGroup;
use super::workspace::WorkspaceState;
use crate::ui_egui::icons::Icon;
use crate::ui_egui::icons::icon_button;
use crate::ui_egui::icons::icon_menu_button;
use crate::ui_egui::icons::inline_icon;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::RichText;
use eframe::egui::Sense;
use eframe::egui::Ui;
use eframe::egui::Vec2;

/// Tab activation requested by the rail this frame.
#[derive(Debug, Default)]
pub struct TabRailResponse {
    pub activate: Option<TabId>,
}

/// Render the rail, mutating workspace state for pin, group, and tab actions.
pub fn show_tab_rail(ui: &mut Ui, workspace: &mut WorkspaceState) -> TabRailResponse {
    let mut response = TabRailResponse::default();
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if !workspace.rail_collapsed {
            ui.label(
                RichText::new("STUDIO TABS")
                    .small()
                    .strong()
                    .color(StudioTheme::MUTED),
            );
        }
        let tooltip = "Toggle tab rail (Ctrl+B)";
        let toggle_icon = if workspace.rail_collapsed {
            Icon::SidebarExpand
        } else {
            Icon::SidebarCollapse
        };
        if icon_button(
            ui,
            toggle_icon,
            24.0,
            15.0,
            StudioTheme::MUTED,
            false,
            tooltip,
        )
        .clicked()
        {
            workspace.rail_collapsed = !workspace.rail_collapsed;
        }
    });
    ui.add_space(2.0);
    if workspace.rail_collapsed {
        show_compact(ui, workspace, &mut response);
    } else {
        show_expanded(ui, workspace, &mut response);
    }
    response
}

fn show_compact(ui: &mut Ui, workspace: &mut WorkspaceState, response: &mut TabRailResponse) {
    let tabs = ordered_tabs(workspace, true);
    for tab in tabs {
        let Some(metadata) = workspace.tab(tab).cloned() else {
            continue;
        };
        let color = metadata
            .group_id
            .and_then(|group| workspace.groups.get(&group))
            .map(|group| group.color);
        ui.horizontal(|ui| {
            if let Some(color) = color {
                let (rect, _) = ui.allocate_exact_size(Vec2::new(3.0, 18.0), Sense::hover());
                ui.painter().rect_filled(rect, 1.0, color);
            }
            let active = workspace.active_tab() == Some(tab);
            let tooltip = if metadata.title == metadata.page.label() {
                metadata.title.clone()
            } else {
                format!("{} - {}", metadata.title, metadata.page.label())
            };
            if icon_button(
                ui,
                metadata.page.icon(),
                28.0,
                16.0,
                StudioTheme::MUTED,
                active,
                &tooltip,
            )
            .clicked()
            {
                response.activate = Some(tab);
            }
        });
    }
    ui.add_space(4.0);
    new_tab_button(ui, workspace, true);
}

fn show_expanded(ui: &mut Ui, workspace: &mut WorkspaceState, response: &mut TabRailResponse) {
    let pinned = workspace.pinned_tabs();
    if !pinned.is_empty() {
        section_label(ui, "PINNED");
        for tab in pinned {
            show_tab_row(ui, workspace, tab, response);
        }
        ui.add_space(6.0);
    }

    let groups = workspace.groups.keys().copied().collect::<Vec<_>>();
    for group in groups {
        show_group(ui, workspace, group, response);
    }

    let loose = workspace
        .ungrouped_tabs()
        .into_iter()
        .filter(|tab| {
            !workspace
                .tabs
                .get(tab)
                .is_some_and(|metadata| metadata.pinned)
        })
        .collect::<Vec<_>>();
    if !loose.is_empty() {
        section_label(ui, "TABS");
        for tab in loose {
            show_tab_row(ui, workspace, tab, response);
        }
    }
    ui.add_space(6.0);
    new_tab_button(ui, workspace, false);
}

fn ordered_tabs(workspace: &WorkspaceState, include_collapsed: bool) -> Vec<TabId> {
    let mut tabs = workspace.pinned_tabs();
    for (group_id, group) in &workspace.groups {
        if group.collapsed && !include_collapsed {
            continue;
        }
        for tab in workspace.group_tabs(*group_id) {
            if !tabs.contains(&tab) {
                tabs.push(tab);
            }
        }
    }
    for tab in workspace.ungrouped_tabs() {
        if !tabs.contains(&tab) {
            tabs.push(tab);
        }
    }
    tabs
}

fn section_label(ui: &mut Ui, label: &str) {
    ui.add_space(4.0);
    ui.label(
        RichText::new(label)
            .small()
            .strong()
            .color(StudioTheme::MUTED),
    );
}

fn show_group(
    ui: &mut Ui,
    workspace: &mut WorkspaceState,
    group_id: TabGroupId,
    response: &mut TabRailResponse,
) {
    let Some(group) = workspace.groups.get(&group_id).cloned() else {
        return;
    };
    let collapsed = group.collapsed;
    let header = ui
        .horizontal(|ui| {
            let chevron = if collapsed {
                Icon::ChevronRight
            } else {
                Icon::ChevronDown
            };
            if icon_button(
                ui,
                chevron,
                18.0,
                11.0,
                StudioTheme::MUTED,
                false,
                if collapsed {
                    "Expand group"
                } else {
                    "Collapse group"
                },
            )
            .clicked()
            {
                workspace.toggle_group_collapsed(group_id);
            }
            let (rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 8.0), Sense::hover());
            ui.painter().rect_filled(rect, 2.0, group.color);
            ui.label(
                RichText::new(group.label())
                    .small()
                    .strong()
                    .color(StudioTheme::TEXT),
            )
        })
        .response;
    header.context_menu(|ui| {
        show_group_menu(ui, workspace, &group);
    });
    if !collapsed {
        for tab in workspace.group_tabs(group_id) {
            if !workspace
                .tabs
                .get(&tab)
                .is_some_and(|metadata| metadata.pinned)
            {
                show_tab_row(ui, workspace, tab, response);
            }
        }
    }
}

fn show_group_menu(ui: &mut Ui, workspace: &mut WorkspaceState, group: &TabGroup) {
    let rename_id = ui.make_persistent_id(("rail-group-rename", group.id));
    let mut buffer = ui
        .data(|data| data.get_temp::<String>(rename_id))
        .unwrap_or_else(|| group.title.clone());
    ui.label("Group name");
    let edit = ui.text_edit_singleline(&mut buffer);
    ui.data_mut(|data| data.insert_temp(rename_id, buffer.clone()));
    if (edit.lost_focus() && ui.input(|input| input.key_pressed(eframe::egui::Key::Enter)))
        || ui.button("Apply").clicked()
    {
        workspace.rename_group(group.id, buffer);
    }
    ui.menu_button("Color", |ui| {
        for color in TabGroup::COLORS {
            let (rect, response) = ui.allocate_exact_size(Vec2::new(18.0, 18.0), Sense::click());
            ui.painter().rect_filled(rect, 3.0, color);
            if response.clicked() {
                workspace.recolor_group(group.id, color);
                ui.close();
            }
        }
    });
    if ui
        .button(if group.collapsed {
            "Expand group"
        } else {
            "Collapse group"
        })
        .clicked()
    {
        workspace.toggle_group_collapsed(group.id);
        ui.close();
    }
    if ui.button("Disband group").clicked() {
        workspace.disband_group(group.id);
        ui.close();
    }
}

fn show_tab_row(
    ui: &mut Ui,
    workspace: &mut WorkspaceState,
    tab: TabId,
    response: &mut TabRailResponse,
) {
    let Some(metadata) = workspace.tab(tab).cloned() else {
        return;
    };
    let active = workspace.active_tab() == Some(tab);
    let color = metadata
        .group_id
        .and_then(|group| workspace.groups.get(&group))
        .map(|group| group.color);
    let row = ui
        .horizontal(|ui| {
            if let Some(color) = color {
                let (rect, _) = ui.allocate_exact_size(Vec2::new(3.0, 16.0), Sense::hover());
                ui.painter().rect_filled(rect, 1.0, color);
            }
            if metadata.pinned {
                inline_icon(ui, Icon::Pin, 12.0, StudioTheme::ACCENT);
            } else {
                inline_icon(
                    ui,
                    metadata.page.icon(),
                    13.0,
                    if active {
                        StudioTheme::ACCENT
                    } else {
                        StudioTheme::MUTED
                    },
                );
            }
            let text = RichText::new(&metadata.title).color(if active {
                StudioTheme::TEXT
            } else {
                StudioTheme::MUTED
            });
            if ui.selectable_label(active, text).clicked() {
                response.activate = Some(tab);
            }
            ui.with_layout(
                eframe::egui::Layout::right_to_left(eframe::egui::Align::Center),
                |ui| {
                    if metadata.closeable
                        && icon_button(
                            ui,
                            Icon::Close,
                            18.0,
                            10.0,
                            StudioTheme::MUTED,
                            false,
                            "Close tab",
                        )
                        .clicked()
                    {
                        workspace.close_tab(tab);
                    }
                },
            );
        })
        .response;
    row.context_menu(|ui| {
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
        let groups = workspace.groups.keys().copied().collect::<Vec<_>>();
        if !groups.is_empty() {
            ui.menu_button("Move to group", |ui| {
                for group in groups {
                    let Some(label) = workspace
                        .groups
                        .get(&group)
                        .map(|metadata| metadata.label().to_owned())
                    else {
                        continue;
                    };
                    if ui.button(label).clicked() {
                        workspace.assign_group(tab, Some(group));
                        ui.close();
                    }
                }
            });
        }
    });
}

fn new_tab_button(ui: &mut Ui, workspace: &mut WorkspaceState, compact: bool) {
    if compact {
        icon_menu_button(
            ui,
            Icon::Plus,
            28.0,
            14.0,
            StudioTheme::MUTED,
            "Open a new tab",
            |ui| {
                for page in PageKind::ALL {
                    if ui.button(page.label()).clicked() {
                        workspace.open_tab_in_active(page, page.label());
                        ui.close();
                    }
                }
            },
        );
    } else {
        ui.menu_button(RichText::new("+ New Tab").color(StudioTheme::MUTED), |ui| {
            for page in PageKind::ALL {
                if ui.button(page.label()).clicked() {
                    workspace.open_tab_in_active(page, page.label());
                    ui.close();
                }
            }
        });
    }
    if !compact
        && ui
            .button(RichText::new("+ Group").small().color(StudioTheme::MUTED))
            .clicked()
    {
        let group = workspace.create_group();
        if let Some(tab) = workspace.active_tab() {
            workspace.assign_group(tab, Some(group));
        }
    }
}
