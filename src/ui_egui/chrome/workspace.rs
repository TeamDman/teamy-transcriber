//! Workspace state: tabs, panes, groups, and layout actions.

use super::ids::PaneId;
use super::ids::SplitSide;
use super::ids::TabGroupId;
use super::ids::TabId;
use super::layout::PaneNode;
use super::layout::SplitPath;
use super::split::SplitHandle;
use super::tab::PageKind;
use super::tab::StudioTab;
use super::tab::TabGroup;
use eframe::egui::Color32;
use eframe::egui::Pos2;
use eframe::egui::Rect;
use std::collections::BTreeMap;

/// Tabs hosted by one pane, with its own active selection.
#[derive(Clone, Debug)]
pub struct PaneState {
    pub id: PaneId,
    pub tabs: Vec<TabId>,
    pub active: Option<TabId>,
}

impl PaneState {
    /// An empty pane.
    #[must_use]
    pub const fn new(id: PaneId) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            active: None,
        }
    }

    /// Currently selected tab.
    #[must_use]
    pub fn active_tab(&self) -> Option<TabId> {
        self.active.filter(|tab| self.tabs.contains(tab))
    }

    /// Remove a tab and keep the selection valid.
    fn remove(&mut self, tab: TabId) -> bool {
        let Some(index) = self.tabs.iter().position(|candidate| *candidate == tab) else {
            return false;
        };
        self.tabs.remove(index);
        if self.active == Some(tab) {
            self.active = self
                .tabs
                .get(index.min(self.tabs.len().saturating_sub(1)))
                .copied();
        }
        true
    }
}

/// Everything the studio chrome needs to know about open work.
#[derive(Clone, Debug)]
pub struct WorkspaceState {
    pub tabs: BTreeMap<TabId, StudioTab>,
    pub panes: BTreeMap<PaneId, PaneState>,
    pub groups: BTreeMap<TabGroupId, TabGroup>,
    pub layout: PaneNode,
    pub active_pane: PaneId,
    pub rail_collapsed: bool,
    next_tab: u64,
    next_pane: u64,
    next_group: u64,
}

impl Default for WorkspaceState {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceState {
    /// Workspace with one empty pane.
    #[must_use]
    pub fn new() -> Self {
        let pane = PaneId::new(0);
        let mut panes = BTreeMap::new();
        panes.insert(pane, PaneState::new(pane));
        Self {
            tabs: BTreeMap::new(),
            panes,
            groups: BTreeMap::new(),
            layout: PaneNode::leaf(pane),
            active_pane: pane,
            rail_collapsed: false,
            next_tab: 0,
            next_pane: 1,
            next_group: 0,
        }
    }

    fn allocate_tab(&mut self) -> TabId {
        let id = TabId::new(self.next_tab);
        self.next_tab = self.next_tab.saturating_add(1);
        id
    }

    fn allocate_pane(&mut self) -> PaneId {
        let id = PaneId::new(self.next_pane);
        self.next_pane = self.next_pane.saturating_add(1);
        id
    }

    fn allocate_group(&mut self) -> TabGroupId {
        let id = TabGroupId::new(self.next_group);
        self.next_group = self.next_group.saturating_add(1);
        id
    }

    /// Open a new tab in `pane` and activate it.
    pub fn open_tab(
        &mut self,
        kind: PageKind,
        title: impl Into<String>,
        target: PaneId,
    ) -> Option<TabId> {
        if !self.panes.contains_key(&target) {
            return None;
        }
        let id = self.allocate_tab();
        self.tabs.insert(id, StudioTab::new(id, title, kind));
        let pane_state = self.panes.get_mut(&target)?;
        pane_state.tabs.push(id);
        pane_state.active = Some(id);
        self.active_pane = target;
        Some(id)
    }

    /// Open a new tab in the active pane.
    pub fn open_tab_in_active(
        &mut self,
        page: PageKind,
        title: impl Into<String>,
    ) -> Option<TabId> {
        self.open_tab(page, title, self.active_pane)
    }

    /// Tab metadata.
    #[must_use]
    pub fn tab(&self, tab: TabId) -> Option<&StudioTab> {
        self.tabs.get(&tab)
    }

    /// Mutable tab metadata.
    pub fn tab_mut(&mut self, tab: TabId) -> Option<&mut StudioTab> {
        self.tabs.get_mut(&tab)
    }

