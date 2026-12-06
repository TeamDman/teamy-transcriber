//! Zero-dependency vector icons painted directly with `egui::Painter`.
//!
//! Avoids missing-glyph tofu boxes from Unicode symbols or emoji that the
//! bundled `egui` fonts do not cover, while scaling cleanly at any DPI.

use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Align2;
use eframe::egui::Color32;
use eframe::egui::CornerRadius;
use eframe::egui::FontId;
use eframe::egui::Painter;
use eframe::egui::Popup;
use eframe::egui::Pos2;
use eframe::egui::Rect;
use eframe::egui::Response;
use eframe::egui::Sense;
use eframe::egui::Shape;
use eframe::egui::Stroke;
use eframe::egui::StrokeKind;
use eframe::egui::Ui;
use eframe::egui::Vec2;
use eframe::egui::pos2;
use eframe::egui::vec2;
use std::f32::consts::TAU;

/// Semantic vector icons used across the studio chrome and controls.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Icon {
    SplitRight,
    SplitDown,
    MoreHorizontal,
    Pin,
    Refresh,
    Play,
    Stop,
    Copy,
    Close,
    Plus,
    ChevronRight,
    ChevronDown,
    SidebarCollapse,
    SidebarExpand,
    Live,
    Timeline,
    Waveforms,
    EventLog,
    Recordings,
    Diagnostics,
}

impl Icon {
    /// Every defined vector icon, used by smoke tests.
    pub const ALL: [Self; 20] = [
        Self::SplitRight,
        Self::SplitDown,
        Self::MoreHorizontal,
        Self::Pin,
        Self::Refresh,
        Self::Play,
        Self::Stop,
        Self::Copy,
        Self::Close,
        Self::Plus,
        Self::ChevronRight,
        Self::ChevronDown,
        Self::SidebarCollapse,
        Self::SidebarExpand,
        Self::Live,
        Self::Timeline,
        Self::Waveforms,
        Self::EventLog,
        Self::Recordings,
        Self::Diagnostics,
    ];
}

/// Paint `icon` centered inside `rect` with `color`.
pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let inset = (rect.width().min(rect.height()) * 0.14).max(1.0);
    let box_rect = rect.shrink(inset);
    let stroke = Stroke::new(
        (rect.width().min(rect.height()) * 0.105).clamp(1.2, 2.2),
        color,
    );
    match icon {
        Icon::SplitRight => paint_split_right(painter, box_rect, stroke, color),
        Icon::SplitDown => paint_split_down(painter, box_rect, stroke, color),
        Icon::MoreHorizontal => paint_more_horizontal(painter, box_rect, color),
        Icon::Pin => paint_pin(painter, box_rect, stroke, color),
        Icon::Refresh => paint_refresh(painter, box_rect, stroke),
        Icon::Play => paint_play(painter, box_rect, color),
        Icon::Stop => paint_stop(painter, box_rect, color),
        Icon::Copy => paint_copy(painter, box_rect, stroke),
        Icon::Close => paint_close(painter, box_rect, stroke),
        Icon::Plus => paint_plus(painter, box_rect, stroke),
        Icon::ChevronRight => paint_chevron(painter, box_rect, stroke, false),
        Icon::ChevronDown => paint_chevron(painter, box_rect, stroke, true),
        Icon::SidebarCollapse => paint_sidebar(painter, box_rect, stroke, color, true),
        Icon::SidebarExpand => paint_sidebar(painter, box_rect, stroke, color, false),
        Icon::Live => paint_live_mic(painter, box_rect, stroke),
        Icon::Timeline => paint_timeline(painter, box_rect, stroke, color),
        Icon::Waveforms => paint_waveforms(painter, box_rect, stroke),
        Icon::EventLog => paint_event_log(painter, box_rect, stroke),
        Icon::Recordings => paint_recordings(painter, box_rect, stroke, color),
        Icon::Diagnostics => paint_diagnostics(painter, box_rect, stroke, color),
    }
}

