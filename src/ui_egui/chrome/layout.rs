//! Binary split tree and layout-rectangle calculation for studio panes.

use super::ids::PaneId;
use super::ids::SplitSide;
use super::split::SplitAxis;
use super::split::SplitGeometry;
use super::split::SplitHandle;
use eframe::egui::Pos2;
use eframe::egui::Rect;

/// Branch choices from the root split to a nested split.
pub type SplitPath = Vec<bool>;

/// A workspace is a pane or two workspaces separated by a draggable divider.
#[derive(Clone, Debug, PartialEq)]
pub enum PaneNode {
    Leaf(PaneId),
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<Self>,
        second: Box<Self>,
    },
}

impl PaneNode {
    /// A layout containing one pane.
    #[must_use]
    pub const fn leaf(id: PaneId) -> Self {
        Self::Leaf(id)
    }

    /// Collect every pane in visual order.
    pub fn pane_ids(&self, out: &mut Vec<PaneId>) {
        match self {
            Self::Leaf(id) => out.push(*id),
            Self::Split { first, second, .. } => {
                first.pane_ids(out);
                second.pane_ids(out);
            }
        }
    }

    /// Whether the layout contains `pane`.
    #[must_use]
    pub fn contains(&self, pane: PaneId) -> bool {
        match self {
            Self::Leaf(id) => *id == pane,
            Self::Split { first, second, .. } => first.contains(pane) || second.contains(pane),
        }
    }

    /// First pane in visual order.
    #[must_use]
    pub fn first_leaf(&self) -> Option<PaneId> {
        match self {
            Self::Leaf(id) => Some(*id),
            Self::Split { first, .. } => first.first_leaf(),
        }
    }