    /// Pane containing `tab`.
    #[must_use]
    pub fn pane_containing(&self, tab: TabId) -> Option<PaneId> {
        self.panes
            .iter()
            .find(|(_, pane)| pane.tabs.contains(&tab))
            .map(|(id, _)| *id)
    }

    /// Currently selected tab of the active pane.
    #[must_use]
    pub fn active_tab(&self) -> Option<TabId> {
        self.panes.get(&self.active_pane)?.active_tab()
    }

    /// Select a tab, focusing its pane.
    pub fn activate_tab(&mut self, tab: TabId) -> bool {
        let Some(pane_id) = self.pane_containing(tab) else {
            return false;
        };
        if let Some(pane) = self.panes.get_mut(&pane_id) {
            pane.active = Some(tab);
        }
        self.active_pane = pane_id;
        true
    }

    /// Select the active pane.
    pub fn activate_pane(&mut self, pane: PaneId) -> bool {
        if self.panes.contains_key(&pane) {
            self.active_pane = pane;
            true
        } else {
            false
        }
    }

    /// Close a tab, closing an emptied pane when another pane remains.
    pub fn close_tab(&mut self, tab: TabId) -> bool {
        let Some(pane_id) = self.pane_containing(tab) else {
            return false;
        };
        let emptied = self.panes.get_mut(&pane_id).is_some_and(|pane| {
            pane.remove(tab);
            pane.tabs.is_empty()
        });
        self.tabs.remove(&tab);
        if emptied {
            self.close_pane(pane_id);
        }
        true
    }

    /// Close the active tab.
    pub fn close_active_tab(&mut self) -> bool {
        self.active_tab().is_some_and(|tab| self.close_tab(tab))
    }

    /// Pin or unpin a tab.
    pub fn set_pinned(&mut self, tab: TabId, pinned: bool) -> bool {
        self.tab_mut(tab).is_some_and(|metadata| {
            metadata.pinned = pinned;
            true
        })
    }

    /// Toggle a tab's pinned state.
    pub fn toggle_pinned(&mut self, tab: TabId) -> bool {
        let Some(metadata) = self.tabs.get(&tab) else {
            return false;
        };
        let pinned = !metadata.pinned;
        self.set_pinned(tab, pinned)
    }

    /// Move a tab within or between pane tab strips.
    pub fn move_tab(&mut self, tab: TabId, target: PaneId, index: usize) -> bool {
        let Some(source) = self.pane_containing(tab) else {
            return false;
        };
        if !self.panes.contains_key(&target) {
            return false;
        }
        if source == target {
            let Some(pane) = self.panes.get_mut(&target) else {
                return false;
            };
            let Some(current) = pane.tabs.iter().position(|candidate| *candidate == tab) else {
                return false;
            };
            pane.tabs.remove(current);
            let index = index.min(pane.tabs.len());
            pane.tabs.insert(index, tab);
            pane.active = Some(tab);
            self.active_pane = target;
            return true;
        }
        let source_empty = self.panes.get_mut(&source).is_some_and(|pane| {
            pane.remove(tab);
            pane.tabs.is_empty()
        });
        let Some(pane) = self.panes.get_mut(&target) else {
            return false;
        };
        let index = index.min(pane.tabs.len());
        pane.tabs.insert(index, tab);
        pane.active = Some(tab);
        if source_empty && self.panes.len() > 1 {
            self.close_pane(source);
        }
        self.active_pane = target;
        true
    }

    /// Split `target` and move `tab` into the new pane.
    pub fn drag_tab_to_split(
        &mut self,
        tab: TabId,
        target: PaneId,
        side: SplitSide,
    ) -> Option<PaneId> {
        if !self.tabs.contains_key(&tab) || !self.layout.contains(target) {
            return None;
        }
        let source = self.pane_containing(tab)?;
        let new_pane = self.allocate_pane();
        if !self.layout.split(target, new_pane, side) {
            return None;
        }
        self.panes.insert(new_pane, PaneState::new(new_pane));
        if let Some(pane) = self.panes.get_mut(&source) {
            pane.remove(tab);
        }
        let pane = self.panes.get_mut(&new_pane)?;
        pane.tabs.push(tab);
        pane.active = Some(tab);
        self.active_pane = new_pane;
        Some(new_pane)
    }

    /// Split a pane without moving any tab.
    pub fn split_pane(&mut self, target: PaneId, side: SplitSide) -> Option<PaneId> {
        if !self.layout.contains(target) {
            return None;
        }
        let new_pane = self.allocate_pane();
        if !self.layout.split(target, new_pane, side) {
            return None;
        }
        self.panes.insert(new_pane, PaneState::new(new_pane));
        self.active_pane = new_pane;
        Some(new_pane)
    }