/// Draw a small inline icon without click sensing.
pub fn inline_icon(ui: &mut Ui, icon: Icon, size: f32, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_icon(ui.painter(), rect, icon, color);
    }
    response
}

/// Frameless hover-highlighted icon button with a tooltip.
pub fn icon_button(
    ui: &mut Ui,
    icon: Icon,
    hit_size: f32,
    icon_size: f32,
    color: Color32,
    active: bool,
    tooltip: &str,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(hit_size), Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if response.is_pointer_button_down_on() {
            Some(StudioTheme::ACCENT_DIM)
        } else if response.hovered() {
            Some(StudioTheme::BORDER)
        } else if active {
            Some(StudioTheme::PANEL_ALT)
        } else {
            None
        };
        if let Some(fill) = fill {
            ui.painter().rect_filled(rect, CornerRadius::same(4), fill);
        }
        let tint = if response.hovered() || active {
            StudioTheme::TEXT
        } else {
            color
        };
        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(icon_size));
        paint_icon(ui.painter(), icon_rect, icon, tint);
    }
    response.on_hover_text(tooltip)
}

/// Icon button that toggles a dropdown menu popup.
pub fn icon_menu_button(
    ui: &mut Ui,
    icon: Icon,
    hit_size: f32,
    icon_size: f32,
    color: Color32,
    tooltip: &str,
    add_contents: impl FnOnce(&mut Ui),
) -> Response {
    let response = icon_button(ui, icon, hit_size, icon_size, color, false, tooltip);
    Popup::menu(&response).show(add_contents);
    response
}

/// Button combining a crisp vector icon and a text label.
pub fn icon_label_button(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    fg: Color32,
    fill: Option<Color32>,
    min_size: Vec2,
    enabled: bool,
) -> Response {
    let font = FontId::proportional(13.0);
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        font,
        if enabled { fg } else { StudioTheme::MUTED },
    );
    let icon_size = 12.0;
    let gap = 5.0;
    let pad_x = 9.0;
    let content_w = icon_size + gap + galley.size().x;
    let desired = vec2(
        (content_w + pad_x * 2.0).max(min_size.x),
        (galley.size().y + 8.0).max(min_size.y),
    );
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(desired, sense);
    if ui.is_rect_visible(rect) {
        let tint = if enabled { fg } else { StudioTheme::MUTED };
        if let Some(base_fill) = fill {
            let bg = if !enabled {
                base_fill.gamma_multiply(0.55)
            } else if response.is_pointer_button_down_on() {
                base_fill.gamma_multiply(0.82)
            } else if response.hovered() {
                base_fill.gamma_multiply(1.08)
            } else {
                base_fill
            };
            ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
        } else if enabled && response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(4), StudioTheme::BORDER);
        }
        let start_x = rect.center().x - content_w * 0.5;
        let icon_rect = Rect::from_center_size(
            pos2(start_x + icon_size * 0.5, rect.center().y),
            Vec2::splat(icon_size),
        );
        paint_icon(ui.painter(), icon_rect, icon, tint);
        ui.painter().text(
            pos2(start_x + icon_size + gap, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(13.0),
            tint,
        );
    }
    response
}

fn paint_split_right(painter: &Painter, rect: Rect, stroke: Stroke, color: Color32) {
    let mid_x = rect.center().x;
    let right_half = Rect::from_min_max(pos2(mid_x, rect.top()), rect.max);
    painter.rect_filled(right_half, 1.5, color.gamma_multiply(0.24));
    painter.rect_stroke(rect, 2.0, stroke, StrokeKind::Inside);
    painter.line_segment(
        [pos2(mid_x, rect.top()), pos2(mid_x, rect.bottom())],
        stroke,
    );
}

