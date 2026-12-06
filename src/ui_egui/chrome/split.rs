//! Divider geometry and crossing-junction dragging for split panes.

use super::ids::SplitSide;
use super::layout::SplitPath;
use eframe::egui::Color32;
use eframe::egui::CursorIcon;
use eframe::egui::PointerButton;
use eframe::egui::Pos2;
use eframe::egui::Rect;
use eframe::egui::Sense;
use eframe::egui::Ui;
use eframe::egui::Vec2;

/// Width of the draggable gap between two panes.
pub const DIVIDER_WIDTH: f32 = 6.0;

/// Orientation of a split: horizontal places children side by side.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SplitAxis {
    /// Children are placed left and right; the divider is vertical.
    Horizontal,
    /// Children are placed top and bottom; the divider is horizontal.
    Vertical,
}

impl SplitAxis {
    /// Axis produced by dropping a tab on `side`.
    #[must_use]
    pub const fn from_side(side: SplitSide) -> Self {
        if side.is_horizontal() {
            Self::Horizontal
        } else {
            Self::Vertical
        }
    }

    /// Cursor shown while dragging this divider.
    #[must_use]
    pub const fn cursor(self) -> CursorIcon {
        match self {
            Self::Horizontal => CursorIcon::ResizeHorizontal,
            Self::Vertical => CursorIcon::ResizeVertical,
        }
    }

    /// Cursor shown at a crossing of both axes.
    #[must_use]
    pub const fn junction_cursor() -> CursorIcon {
        CursorIcon::ResizeNwSe
    }
}

/// Geometry of a single adjustable divider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitGeometry {
    axis: SplitAxis,
    ratio: f32,
}

impl SplitGeometry {
    /// Smallest fraction of the bounds a child may shrink to.
    pub const MIN_RATIO: f32 = 0.15;
    /// Largest fraction of the bounds a child may grow to.
    pub const MAX_RATIO: f32 = 0.85;

    /// Construct geometry for an axis and child ratio.
    #[must_use]
    pub const fn new(axis: SplitAxis, ratio: f32) -> Self {
        Self { axis, ratio }
    }

    /// Current first-child fraction.
    #[must_use]
    pub const fn ratio(self) -> f32 {
        self.ratio
    }

    /// Update the first-child fraction, clamped to keep both children usable.
    pub fn set_ratio(&mut self, ratio: f32) {
        self.ratio = ratio.clamp(Self::MIN_RATIO, Self::MAX_RATIO);
    }

    /// Convert a pointer position inside `bounds` into a clamped ratio.
    #[must_use]
    pub fn ratio_at(self, bounds: Rect, pointer: Pos2) -> f32 {
        let (offset, size) = match self.axis {
            SplitAxis::Horizontal => (pointer.x - bounds.left(), bounds.width()),
            SplitAxis::Vertical => (pointer.y - bounds.top(), bounds.height()),
        };
        if size <= DIVIDER_WIDTH {
            return self.ratio;
        }
        ((offset - DIVIDER_WIDTH * 0.5) / (size - DIVIDER_WIDTH))
            .clamp(Self::MIN_RATIO, Self::MAX_RATIO)
    }

    /// Split `bounds` into first child, divider, and second child rectangles.
    #[must_use]
    pub fn layout(self, bounds: Rect) -> (Rect, Rect, Rect) {
        let mut first = bounds;
        let mut divider = bounds;
        let mut second = bounds;
        match self.axis {
            SplitAxis::Horizontal => {
                let gap = DIVIDER_WIDTH.min(bounds.width());
                let x = bounds.left() + (bounds.width() - gap) * self.ratio;
                first.set_right(x);
                divider.set_left(x);
                divider.set_right(x + gap);
                second.set_left(x + gap);
            }
            SplitAxis::Vertical => {
                let gap = DIVIDER_WIDTH.min(bounds.height());
                let y = bounds.top() + (bounds.height() - gap) * self.ratio;
                first.set_bottom(y);
                divider.set_top(y);
                divider.set_bottom(y + gap);
                second.set_top(y + gap);
            }
        }
        (first, divider, second)
    }
}

