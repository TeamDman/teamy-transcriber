//! Collapsed left icon rail that expands into an overlay drawer on hover.

use super::nav_rail_state::NavRailState;
use super::page_kind::PageKind;
use crate::ui_egui::icons::paint_icon;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Align2;
use eframe::egui::Area;
use eframe::egui::Color32;
use eframe::egui::CornerRadius;
use eframe::egui::FontId;
use eframe::egui::Frame;
use eframe::egui::Id;
use eframe::egui::Margin;
use eframe::egui::Order;
use eframe::egui::Painter;
use eframe::egui::Popup;
use eframe::egui::Rect;
use eframe::egui::Sense;
use eframe::egui::Stroke;
use eframe::egui::Ui;
use eframe::egui::UiBuilder;
use eframe::egui::Vec2;
use eframe::egui::pos2;
use eframe::egui::vec2;

const ITEM_HEIGHT: f32 = 34.0;
const ITEM_GAP: f32 = 4.0;
const TOP_PADDING: f32 = 8.0;
const ICON_SIZE: f32 = 16.0;

/// Reserve the fixed collapsed rail strip in the main layout so content never shifts.
pub fn reserve_rail_strip(ui: &mut Ui, active_page: PageKind) -> Rect {
    let colors = StudioTheme::for_ui(ui);
    let mut rail_rect = Rect::NOTHING;
    eframe::egui::Panel::left("studio-nav")
        .frame(Frame::new().fill(colors.panel).inner_margin(Margin::ZERO))
        .show_separator_line(false)
        .resizable(false)
        .exact_size(NavRailState::COLLAPSED_WIDTH)
        .show(ui, |ui| {
            rail_rect = ui.max_rect();
            // Paint the collapsed rail fallback so frame 0 (while Area runs its
            // initial sizing pass) renders cleanly with zero blank flash.
            paint_rail_surface(ui.painter(), rail_rect);
            for (index, &page) in PageKind::ALL.iter().enumerate() {
                let row_rect = item_row_rect(rail_rect, index);
                paint_nav_item(
                    &ui.painter().with_clip_rect(row_rect),
                    rail_rect.left(),
                    row_rect,
                    page,
                    active_page == page,
                    false,
                    false,
                    0.0,
                );
            }
        });
    rail_rect
}

/// Update hover animation and render the left navigation rail as a non-shifting overlay drawer.
pub fn show_drawer(ui: &Ui, rail_rect: Rect, active_page: &mut PageKind, state: &mut NavRailState) {
    if !rail_rect.is_positive() {
        return;
    }
    let ctx = ui.ctx();
    let hit_rect = state.hover_hit_rect(rail_rect);
    let any_popup_open = Popup::is_any_open(ctx);
    let dragging_from_outside = ctx.input(|input| {
        input.pointer.any_down()
            && input
                .pointer
                .press_origin()
                .is_some_and(|origin| !hit_rect.contains(origin))
    });
    let pointer_pos = ctx.input(|input| input.pointer.hover_pos());
    let hovering = !any_popup_open
        && !dragging_from_outside
        && pointer_pos.is_some_and(|pos| hit_rect.contains(pos));
    let dt = ctx.input(|input| input.stable_dt);
    state.step(hovering, dt);

    let current_width = state.current_width();
    let drawer_rect = Rect::from_min_size(rail_rect.min, vec2(current_width, rail_rect.height()));
    let eased = state.eased_progress();
    let label_alpha = state.label_alpha();

    Area::new(Id::new("studio-nav-drawer"))
        .order(Order::Middle)
        .fixed_pos(rail_rect.min)
        .default_size(drawer_rect.size())
        .constrain(false)
        .fade_in(false)
        .interactable(true)
        .sense(Sense::hover())
        .show(ctx, |ui| {
            if eased > 0.01 {
                let shadow_painter = ui.painter().with_clip_rect(ctx.content_rect());
                paint_drawer_shadow(&shadow_painter, drawer_rect, eased);
            }
            ui.scope_builder(UiBuilder::new().max_rect(drawer_rect), |ui| {
                ui.set_min_size(drawer_rect.size());
                ui.set_max_size(drawer_rect.size());
                ui.set_clip_rect(drawer_rect);

                // Register a hover backdrop so widgets behind the expanded drawer do not
                // show hover highlights or receive stray hits.
                ui.interact(drawer_rect, ui.id().with("drawer-backdrop"), Sense::hover());

                paint_rail_surface(ui.painter(), drawer_rect);

                for (index, &page) in PageKind::ALL.iter().enumerate() {
                    let row_rect = item_row_rect(drawer_rect, index);
                    let response =
                        ui.interact(row_rect, ui.id().with(("nav-item", page)), Sense::click());
                    if response.clicked() {
                        *active_page = page;
                    }
                    paint_nav_item(
                        &ui.painter().with_clip_rect(row_rect),
                        drawer_rect.left(),
                        row_rect,
                        page,
                        *active_page == page,
                        response.hovered(),
                        response.is_pointer_button_down_on(),
                        label_alpha,
                    );
                }
            });
        });
}

