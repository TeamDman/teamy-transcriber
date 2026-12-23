//! Filterable keyboard state for Studio's Command Palette.

use super::studio_command::StudioCommand;
use super::studio_command_context::StudioCommandContext;

/// UI state owned by the Studio command palette modal.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandPaletteState {
    open: bool,
    query: String,
    selected_index: usize,
    just_opened: bool,
}

impl CommandPaletteState {
    /// Whether the command palette overlay is currently visible.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Open the palette with an empty filter and focus queued for the search field.
    pub fn open(&mut self) {
        self.open = true;
        self.query.clear();
        self.selected_index = 0;
        self.just_opened = true;
    }

    /// Close the palette and clear any typed query.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected_index = 0;
        self.just_opened = false;
    }

    /// Toggle palette visibility.
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    /// Current substring filter text.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Mutable access to the search query string for `egui::TextEdit`.
    pub(super) fn query_mut(&mut self) -> &mut String {
        &mut self.query
    }

    /// Replace the filter text and reset selection to the first enabled match.
    pub fn set_query(&mut self, query: impl Into<String>, context: &StudioCommandContext) {
        self.query = query.into();
        self.reset_selection_for_matches(context);
    }

    /// Currently highlighted row index inside the filtered result list.
    #[must_use]
    pub const fn selected_index(&self) -> usize {
        self.selected_index
    }

    /// Consume the one-shot focus request set when the palette opens.
    pub(super) fn take_just_opened(&mut self) -> bool {
        std::mem::replace(&mut self.just_opened, false)
    }

    /// Commands matching the current substring filter.
    #[must_use]
    pub fn filtered_commands(&self, _context: &StudioCommandContext) -> Vec<StudioCommand> {
        StudioCommand::ALL
            .into_iter()
            .filter(|command| command.matches_query(&self.query))
            .collect()
    }

    /// Clamp the selection index to the current match list length.
    pub fn clamp_selection(&mut self, match_count: usize) {
        if match_count == 0 {
            self.selected_index = 0;
        } else if self.selected_index >= match_count {
            self.selected_index = match_count - 1;
        }
    }

    /// Reset selection to the first enabled match (or 0 if all matches are disabled).
    pub fn reset_selection_for_matches(&mut self, context: &StudioCommandContext) {
        let matches = self.filtered_commands(context);
        self.selected_index = matches
            .iter()
            .position(|command| command.is_enabled(context))
            .unwrap_or(0);
    }

    /// Move selection up (`delta < 0`) or down (`delta > 0`), wrapping around the match list.
    pub fn move_selection(&mut self, delta: isize, match_count: usize) {
        if match_count == 0 {
            self.selected_index = 0;
            return;
        }
        let len = isize::try_from(match_count).unwrap_or(isize::MAX);
        let current = isize::try_from(self.selected_index.min(match_count - 1)).unwrap_or(0);
        let next = (current + delta).rem_euclid(len);
        self.selected_index = usize::try_from(next).unwrap_or(0);
    }

    /// Directly select a specific row index.
    pub fn select_index(&mut self, index: usize, match_count: usize) {
        if match_count > 0 {
            self.selected_index = index.min(match_count - 1);
        }
    }

    /// Return the currently selected command and close the palette if it is enabled.
    #[must_use]
    pub fn confirm_selected(&mut self, context: &StudioCommandContext) -> Option<StudioCommand> {
        let matches = self.filtered_commands(context);
        self.clamp_selection(matches.len());
        let command = matches.get(self.selected_index).copied()?;
        if !command.is_enabled(context) {
            return None;
        }
        self.close();
        Some(command)
    }
}