/// A divider registered while walking the split tree.
#[derive(Clone, Debug)]
pub struct SplitHandle {
    /// Branch choices from the root to this split.
    pub path: SplitPath,
    /// Bounds the split divides.
    pub bounds: Rect,
    /// The divider rectangle itself.
    pub rect: Rect,
    pub axis: SplitAxis,
}

impl SplitHandle {
    /// Shared crossing point with an orthogonal handle, if they intersect.
    #[must_use]
    pub fn junction(&self, other: &Self) -> Option<Pos2> {
        if self.axis == other.axis || !self.rect.intersects(other.rect) {
            return None;
        }
        let (vertical, horizontal) = if self.axis == SplitAxis::Horizontal {
            (self, other)
        } else {
            (other, self)
        };
        Some(Pos2::new(
            vertical.rect.center().x,
            horizontal.rect.center().y,
        ))
    }
}

/// Render draggable dividers and crossing junctions.
///
/// `resize` receives the split path, the split bounds, and the desired pointer
/// position. Crossing grips capture both intersecting dividers so a diagonal
/// drag resizes four panes at once.
pub fn show_split_handles(
    ui: &mut Ui,
    handles: &[SplitHandle],
    accent: Color32,
    mut resize: impl FnMut(&SplitPath, Rect, Pos2),
) {
    for handle in handles {
        let id = ui.make_persistent_id(("studio-split", &handle.path));
        let response = ui
            .interact(handle.rect, id, Sense::drag())
            .on_hover_and_drag_cursor(handle.axis.cursor());
        if response.hovered() || response.dragged() {
            ui.painter()
                .rect_filled(handle.rect, 0.0, accent.gamma_multiply(0.6));
        }
        if (response.dragged_by(PointerButton::Primary)
            || response.drag_stopped_by(PointerButton::Primary))
            && let Some(pointer) = ui.input(|input| input.pointer.interact_pos())
        {
            resize(&handle.path, handle.bounds, pointer);
            ui.ctx().request_repaint();
        }
    }
    show_junctions(ui, handles, accent, &mut resize);
}

fn show_junctions(
    ui: &mut Ui,
    handles: &[SplitHandle],
    accent: Color32,
    resize: &mut impl FnMut(&SplitPath, Rect, Pos2),
) {
    for (index, parent) in handles.iter().enumerate() {
        for child in &handles[index + 1..] {
            let Some(center) = parent.junction(child) else {
                continue;
            };
            let grip = Rect::from_center_size(center, Vec2::splat(16.0)).intersect(parent.rect);
            let id = ui.make_persistent_id(("studio-junction", &parent.path, &child.path));
            let response = ui
                .interact(grip, id, Sense::drag())
                .on_hover_and_drag_cursor(SplitAxis::junction_cursor());
            if response.hovered() || response.dragged() {
                ui.painter().rect_filled(grip, 2.0, accent);
            }
            let drag_id = id.with("members");
            if response.drag_started_by(PointerButton::Primary)
                && let Some(origin) = ui.input(|input| input.pointer.press_origin())
            {
                // Capture membership and starting offsets for the whole gesture.
                let members = std::iter::once(parent)
                    .chain(handles.iter().filter(|handle| {
                        parent
                            .junction(handle)
                            .is_some_and(|point| point.distance(center) <= 0.5)
                    }))
                    .map(|handle| {
                        (
                            handle.path.clone(),
                            handle.bounds,
                            handle.rect.center() - origin,
                        )
                    })
                    .collect::<Vec<(SplitPath, Rect, Vec2)>>();
                ui.data_mut(|data| data.insert_temp(drag_id, members));
            }
            if (response.dragged_by(PointerButton::Primary)
                || response.drag_stopped_by(PointerButton::Primary))
                && let Some(pointer) = ui.input(|input| input.pointer.interact_pos())
                && let Some(members) =
                    ui.data(|data| data.get_temp::<Vec<(SplitPath, Rect, Vec2)>>(drag_id))
            {
                for (path, bounds, offset) in members {
                    resize(&path, bounds, pointer + offset);
                }
                ui.ctx().request_repaint();
            }
            if response.drag_stopped() {
                ui.data_mut(|data| data.remove::<Vec<(SplitPath, Rect, Vec2)>>(drag_id));
            }
        }
    }
}