fn paint_split_down(painter: &Painter, rect: Rect, stroke: Stroke, color: Color32) {
    let mid_y = rect.center().y;
    let bottom_half = Rect::from_min_max(pos2(rect.left(), mid_y), rect.max);
    painter.rect_filled(bottom_half, 1.5, color.gamma_multiply(0.24));
    painter.rect_stroke(rect, 2.0, stroke, StrokeKind::Inside);
    painter.line_segment(
        [pos2(rect.left(), mid_y), pos2(rect.right(), mid_y)],
        stroke,
    );
}

fn paint_more_horizontal(painter: &Painter, rect: Rect, color: Color32) {
    let radius = (rect.width().min(rect.height()) * 0.13).clamp(1.2, 2.4);
    let y = rect.center().y;
    for fraction in [0.18_f32, 0.50, 0.82] {
        let x = rect.left() + rect.width() * fraction;
        painter.circle_filled(pos2(x, y), radius, color);
    }
}

fn paint_pin(painter: &Painter, rect: Rect, stroke: Stroke, color: Color32) {
    let cx = rect.center().x;
    let w = rect.width();
    let h = rect.height();
    painter.line_segment(
        [
            pos2(cx - w * 0.28, rect.top() + h * 0.12),
            pos2(cx + w * 0.28, rect.top() + h * 0.12),
        ],
        stroke,
    );
    painter.rect_filled(
        Rect::from_min_max(
            pos2(cx - w * 0.18, rect.top() + h * 0.14),
            pos2(cx + w * 0.18, rect.top() + h * 0.54),
        ),
        1.0,
        color,
    );
    painter.line_segment(
        [
            pos2(cx - w * 0.34, rect.top() + h * 0.54),
            pos2(cx + w * 0.34, rect.top() + h * 0.54),
        ],
        stroke,
    );
    painter.line_segment(
        [pos2(cx, rect.top() + h * 0.56), pos2(cx, rect.bottom())],
        stroke,
    );
}

fn paint_refresh(painter: &Painter, rect: Rect, stroke: Stroke) {
    let center = rect.center();
    let radius = rect.width().min(rect.height()) * 0.44;
    let segments = 14_usize;
    let start_angle = -0.35 * TAU;
    let sweep = 0.78 * TAU;
    #[expect(
        clippy::cast_precision_loss,
        reason = "small fixed segment count for a vector icon arc"
    )]
    let points: Vec<Pos2> = (0..=segments)
        .map(|index| {
            let t = index as f32 / segments as f32;
            let angle = start_angle + sweep * t;
            pos2(
                center.x + radius * angle.cos(),
                center.y + radius * angle.sin(),
            )
        })
        .collect();
    if let Some(&tip) = points.last() {
        painter.add(Shape::line(points, stroke));
        let arrow = radius * 0.48;
        painter.line_segment([tip, tip + vec2(-arrow, -arrow * 0.2)], stroke);
        painter.line_segment([tip, tip + vec2(-arrow * 0.15, -arrow)], stroke);
    }
}

fn paint_play(painter: &Painter, rect: Rect, color: Color32) {
    let left = rect.left() + rect.width() * 0.18;
    let right = rect.right() - rect.width() * 0.10;
    let top = rect.top() + rect.height() * 0.10;
    let bottom = rect.bottom() - rect.height() * 0.10;
    painter.add(Shape::convex_polygon(
        vec![
            pos2(left, top),
            pos2(right, rect.center().y),
            pos2(left, bottom),
        ],
        color,
        Stroke::NONE,
    ));
}

fn paint_stop(painter: &Painter, rect: Rect, color: Color32) {
    painter.rect_filled(rect.shrink(rect.width() * 0.14), 1.5, color);
}