    /// Close a pane and every tab it hosts.
    pub fn close_pane(&mut self, pane: PaneId) -> bool {
        if !self.panes.contains_key(&pane) {
            return false;
        }
        if self.panes.len() == 1 {
            let tabs = self
                .panes
                .get_mut(&pane)
                .map_or_else(Vec::new, |state| std::mem::take(&mut state.tabs));
            for tab in tabs {
                self.tabs.remove(&tab);
            }
            if let Some(state) = self.panes.get_mut(&pane) {
                state.active = None;
            }
            return true;
        }
        let Some(removed) = self.panes.remove(&pane) else {
            return false;
        };
        for tab in removed.tabs {
            self.tabs.remove(&tab);
        }
        let fallback = self
            .panes
            .keys()
            .next()
            .copied()
            .unwrap_or_else(|| PaneId::new(0));
        self.layout = self
            .layout
            .clone()
            .without(pane)
            .unwrap_or_else(|| PaneNode::leaf(fallback));
        if self.active_pane == pane {
            self.active_pane = self.layout.first_leaf().unwrap_or(fallback);
        }
        true
    }

    /// Join a pane with its nearest neighbor, measured on the split layout.
    pub fn join_pane(&mut self, pane: PaneId) -> Option<PaneId> {
        let bounds = Rect::from_min_size(Pos2::ZERO, eframe::egui::vec2(1000.0, 1000.0));
        let rects = self.pane_rects(bounds);
        let source = rects
            .iter()
            .find(|(candidate, _)| *candidate == pane)
            .map(|(_, rect)| *rect)?;
        let neighbor = rects
            .iter()
            .filter(|(candidate, _)| *candidate != pane)
            .min_by(|(_, left), (_, right)| {
                left.center()
                    .distance(source.center())
                    .total_cmp(&right.center().distance(source.center()))
            })
            .map(|(candidate, _)| *candidate)?;
        let moved = self.panes.get_mut(&pane).map(|state| {
            let active = state.active;
            (std::mem::take(&mut state.tabs), active)
        })?;
        let target = self.panes.get_mut(&neighbor)?;
        target.tabs.extend(moved.0);
        if let Some(active) = moved.1 {
            target.active = Some(active);
        }
        self.close_pane(pane);
        self.active_pane = neighbor;
        Some(neighbor)
    }

    /// Create a new tab group.
    pub fn create_group(&mut self) -> TabGroupId {
        let id = self.allocate_group();
        self.groups.insert(id, TabGroup::new(id));
        id
    }

    /// Rename a group.
    pub fn rename_group(&mut self, group: TabGroupId, title: impl Into<String>) -> bool {
        self.groups.get_mut(&group).is_some_and(|metadata| {
            metadata.title = title.into();
            true
        })
    }

    /// Set a group's indicator color.
    pub fn recolor_group(&mut self, group: TabGroupId, color: Color32) -> bool {
        self.groups.get_mut(&group).is_some_and(|metadata| {
            metadata.color = color;
            true
        })
    }

    /// Collapse or expand a group in the rail.
    pub fn set_group_collapsed(&mut self, group: TabGroupId, collapsed: bool) -> bool {
        self.groups.get_mut(&group).is_some_and(|metadata| {
            metadata.collapsed = collapsed;
            true
        })
    }

    /// Toggle a group's collapsed state.
    pub fn toggle_group_collapsed(&mut self, group: TabGroupId) -> bool {
        let Some(metadata) = self.groups.get(&group) else {
            return false;
        };
        let collapsed = !metadata.collapsed;
        self.set_group_collapsed(group, collapsed)
    }

    /// Move a tab into a group.
    pub fn assign_group(&mut self, tab: TabId, group: Option<TabGroupId>) -> bool {
        if group.is_some_and(|id| !self.groups.contains_key(&id)) {
            return false;
        }
        self.tab_mut(tab).is_some_and(|metadata| {
            metadata.group_id = group;
            true
        })
    }

    /// Remove a group, releasing its tabs.
    pub fn disband_group(&mut self, group: TabGroupId) -> bool {
        let Some(removed) = self.groups.remove(&group) else {
            return false;
        };
        for tab in self.tabs.values_mut() {
            if tab.group_id == Some(removed.id) {
                tab.group_id = None;
            }
        }
        true
    }