/// Map a pointer position to the nearest pane edge.
#[must_use]
pub fn nearest_side(rect: Rect, pointer: Pos2) -> SplitSide {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return SplitSide::Right;
    }
    let x = ((pointer.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
    let y = ((pointer.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
    [
        (1.0 - x, SplitSide::Right),
        (x, SplitSide::Left),
        (y, SplitSide::Top),
        (1.0 - y, SplitSide::Bottom),
    ]
    .into_iter()
    .min_by(|left, right| left.0.total_cmp(&right.0))
    .map_or(SplitSide::Right, |(_, side)| side)
}

/// Whether `pointer` sits inside the edge band of `rect` that starts a split.
#[must_use]
pub fn pointer_in_split_zone(rect: Rect, pointer: Pos2) -> bool {
    const EDGE: f32 = 0.28;
    if !rect.contains(pointer) || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return false;
    }
    let x = (pointer.x - rect.left()) / rect.width();
    let y = (pointer.y - rect.top()) / rect.height();
    x < EDGE || x > 1.0 - EDGE || y < EDGE || y > 1.0 - EDGE
}

/// Rectangle preview for dropping on `side` of `rect`.
#[must_use]
pub fn drop_preview(rect: Rect, side: SplitSide) -> Rect {
    match side {
        SplitSide::Left => Rect::from_min_max(rect.min, Pos2::new(rect.center().x, rect.max.y)),
        SplitSide::Right => Rect::from_min_max(Pos2::new(rect.center().x, rect.min.y), rect.max),
        SplitSide::Top => Rect::from_min_max(rect.min, Pos2::new(rect.max.x, rect.center().y)),
        SplitSide::Bottom => Rect::from_min_max(Pos2::new(rect.min.x, rect.center().y), rect.max),
    }
}

/// Paint a translucent drop target, returning the painted rectangle.
#[must_use]
pub fn paint_drop_preview(ui: &Ui, rect: Rect, side: SplitSide, accent: Color32) -> Rect {
    let preview = drop_preview(rect, side);
    let painter = ui.painter();
    painter.rect_filled(preview, 4.0, accent.gamma_multiply(0.28));
    painter.rect_stroke(
        preview,
        4.0,
        eframe::egui::Stroke::new(2.0, accent),
        eframe::egui::StrokeKind::Inside,
    );
    preview
}

/// Label used by drop previews and context menus.
#[must_use]
pub fn split_label(side: SplitSide) -> &'static str {
    match side {
        SplitSide::Left => "Split Left",
        SplitSide::Right => "Split Right",
        SplitSide::Top => "Split Up",
        SplitSide::Bottom => "Split Down",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_splits_and_clamps() {
        let bounds = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(800.0, 400.0));
        let geometry = SplitGeometry::new(SplitAxis::Horizontal, 0.5);
        let (first, divider, second) = geometry.layout(bounds);
        assert_eq!(first.left(), bounds.left());
        assert_eq!(first.right(), divider.left());
        assert_eq!(second.left(), divider.right());
        assert_eq!(second.right(), bounds.right());
        assert!((divider.width() - DIVIDER_WIDTH).abs() < f32::EPSILON);
    }

    #[test]
    fn nearest_side_prefers_the_closest_relative_edge() {
        let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 200.0));
        assert_eq!(nearest_side(bounds, Pos2::new(1.0, 100.0)), SplitSide::Left);
        assert_eq!(
            nearest_side(bounds, Pos2::new(399.0, 100.0)),
            SplitSide::Right
        );
        assert_eq!(nearest_side(bounds, Pos2::new(200.0, 1.0)), SplitSide::Top);
        assert_eq!(
            nearest_side(bounds, Pos2::new(200.0, 199.0)),
            SplitSide::Bottom
        );
        assert!(pointer_in_split_zone(bounds, Pos2::new(5.0, 100.0)));
        assert!(!pointer_in_split_zone(bounds, bounds.center()));
    }

    #[test]
    fn drop_preview_covers_the_requested_half() {
        let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 80.0));
        let left = drop_preview(bounds, SplitSide::Left);
        assert_eq!(left.width(), 50.0);
        assert_eq!(left.height(), 80.0);
        let bottom = drop_preview(bounds, SplitSide::Bottom);
        assert_eq!(bottom.height(), 40.0);
        assert_eq!(bottom.width(), 100.0);
    }
}