fn paint_copy(painter: &Painter, rect: Rect, stroke: Stroke) {
    let w = rect.width();
    let h = rect.height();
    let back = Rect::from_min_max(
        pos2(rect.left() + w * 0.28, rect.top()),
        pos2(rect.right(), rect.bottom() - h * 0.24),
    );
    let front = Rect::from_min_max(
        pos2(rect.left(), rect.top() + h * 0.24),
        pos2(rect.right() - w * 0.28, rect.bottom()),
    );
    painter.rect_stroke(back, 1.5, stroke, StrokeKind::Inside);
    painter.rect_stroke(front, 1.5, stroke, StrokeKind::Inside);
}

fn paint_close(painter: &Painter, rect: Rect, stroke: Stroke) {
    let inner = rect.shrink(rect.width() * 0.16);
    painter.line_segment([inner.left_top(), inner.right_bottom()], stroke);
    painter.line_segment([inner.right_top(), inner.left_bottom()], stroke);
}

fn paint_plus(painter: &Painter, rect: Rect, stroke: Stroke) {
    let inner = rect.shrink(rect.width() * 0.12);
    let center = inner.center();
    painter.line_segment(
        [pos2(inner.left(), center.y), pos2(inner.right(), center.y)],
        stroke,
    );
    painter.line_segment(
        [pos2(center.x, inner.top()), pos2(center.x, inner.bottom())],
        stroke,
    );
}

fn paint_chevron(painter: &Painter, rect: Rect, stroke: Stroke, down: bool) {
    let inner = rect.shrink(rect.width() * 0.18);
    let points = if down {
        vec![
            pos2(inner.left(), inner.center().y - inner.height() * 0.2),
            pos2(inner.center().x, inner.center().y + inner.height() * 0.28),
            pos2(inner.right(), inner.center().y - inner.height() * 0.2),
        ]
    } else {
        vec![
            pos2(inner.center().x - inner.width() * 0.2, inner.top()),
            pos2(inner.center().x + inner.width() * 0.28, inner.center().y),
            pos2(inner.center().x - inner.width() * 0.2, inner.bottom()),
        ]
    };
    painter.add(Shape::line(points, stroke));
}

fn paint_sidebar(painter: &Painter, rect: Rect, stroke: Stroke, color: Color32, collapse: bool) {
    let split_x = rect.left() + rect.width() * 0.34;
    let rail = Rect::from_min_max(rect.min, pos2(split_x, rect.bottom()));
    painter.rect_filled(rail, 1.0, color.gamma_multiply(0.28));
    painter.rect_stroke(rect, 2.0, stroke, StrokeKind::Inside);
    painter.line_segment(
        [pos2(split_x, rect.top()), pos2(split_x, rect.bottom())],
        stroke,
    );
    let cy = rect.center().y;
    let rx = rect.left() + rect.width() * 0.68;
    let dx = rect.width() * 0.14;
    let dy = rect.height() * 0.18;
    let points = if collapse {
        vec![
            pos2(rx + dx, cy - dy),
            pos2(rx - dx, cy),
            pos2(rx + dx, cy + dy),
        ]
    } else {
        vec![
            pos2(rx - dx, cy - dy),
            pos2(rx + dx, cy),
            pos2(rx - dx, cy + dy),
        ]
    };
    painter.add(Shape::line(points, stroke));
}

fn paint_live_mic(painter: &Painter, rect: Rect, stroke: Stroke) {
    let cx = rect.center().x;
    let w = rect.width();
    let h = rect.height();
    let capsule = Rect::from_min_max(
        pos2(cx - w * 0.20, rect.top()),
        pos2(cx + w * 0.20, rect.top() + h * 0.56),
    );
    painter.rect_stroke(capsule, w * 0.20, stroke, StrokeKind::Inside);
    let cradle = vec![
        pos2(cx - w * 0.34, rect.top() + h * 0.42),
        pos2(cx - w * 0.30, rect.top() + h * 0.68),
        pos2(cx, rect.top() + h * 0.76),
        pos2(cx + w * 0.30, rect.top() + h * 0.68),
        pos2(cx + w * 0.34, rect.top() + h * 0.42),
    ];
    painter.add(Shape::line(cradle, stroke));
    painter.line_segment(
        [pos2(cx, rect.top() + h * 0.76), pos2(cx, rect.bottom())],
        stroke,
    );
    painter.line_segment(
        [
            pos2(cx - w * 0.24, rect.bottom()),
            pos2(cx + w * 0.24, rect.bottom()),
        ],
        stroke,
    );
}

