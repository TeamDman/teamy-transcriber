//! Lightweight keyboard-driven command palette for Studio (`Ctrl+K` / `Ctrl+Shift+P`).

mod command_palette_state;
mod studio_command;
mod studio_command_context;

use crate::ui_egui::theme::StudioTheme;
pub use command_palette_state::CommandPaletteState;
use eframe::egui::Align;
use eframe::egui::Align2;
use eframe::egui::Area;
use eframe::egui::Color32;
use eframe::egui::Context;
use eframe::egui::CornerRadius;
use eframe::egui::Frame;
use eframe::egui::Id;
use eframe::egui::Key;
use eframe::egui::Layout;
use eframe::egui::Margin;
use eframe::egui::Modifiers;
use eframe::egui::Order;
use eframe::egui::RichText;
use eframe::egui::ScrollArea;
use eframe::egui::Sense;
use eframe::egui::Stroke;
use eframe::egui::TextEdit;
use eframe::egui::Ui;
use eframe::egui::vec2;
pub use studio_command::StudioCommand;
pub use studio_command_context::StudioCommandContext;

/// Render the command palette overlay when open, returning any executed command.
///
/// Performs zero filesystem or network I/O.
#[must_use]
pub fn show(
    ctx: &Context,
    state: &mut CommandPaletteState,
    command_context: &StudioCommandContext,
) -> Option<StudioCommand> {
    let colors = StudioTheme::for_theme(ctx.theme());
    if !state.is_open() {
        return None;
    }

    if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
        state.close();
        return None;
    }

    let mut matches = state.filtered_commands(command_context);
    state.clamp_selection(matches.len());

    if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowDown)) {
        state.move_selection(1, matches.len());
    } else if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowUp)) {
        state.move_selection(-1, matches.len());
    }

    if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter))
        && let Some(command) = state.confirm_selected(command_context)
    {
        return Some(command);
    }

    let screen_rect = ctx.content_rect();
    let mut executed = None;
    let mut close_requested = false;

    // Subtle full-window backdrop; clicking outside the palette dismisses it.
    Area::new(Id::new("studio-command-palette-backdrop"))
        .order(Order::Foreground)
        .fixed_pos(screen_rect.min)
        .show(ctx, |ui| {
            let response = ui.allocate_response(screen_rect.size(), Sense::click());
            ui.painter()
                .rect_filled(screen_rect, 0.0, Color32::from_black_alpha(125));
            if response.clicked() {
                close_requested = true;
            }
        });

    let palette_width = (screen_rect.width() - 32.0).clamp(260.0, 540.0);
    let max_list_height = (screen_rect.height() * 0.55).clamp(140.0, 360.0);

    Area::new(Id::new("studio-command-palette-modal"))
        .order(Order::Foreground)
        .anchor(Align2::CENTER_TOP, vec2(0.0, 56.0))
        .show(ctx, |ui| {
            Frame::new()
                .fill(colors.panel)
                .stroke(Stroke::new(1.0, colors.border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(palette_width);

                    let just_opened = state.take_just_opened();
                    let search = ui.add(
                        TextEdit::singleline(state.query_mut())
                            .id_salt("studio-command-palette-input")
                            .hint_text("Type a command...")
                            .desired_width(f32::INFINITY),
                    );
                    if just_opened {
                        search.request_focus();
                    }
                    if search.changed() {
                        state.reset_selection_for_matches(command_context);
                        matches = state.filtered_commands(command_context);
                    }

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);

                    show_command_list(
                        ui,
                        state,
                        command_context,
                        &matches,
                        max_list_height,
                        &mut executed,
                    );

                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Up/Down navigate · Enter run · Esc close")
                                .small()
                                .color(colors.muted),
                        );
                    });
                });
        });

    if executed.is_some() || close_requested {
        state.close();
    }
    executed
}

fn show_command_list(
    ui: &mut Ui,
    state: &mut CommandPaletteState,
    command_context: &StudioCommandContext,
    matches: &[StudioCommand],
    max_list_height: f32,
    executed: &mut Option<StudioCommand>,
) {
    let colors = StudioTheme::for_ui(ui);
    ScrollArea::vertical()
        .id_salt("studio-command-palette-list")
        .max_height(max_list_height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            if matches.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new("No matching commands").color(colors.muted));
                ui.add_space(6.0);
                return;
            }

            let selected_index = state.selected_index();
            for (index, &command) in matches.iter().enumerate() {
                if show_command_row(
                    ui,
                    command,
                    command_context,
                    index == selected_index,
                    || state.select_index(index, matches.len()),
                ) {
                    *executed = Some(command);
                }
            }
        });
}