fn item_row_rect(rail_rect: Rect, index: usize) -> Rect {
    #[expect(
        clippy::cast_precision_loss,
        reason = "six fixed nav items fit cleanly in f32"
    )]
    let top = rail_rect.top() + TOP_PADDING + (index as f32) * (ITEM_HEIGHT + ITEM_GAP);
    Rect::from_min_size(
        pos2(rail_rect.left() + 6.0, top),
        vec2((rail_rect.width() - 12.0).max(32.0), ITEM_HEIGHT),
    )
}

fn paint_rail_surface(painter: &Painter, rect: Rect) {
    let colors = StudioTheme::for_theme(painter.ctx().theme());
    painter.rect_filled(rect, 0.0, colors.panel);
    let border_x = rect.right() - 0.5;
    painter.line_segment(
        [pos2(border_x, rect.top()), pos2(border_x, rect.bottom())],
        Stroke::new(1.0, colors.border),
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared item painter keeps collapsed fallback and animated overlay identical"
)]
fn paint_nav_item(
    painter: &Painter,
    rail_left: f32,
    row_rect: Rect,
    page: PageKind,
    active: bool,
    hovered: bool,
    pressed: bool,
    label_alpha: f32,
) {
    let colors = StudioTheme::for_theme(painter.ctx().theme());
    let bg = if pressed {
        Some(colors.selection.gamma_multiply(0.75))
    } else if active {
        Some(colors.panel_alt)
    } else if hovered {
        Some(colors.hover)
    } else {
        None
    };
    if let Some(fill) = bg {
        painter.rect_filled(row_rect, CornerRadius::same(5), fill);
    }
    if active {
        let indicator = Rect::from_min_max(
            pos2(row_rect.left(), row_rect.top() + 7.0),
            pos2(row_rect.left() + 2.5, row_rect.bottom() - 7.0),
        );
        painter.rect_filled(indicator, CornerRadius::same(2), colors.accent);
    }

    let icon_tint = if active {
        colors.accent
    } else if hovered {
        colors.text
    } else {
        colors.muted
    };
    let icon_center_x = rail_left + NavRailState::COLLAPSED_WIDTH * 0.5;
    let icon_rect = Rect::from_center_size(
        pos2(icon_center_x, row_rect.center().y),
        Vec2::splat(ICON_SIZE),
    );
    paint_icon(painter, icon_rect, page.icon(), icon_tint);

    if label_alpha > 0.02 {
        let base_color = if active || hovered {
            colors.text
        } else {
            colors.muted
        };
        let label_x = rail_left + NavRailState::COLLAPSED_WIDTH - 2.0;
        painter.text(
            pos2(label_x, row_rect.center().y),
            Align2::LEFT_CENTER,
            page.label(),
            FontId::proportional(13.0),
            base_color.gamma_multiply(label_alpha),
        );
    }
}