    /// Remove a tab from its group.
    pub fn ungroup_tab(&mut self, tab: TabId) -> bool {
        self.assign_group(tab, None)
    }

    /// Tabs pinned to the rail.
    #[must_use]
    pub fn pinned_tabs(&self) -> Vec<TabId> {
        self.tabs
            .values()
            .filter(|tab| tab.pinned)
            .map(|tab| tab.id)
            .collect()
    }

    /// Tabs belonging to a group.
    #[must_use]
    pub fn group_tabs(&self, group: TabGroupId) -> Vec<TabId> {
        self.tabs
            .values()
            .filter(|tab| tab.group_id == Some(group))
            .map(|tab| tab.id)
            .collect()
    }

    /// Tabs with no group.
    #[must_use]
    pub fn ungrouped_tabs(&self) -> Vec<TabId> {
        self.tabs
            .values()
            .filter(|tab| tab.group_id.is_none())
            .map(|tab| tab.id)
            .collect()
    }

    /// Cycle the active pane's tabs.
    pub fn cycle_tab(&mut self, forward: bool) -> bool {
        let Some(pane) = self.panes.get(&self.active_pane) else {
            return false;
        };
        if pane.tabs.len() < 2 {
            return false;
        }
        let current = pane
            .active
            .and_then(|active| pane.tabs.iter().position(|tab| *tab == active))
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % pane.tabs.len()
        } else {
            (current + pane.tabs.len() - 1) % pane.tabs.len()
        };
        let tab = pane.tabs[next];
        self.activate_tab(tab)
    }

    /// Activate a zero-based tab index in the active pane.
    pub fn activate_tab_index(&mut self, index: usize) -> bool {
        let Some(tab) = self
            .panes
            .get(&self.active_pane)
            .and_then(|pane| pane.tabs.get(index))
            .copied()
        else {
            return false;
        };
        self.activate_tab(tab)
    }

    /// Resize a split by path.
    pub fn resize_split(&mut self, path: &SplitPath, bounds: Rect, pointer: Pos2) -> bool {
        self.layout.resize(path, bounds, pointer)
    }

    /// Set a split ratio by path.
    pub fn set_split_ratio(&mut self, path: &[bool], ratio: f32) -> bool {
        self.layout.set_ratio(path, ratio)
    }

    /// Divider handles for the current layout.
    #[must_use]
    pub fn split_handles(&self, bounds: Rect) -> Vec<SplitHandle> {
        let mut handles = Vec::new();
        self.layout.split_handles(bounds, &mut handles);
        handles
    }

