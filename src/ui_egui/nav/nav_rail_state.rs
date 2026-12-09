//! Smooth hover-expansion animation state for the collapsible navigation rail.

use eframe::egui::Rect;
use eframe::egui::vec2;

/// Width reserved in the main layout when the rail is collapsed to icons.
const COLLAPSED_RAIL_WIDTH: f32 = 48.0;
/// Width of the overlaid drawer when expanded to reveal navigation labels.
const EXPANDED_RAIL_WIDTH: f32 = 200.0;
/// Duration in seconds for full rail expansion or collapse.
const ANIMATION_DURATION_SECS: f32 = 0.16;

/// Animation and hover-tracking state for the overlay navigation rail.
#[derive(Clone, Copy, Debug, Default)]
pub struct NavRailState {
    progress: f32,
    targeting_expanded: bool,
}

impl NavRailState {
    /// Fixed width reserved in the layout so content never shifts or jitters.
    pub const COLLAPSED_WIDTH: f32 = COLLAPSED_RAIL_WIDTH;
    /// Full width of the hover-expanded overlay drawer.
    pub const EXPANDED_WIDTH: f32 = EXPANDED_RAIL_WIDTH;

    /// Advance the hover-expand animation by `dt_secs`.
    pub fn step(&mut self, hovering: bool, dt_secs: f32) {
        self.targeting_expanded = hovering;
        let dt = if dt_secs.is_finite() {
            dt_secs.clamp(0.0, 0.05)
        } else {
            0.0
        };
        let delta = dt / ANIMATION_DURATION_SECS;
        if hovering {
            self.progress = (self.progress + delta).min(1.0);
        } else {
            self.progress = (self.progress - delta).max(0.0);
        }
    }

    /// Smooth C1-continuous easing curve (`smootherstep`) that reverses seamlessly mid-flight.
    #[must_use]
    pub fn eased_progress(&self) -> f32 {
        let t = self.progress.clamp(0.0, 1.0);
        t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
    }

    /// Current rendered width of the rail/drawer in logical points.
    #[must_use]
    pub fn current_width(&self) -> f32 {
        COLLAPSED_RAIL_WIDTH + (EXPANDED_RAIL_WIDTH - COLLAPSED_RAIL_WIDTH) * self.eased_progress()
    }

    /// Label opacity (`0.0..=1.0`), delayed slightly until the drawer has room to reveal text.
    #[must_use]
    pub fn label_alpha(&self) -> f32 {
        ((self.eased_progress() - 0.14) / 0.86).clamp(0.0, 1.0)
    }

    /// Whether the drawer is currently mid-transition and needs continuous repainting.
    #[must_use]
    pub fn is_animating(&self) -> bool {
        let target = if self.targeting_expanded { 1.0 } else { 0.0 };
        (self.progress - target).abs() > 0.001
    }

    /// Interactive hover hit-test rect for the current frame.
    ///
    /// When collapsed, only the 48 px icon strip triggers expansion; once
    /// expanding, the hit zone spans the full expanded drawer width so fast
    /// horizontal pointer moves from an icon toward its label never drop hover.
    #[must_use]
    pub fn hover_hit_rect(&self, collapsed_rect: Rect) -> Rect {
        let width = if self.targeting_expanded {
            EXPANDED_RAIL_WIDTH
        } else {
            self.current_width()
        };
        Rect::from_min_size(collapsed_rect.min, vec2(width, collapsed_rect.height()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Pos2;

    #[test]
    fn rail_starts_collapsed_expands_smoothly_and_collapses_cleanly() {
        let mut state = NavRailState::default();
        assert_eq!(state.current_width(), NavRailState::COLLAPSED_WIDTH);
        assert_eq!(state.label_alpha(), 0.0);
        assert!(!state.is_animating());

        // Hover over the rail over several 16 ms frames.
        for _ in 0..4 {
            state.step(true, 0.016);
        }
        assert!(state.is_animating());
        let mid_width = state.current_width();
        assert!(mid_width > NavRailState::COLLAPSED_WIDTH);
        assert!(mid_width < NavRailState::EXPANDED_WIDTH);

        for _ in 0..12 {
            state.step(true, 0.016);
        }
        assert!(!state.is_animating());
        assert!((state.current_width() - NavRailState::EXPANDED_WIDTH).abs() < 0.01);
        assert!((state.label_alpha() - 1.0).abs() < 0.01);

        // Leave the rail and verify monotonic collapse back to icons.
        state.step(false, 0.016);
        assert!(state.is_animating());
        assert!(state.current_width() < NavRailState::EXPANDED_WIDTH);
        for _ in 0..16 {
            state.step(false, 0.016);
        }
        assert!(!state.is_animating());
        assert_eq!(state.current_width(), NavRailState::COLLAPSED_WIDTH);
        assert_eq!(state.label_alpha(), 0.0);
    }

    #[test]
    fn hover_hit_rect_keeps_collapsed_trigger_narrow_until_targeted() {
        let state = NavRailState::default();
        let collapsed = Rect::from_min_size(
            Pos2::new(0.0, 40.0),
            vec2(NavRailState::COLLAPSED_WIDTH, 600.0),
        );
        let rect = state.hover_hit_rect(collapsed);
        assert_eq!(rect.width(), NavRailState::COLLAPSED_WIDTH);
        assert!(!rect.contains(Pos2::new(100.0, 100.0)));

        let mut expanding = NavRailState::default();
        expanding.step(true, 0.016);
        let expanded_hit = expanding.hover_hit_rect(collapsed);
        assert_eq!(expanded_hit.width(), NavRailState::EXPANDED_WIDTH);
        assert!(expanded_hit.contains(Pos2::new(140.0, 100.0)));
    }
}