fn paint_drawer_shadow(painter: &Painter, drawer_rect: Rect, eased: f32) {
    for step in 0..5 {
        #[expect(
            clippy::cast_precision_loss,
            reason = "five fixed shadow strip indices fit cleanly in f32"
        )]
        let offset = step as f32 * 2.0;
        let alpha = ((24.0 - offset * 2.2) * eased).clamp(0.0, 255.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped alpha 0..=255 fits in u8"
        )]
        let alpha_u8 = alpha as u8;
        if alpha_u8 == 0 {
            continue;
        }
        let strip = Rect::from_min_max(
            pos2(drawer_rect.right() + offset, drawer_rect.top()),
            pos2(drawer_rect.right() + offset + 2.0, drawer_rect.bottom()),
        );
        painter.rect_filled(strip, 0.0, Color32::from_black_alpha(alpha_u8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::CentralPanel;
    use eframe::egui::Context;
    use eframe::egui::Event;
    use eframe::egui::Modifiers;
    use eframe::egui::PointerButton;
    use eframe::egui::RawInput;

    fn frame_input(time: f64, events: Vec<Event>) -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0))),
            time: Some(time),
            predicted_dt: 0.016,
            events,
            ..RawInput::default()
        }
    }

    fn run_step(
        ctx: &Context,
        time: f64,
        events: Vec<Event>,
        active_page: &mut PageKind,
        rail_state: &mut NavRailState,
    ) -> Rect {
        let mut central_rect = Rect::NOTHING;
        let mut output = ctx.run_ui(frame_input(time, events), |ui| {
            let rail_rect = reserve_rail_strip(ui, *active_page);
            CentralPanel::default().show(ui, |ui| {
                central_rect = ui.available_rect_before_wrap();
            });
            show_drawer(ui, rail_rect, active_page, rail_state);
        });
        output.textures_delta.clear();
        central_rect
    }

    #[test]
    fn overlay_rail_expands_on_hover_and_switches_pages_without_shifting_content() {
        let ctx = Context::default();
        StudioTheme::apply(&ctx);
        let mut active_page = PageKind::Live;
        let mut rail_state = NavRailState::default();

        // Warm past frame 0 sizing pass so Area is visible and interactable.
        let baseline_0 = run_step(&ctx, 0.000, Vec::new(), &mut active_page, &mut rail_state);
        let baseline_1 = run_step(&ctx, 0.016, Vec::new(), &mut active_page, &mut rail_state);
        assert_eq!(baseline_0, baseline_1);
        assert_eq!(rail_state.current_width(), NavRailState::COLLAPSED_WIDTH);

        // Hover the collapsed rail and advance 14 frames (~224 ms) to expand.
        let mut time = 0.032;
        for _ in 0..14 {
            let rect = run_step(
                &ctx,
                time,
                vec![Event::PointerMoved(pos2(24.0, 63.0))],
                &mut active_page,
                &mut rail_state,
            );
            assert_eq!(
                rect, baseline_1,
                "content layout must never shift while rail expands"
            );
            time += 0.016;
        }
        assert!((rail_state.current_width() - NavRailState::EXPANDED_WIDTH).abs() < 0.5);

        // Click on the expanded "Timeline" label at x = 130 (well outside the 48 px strip).
        let label_pos = pos2(130.0, 63.0);
        let rect_press = run_step(
            &ctx,
            time,
            vec![
                Event::PointerMoved(label_pos),
                Event::PointerButton {
                    pos: label_pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            &mut active_page,
            &mut rail_state,
        );
        assert_eq!(rect_press, baseline_1);

        time += 0.016;
        let rect_release = run_step(
            &ctx,
            time,
            vec![Event::PointerButton {
                pos: label_pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
            &mut active_page,
            &mut rail_state,
        );
        assert_eq!(rect_release, baseline_1);
        assert_eq!(active_page, PageKind::Timeline);

        // Move pointer away into central content and verify smooth collapse back to 48 px.
        for _ in 0..16 {
            time += 0.016;
            let rect = run_step(
                &ctx,
                time,
                vec![Event::PointerMoved(pos2(450.0, 200.0))],
                &mut active_page,
                &mut rail_state,
            );
            assert_eq!(rect, baseline_1);
        }
        assert_eq!(rail_state.current_width(), NavRailState::COLLAPSED_WIDTH);
    }
}