fn paint_timeline(painter: &Painter, rect: Rect, stroke: Stroke, color: Color32) {
    let dot_r = (rect.height() * 0.09).max(1.2);
    for fraction in [0.20_f32, 0.50, 0.80] {
        let y = rect.top() + rect.height() * fraction;
        painter.circle_filled(pos2(rect.left() + dot_r, y), dot_r, color);
        painter.line_segment(
            [
                pos2(rect.left() + rect.width() * 0.32, y),
                pos2(rect.right(), y),
            ],
            stroke,
        );
    }
}

fn paint_waveforms(painter: &Painter, rect: Rect, stroke: Stroke) {
    let cy = rect.center().y;
    let heights = [0.22_f32, 0.46, 0.34, 0.48, 0.20];
    #[expect(
        clippy::cast_precision_loss,
        reason = "five fixed waveform bars fit in f32"
    )]
    let count = (heights.len() - 1) as f32;
    for (index, amplitude) in heights.iter().enumerate() {
        #[expect(
            clippy::cast_precision_loss,
            reason = "five fixed bar indices fit in f32"
        )]
        let x = rect.left() + rect.width() * (0.08 + 0.84 * (index as f32 / count));
        let half = rect.height() * *amplitude;
        painter.line_segment([pos2(x, cy - half), pos2(x, cy + half)], stroke);
    }
}

fn paint_event_log(painter: &Painter, rect: Rect, stroke: Stroke) {
    painter.rect_stroke(rect, 2.0, stroke, StrokeKind::Inside);
    let left = rect.left() + rect.width() * 0.22;
    let right = rect.right() - rect.width() * 0.22;
    for (fraction, width_scale) in [(0.30_f32, 1.0_f32), (0.52, 0.82), (0.74, 0.62)] {
        let y = rect.top() + rect.height() * fraction;
        painter.line_segment(
            [pos2(left, y), pos2(left + (right - left) * width_scale, y)],
            stroke,
        );
    }
}

fn paint_recordings(painter: &Painter, rect: Rect, stroke: Stroke, color: Color32) {
    let center = rect.center();
    let radius = rect.width().min(rect.height()) * 0.46;
    painter.circle_stroke(center, radius, stroke);
    painter.circle_filled(center, (radius * 0.38).max(1.5), color);
}

fn paint_diagnostics(painter: &Painter, rect: Rect, stroke: Stroke, color: Color32) {
    let knob_r = (rect.height() * 0.11).clamp(1.4, 2.6);
    for (y_frac, knob_frac) in [(0.22_f32, 0.32_f32), (0.50, 0.72), (0.78, 0.44)] {
        let y = rect.top() + rect.height() * y_frac;
        let kx = rect.left() + rect.width() * knob_frac;
        painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], stroke);
        painter.circle_filled(pos2(kx, y), knob_r, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_egui::chrome::tab::PageKind;
    use eframe::egui::Context;

    #[test]
    fn every_vector_icon_paints_without_panicking() {
        let ctx = Context::default();
        let mut output = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
            for icon in Icon::ALL {
                let response = inline_icon(ui, icon, 16.0, StudioTheme::TEXT);
                assert!(response.rect.width() >= 16.0);
                assert!(response.rect.height() >= 16.0);
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn page_labels_use_plain_ascii_without_tofu_symbols() {
        for page in PageKind::ALL {
            assert!(
                page.label().is_ascii(),
                "page label `{}` should stay plain ASCII",
                page.label()
            );
            assert!(Icon::ALL.contains(&page.icon()));
        }
    }
}