    /// Replace `target` with a split that places `new` on `side`.
    pub fn split(&mut self, target: PaneId, new: PaneId, side: SplitSide) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                let existing = Self::Leaf(target);
                let created = Self::Leaf(new);
                let (first, second) = match side {
                    SplitSide::Left | SplitSide::Top => (created, existing),
                    SplitSide::Right | SplitSide::Bottom => (existing, created),
                };
                *self = Self::Split {
                    axis: SplitAxis::from_side(side),
                    ratio: 0.5,
                    first: Box::new(first),
                    second: Box::new(second),
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split { first, second, .. } => {
                first.split(target, new, side) || second.split(target, new, side)
            }
        }
    }

    /// Remove `pane`, collapsing its parent into the surviving sibling.
    ///
    /// Returns `None` when the tree contained only that pane.
    #[must_use]
    pub fn without(self, pane: PaneId) -> Option<Self> {
        match self {
            Self::Leaf(id) => (id != pane).then_some(Self::Leaf(id)),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => match (first.without(pane), second.without(pane)) {
                (Some(first), Some(second)) => Some(Self::Split {
                    axis,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (Some(survivor), None) | (None, Some(survivor)) => Some(survivor),
                (None, None) => None,
            },
        }
    }

    /// Pane rectangles for a workspace occupying `bounds`.
    pub fn pane_rects(&self, bounds: Rect, out: &mut Vec<(PaneId, Rect)>) {
        match self {
            Self::Leaf(id) => out.push((*id, bounds)),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let (first_bounds, _, second_bounds) =
                    SplitGeometry::new(*axis, *ratio).layout(bounds);
                first.pane_rects(first_bounds, out);
                second.pane_rects(second_bounds, out);
            }
        }
    }

    /// Divider handles for a workspace occupying `bounds`.
    pub fn split_handles(&self, bounds: Rect, out: &mut Vec<SplitHandle>) {
        self.collect_handles(bounds, &mut SplitPath::new(), out);
    }

    fn collect_handles(&self, bounds: Rect, path: &mut SplitPath, out: &mut Vec<SplitHandle>) {
        if let Self::Split {
            axis,
            ratio,
            first,
            second,
        } = self
            && bounds.is_positive()
        {
            let (first_bounds, divider, second_bounds) =
                SplitGeometry::new(*axis, *ratio).layout(bounds);
            out.push(SplitHandle {
                path: path.clone(),
                bounds,
                rect: divider,
                axis: *axis,
            });
            path.push(false);
            first.collect_handles(first_bounds, path, out);
            path.pop();
            path.push(true);
            second.collect_handles(second_bounds, path, out);
            path.pop();
        }
    }

    /// Resize the split at `path` so its divider follows `pointer`.
    pub fn resize(&mut self, path: &[bool], bounds: Rect, pointer: Pos2) -> bool {
        let Self::Split {
            axis,
            ratio,
            first,
            second,
        } = self
        else {
            return false;
        };
        let geometry = SplitGeometry::new(*axis, *ratio);
        match path.split_first() {
            None => {
                *ratio = geometry.ratio_at(bounds, pointer);
                true
            }
            Some((go_second, rest)) => {
                let (first_bounds, _, second_bounds) = geometry.layout(bounds);
                if *go_second {
                    second.resize(rest, second_bounds, pointer)
                } else {
                    first.resize(rest, first_bounds, pointer)
                }
            }
        }
    }

    /// Ratio of the split at `path`, for tests and persistence.
    #[must_use]
    pub fn ratio_at(&self, path: &[bool]) -> Option<f32> {
        match self {
            Self::Leaf(_) => None,
            Self::Split {
                ratio,
                first,
                second,
                ..
            } => match path.split_first() {
                None => Some(*ratio),
                Some((go_second, rest)) => {
                    if *go_second {
                        second.ratio_at(rest)
                    } else {
                        first.ratio_at(rest)
                    }
                }
            },
        }
    }

    /// Set the split ratio at `path`, clamped to keep both children usable.
    pub fn set_ratio(&mut self, path: &[bool], ratio: f32) -> bool {
        match self {
            Self::Leaf(_) => false,
            Self::Split {
                ratio: current,
                first,
                second,
                ..
            } => match path.split_first() {
                None => {
                    *current = ratio.clamp(SplitGeometry::MIN_RATIO, SplitGeometry::MAX_RATIO);
                    true
                }
                Some((go_second, rest)) => {
                    if *go_second {
                        second.set_ratio(rest, ratio)
                    } else {
                        first.set_ratio(rest, ratio)
                    }
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Vec2;

    fn bounds() -> Rect {
        Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 600.0))
    }

    #[test]
    fn split_places_new_pane_on_the_requested_side() {
        let mut layout = PaneNode::leaf(PaneId(0));
        assert!(layout.split(PaneId(0), PaneId(1), SplitSide::Right));
        let mut panes = Vec::new();
        layout.pane_ids(&mut panes);
        assert_eq!(panes, [PaneId(0), PaneId(1)]);

        let mut left = PaneNode::leaf(PaneId(0));
        assert!(left.split(PaneId(0), PaneId(2), SplitSide::Left));
        let mut panes = Vec::new();
        left.pane_ids(&mut panes);
        assert_eq!(panes, [PaneId(2), PaneId(0)]);
    }

    #[test]
    fn four_way_layout_produces_quadrants_and_crossing_handles() {
        let mut layout = PaneNode::leaf(PaneId(0));
        assert!(layout.split(PaneId(0), PaneId(1), SplitSide::Right));
        assert!(layout.split(PaneId(0), PaneId(2), SplitSide::Bottom));
        assert!(layout.split(PaneId(1), PaneId(3), SplitSide::Bottom));

        let mut rects = Vec::new();
        layout.pane_rects(bounds(), &mut rects);
        assert_eq!(rects.len(), 4);
        let by_id = |id: u64| {
            rects
                .iter()
                .find(|(pane, _)| pane.0 == id)
                .map(|(_, rect)| *rect)
                .unwrap()
        };
        assert!(by_id(0).left() < by_id(1).left());
        assert!(by_id(0).top() < by_id(2).top());
        assert!(by_id(1).top() < by_id(3).top());

        let mut handles = Vec::new();
        layout.split_handles(bounds(), &mut handles);
        assert_eq!(handles.len(), 3);
        let crossings = handles
            .iter()
            .enumerate()
            .flat_map(|(index, parent)| {
                handles[index + 1..]
                    .iter()
                    .filter_map(move |child| parent.junction(child))
            })
            .count();
        assert_eq!(crossings, 2);
    }

    #[test]
    fn crossing_drag_resizes_both_axes() {
        let mut layout = PaneNode::leaf(PaneId(0));
        assert!(layout.split(PaneId(0), PaneId(1), SplitSide::Right));
        assert!(layout.split(PaneId(0), PaneId(2), SplitSide::Bottom));
        assert!(layout.split(PaneId(1), PaneId(3), SplitSide::Bottom));

        // [false] is the left vertical divider, [] the outer horizontal one.
        assert!(layout.resize(&[false], bounds(), Pos2::new(300.0, 200.0)));
        assert!(layout.resize(&[], bounds(), Pos2::new(300.0, 300.0)));
        let vertical = layout.ratio_at(&[false]).unwrap();
        let horizontal = layout.ratio_at(&[]).unwrap();
        assert!(vertical < 0.5);
        assert!(horizontal < 0.5);
    }

    #[test]
    fn removing_a_pane_collapses_its_parent() {
        let mut layout = PaneNode::leaf(PaneId(0));
        assert!(layout.split(PaneId(0), PaneId(1), SplitSide::Right));
        assert!(layout.split(PaneId(1), PaneId(2), SplitSide::Bottom));
        let collapsed = layout.without(PaneId(2)).unwrap();
        let mut panes = Vec::new();
        collapsed.pane_ids(&mut panes);
        assert_eq!(panes, [PaneId(0), PaneId(1)]);
    }
}