fn show_command_row(
    ui: &mut Ui,
    command: StudioCommand,
    command_context: &StudioCommandContext,
    selected: bool,
    on_hover: impl FnOnce(),
) -> bool {
    let colors = StudioTheme::for_ui(ui);
    let enabled = command.is_enabled(command_context);
    let row_fill = if selected {
        colors.selection
    } else {
        Color32::TRANSPARENT
    };
    let row_frame = Frame::new()
        .fill(row_fill)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(8, 5));
    let inner = row_frame.show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(command.category())
                    .small()
                    .monospace()
                    .color(if selected { colors.text } else { colors.muted }),
            );
            let label_color = if enabled { colors.text } else { colors.muted };
            ui.label(RichText::new(command.label()).color(label_color));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(reason) = command.disabled_reason(command_context) {
                    ui.label(RichText::new(reason).small().color(colors.muted));
                } else if let Some(badge) = command.status_badge(command_context) {
                    ui.label(RichText::new(badge).small().strong().color(if selected {
                        colors.text
                    } else {
                        colors.accent
                    }));
                }
            });
        });
    });
    let response = inner.response.interact(Sense::click());
    if response.hovered() {
        on_hover();
    }
    response.clicked() && enabled
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Event;
    use eframe::egui::Pos2;
    use eframe::egui::RawInput;
    use eframe::egui::Rect;

    fn sample_context() -> StudioCommandContext {
        StudioCommandContext {
            is_running: true,
            is_draining: false,
            has_active_plain_transcript: true,
            has_active_detailed_transcript: true,
            has_active_utterances: true,
            settings_open: false,
            keep_recording: false,
            keep_transcripts: true,
            log_console_available: true,
        }
    }

    #[test]
    fn substring_filtering_matches_label_category_and_multi_token_queries() {
        let context = sample_context();
        let mut palette = CommandPaletteState::default();
        palette.open();

        palette.set_query("ndjson", &context);
        let ndjson_matches = palette.filtered_commands(&context);
        assert_eq!(
            ndjson_matches,
            vec![
                StudioCommand::CopyActiveDetailedTranscriptPath,
                StudioCommand::OpenActiveDetailedTranscriptInVsCode,
            ]
        );

        palette.set_query("vs plain", &context);
        assert_eq!(
            palette.filtered_commands(&context),
            vec![StudioCommand::OpenActivePlainTranscriptInVsCode]
        );

        palette.set_query("settings", &context);
        assert_eq!(
            palette.filtered_commands(&context),
            vec![StudioCommand::ToggleSettingsDrawer]
        );

        palette.set_query("no-such-command-xyz", &context);
        assert_eq!(palette.filtered_commands(&context), Vec::new());
    }

    #[test]
    fn navigation_wraps_and_enter_dispatches_only_enabled_commands() {
        let mut context = sample_context();
        context.has_active_plain_transcript = false;
        context.has_active_detailed_transcript = false;

        let mut palette = CommandPaletteState::default();
        palette.open();
        palette.set_query("vs code", &context);
        let matches = palette.filtered_commands(&context);
        assert_eq!(matches.len(), 2);

        // Disabled command must not dispatch or close the palette on confirm.
        assert_eq!(palette.confirm_selected(&context), None);
        assert!(palette.is_open());

        // Enable plain transcript, select next (wrapping), then confirm.
        context.has_active_plain_transcript = true;
        palette.set_query("vs code", &context);
        assert_eq!(palette.selected_index(), 0);
        palette.move_selection(-1, matches.len());
        assert_eq!(palette.selected_index(), 1);
        palette.move_selection(1, matches.len());
        assert_eq!(palette.selected_index(), 0);

        let executed = palette.confirm_selected(&context);
        assert_eq!(
            executed,
            Some(StudioCommand::OpenActivePlainTranscriptInVsCode)
        );
        assert!(!palette.is_open());
    }

    #[test]
    fn keyboard_navigation_and_escape_work_through_egui_frame() {
        let ctx = Context::default();
        let context = sample_context();
        let mut palette = CommandPaletteState::default();
        palette.open();
        palette.set_query("ndjson", &context);

        let key_event = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let run_frame = |palette: &mut CommandPaletteState, events: Vec<Event>| {
            let mut dispatched = None;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                dispatched = show(ui.ctx(), palette, &context);
            });
            output.textures_delta.clear();
            dispatched
        };

        // ArrowDown selects the 2nd match (Open detailed in VS Code), Enter executes it.
        assert_eq!(
            run_frame(&mut palette, vec![key_event(Key::ArrowDown)]),
            None
        );
        assert_eq!(palette.selected_index(), 1);
        assert_eq!(
            run_frame(&mut palette, vec![key_event(Key::Enter)]),
            Some(StudioCommand::OpenActiveDetailedTranscriptInVsCode)
        );
        assert!(!palette.is_open());

        // Escape dismisses without executing anything.
        palette.open();
        assert_eq!(run_frame(&mut palette, vec![key_event(Key::Escape)]), None);
        assert!(!palette.is_open());
    }

    #[test]
    fn command_palette_covers_every_page_including_daemon() {
        use crate::ui_egui::nav::PageKind;

        let context = sample_context();
        for page in PageKind::ALL {
            assert!(
                StudioCommand::ALL.contains(&StudioCommand::OpenPage(page)),
                "missing command palette navigation entry for {page:?}"
            );
        }
        let mut palette = CommandPaletteState::default();
        palette.open();
        palette.set_query("daemon", &context);
        assert_eq!(
            palette.filtered_commands(&context),
            vec![StudioCommand::OpenPage(PageKind::Daemon)]
        );
    }
}