    /// Pane rectangles for the current layout.
    #[must_use]
    pub fn pane_rects(&self, bounds: Rect) -> Vec<(PaneId, Rect)> {
        let mut rects = Vec::new();
        self.layout.pane_rects(bounds, &mut rects);
        rects
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> WorkspaceState {
        let mut workspace = WorkspaceState::new();
        workspace
            .open_tab(PageKind::Timeline, "Timeline", workspace.active_pane)
            .unwrap();
        workspace
    }

    #[test]
    fn opening_pinning_and_closing_tabs_keeps_selection_valid() {
        let mut workspace = workspace();
        let first = workspace.active_tab().unwrap();
        assert!(workspace.set_pinned(first, true));
        assert_eq!(workspace.pinned_tabs(), [first]);
        let pane = workspace.active_pane;
        let second = workspace.open_tab(PageKind::EventLog, "Log", pane).unwrap();
        assert_eq!(workspace.active_tab(), Some(second));
        assert!(workspace.close_tab(second));
        assert_eq!(workspace.active_tab(), Some(first));
        assert!(workspace.close_tab(first));
        assert_eq!(workspace.active_tab(), None);
        assert!(workspace.panes.contains_key(&pane));
    }

    #[test]
    fn groups_track_members_and_collapse() {
        let mut workspace = workspace();
        let tab = workspace.active_tab().unwrap();
        let group = workspace.create_group();
        assert!(workspace.rename_group(group, "Speakers"));
        assert!(workspace.assign_group(tab, Some(group)));
        assert_eq!(workspace.group_tabs(group), [tab]);
        assert_eq!(workspace.ungrouped_tabs(), Vec::<TabId>::new());
        assert!(workspace.toggle_group_collapsed(group));
        assert!(workspace.groups[&group].collapsed);
        assert!(workspace.ungroup_tab(tab));
        assert_eq!(workspace.group_tabs(group), Vec::<TabId>::new());
    }

    #[test]
    fn disbanding_a_group_releases_its_tabs() {
        let mut workspace = workspace();
        let tab = workspace.active_tab().unwrap();
        let group = workspace.create_group();
        assert!(workspace.assign_group(tab, Some(group)));
        assert!(workspace.disband_group(group));
        assert!(!workspace.groups.contains_key(&group));
        assert_eq!(workspace.tabs[&tab].group_id, None);
    }

    #[test]
    fn drag_reorder_changes_tab_strip_order() {
        let mut workspace = workspace();
        let pane = workspace.active_pane;
        let first = workspace.active_tab().unwrap();
        let second = workspace
            .open_tab(PageKind::Waveforms, "Waveforms", pane)
            .unwrap();
        let third = workspace
            .open_tab(PageKind::Diagnostics, "Diagnostics", pane)
            .unwrap();
        assert_eq!(workspace.panes[&pane].tabs, [first, second, third]);
        assert!(workspace.move_tab(third, pane, 0));
        assert_eq!(workspace.panes[&pane].tabs, [third, first, second]);
        assert_eq!(workspace.active_tab(), Some(third));
    }

    #[test]
    fn dropping_a_tab_on_each_edge_splits_the_target_pane() {
        for side in SplitSide::ALL {
            let mut workspace = workspace();
            let source = workspace.active_tab().unwrap();
            let target = workspace.active_pane;
            let created = workspace
                .drag_tab_to_split(source, target, side)
                .expect("target pane should split");
            assert_eq!(workspace.panes[&created].tabs, [source]);
            assert_eq!(workspace.active_pane, created);
            let mut panes = Vec::new();
            workspace.layout.pane_ids(&mut panes);
            assert_eq!(panes.len(), 2);
            assert!(panes.contains(&created));
        }
    }

    #[test]
    fn joining_a_pane_merges_tabs_and_collapses_layout() {
        let mut workspace = workspace();
        let left = workspace.active_pane;
        let right = workspace.split_pane(left, SplitSide::Right).unwrap();
        let tab = workspace
            .open_tab(PageKind::Recordings, "Recordings", right)
            .unwrap();
        assert_eq!(workspace.panes.len(), 2);
        let joined = workspace.join_pane(right).unwrap();
        assert_eq!(joined, left);
        assert_eq!(workspace.panes.len(), 1);
        assert!(workspace.panes[&left].tabs.contains(&tab));
    }

    #[test]
    fn closing_a_pane_removes_its_tabs_and_keeps_another_active() {
        let mut workspace = workspace();
        let left = workspace.active_pane;
        let right = workspace.split_pane(left, SplitSide::Bottom).unwrap();
        let tab = workspace
            .open_tab(PageKind::EventLog, "Log", right)
            .unwrap();
        assert!(workspace.close_pane(right));
        assert!(!workspace.tabs.contains_key(&tab));
        assert_eq!(workspace.panes.len(), 1);
        assert_eq!(workspace.active_pane, left);
    }

    #[test]
    fn four_way_split_rects_are_resizable_through_the_workspace() {
        let mut workspace = workspace();
        let left = workspace.active_pane;
        let right = workspace.split_pane(left, SplitSide::Right).unwrap();
        workspace.split_pane(left, SplitSide::Bottom).unwrap();
        workspace.split_pane(right, SplitSide::Bottom).unwrap();
        let bounds = Rect::from_min_size(Pos2::ZERO, eframe::egui::Vec2::new(800.0, 500.0));
        assert_eq!(workspace.pane_rects(bounds).len(), 4);
        let handles = workspace.split_handles(bounds);
        assert_eq!(handles.len(), 3);
        let first = handles[0].path.clone();
        assert!(workspace.resize_split(&first, bounds, Pos2::new(250.0, 250.0)));
        assert!(workspace.layout.ratio_at(&first).is_some());
    }

    #[test]
    fn keyboard_tab_navigation_wraps() {
        let mut workspace = workspace();
        let pane = workspace.active_pane;
        let first = workspace.active_tab().unwrap();
        let second = workspace
            .open_tab(PageKind::Waveforms, "Waveforms", pane)
            .unwrap();
        assert!(workspace.cycle_tab(true));
        assert_eq!(workspace.active_tab(), Some(first));
        assert!(workspace.cycle_tab(false));
        assert_eq!(workspace.active_tab(), Some(second));
        assert!(workspace.activate_tab_index(0));
        assert_eq!(workspace.active_tab(), Some(first));
        assert!(!workspace.activate_tab_index(9));
    }
}
