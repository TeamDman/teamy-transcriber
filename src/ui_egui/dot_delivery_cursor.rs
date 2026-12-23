//! Projection of Studio's per-utterance Dot delivery cursor state.

use crate::ui_egui::utterance_dot_state::UtteranceDotState;
use std::fmt::Write as _;

/// Read-only snapshot of how far Dot delivery has reached across tracked utterances.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DotDeliveryCursor {
    /// Highest monotonic utterance sequence acknowledged as delivered to Dot.
    pub delivered_through_seq: Option<u64>,
    /// Total count of utterances acknowledged as delivered to Dot.
    pub delivered_count: usize,
    /// Count of utterances buffered in `TranscriptBatcher` or waiting in the replay backlog.
    pub queued_count: usize,
    /// Count of utterances currently in flight awaiting a Dot receipt.
    pub in_flight_count: usize,
    /// Count of eligible utterances still unsent/missed and available for explicit replay.
    pub unsent_count: usize,
    /// Inclusive `(first_seq, last_seq)` span of unsent utterances, if any.
    pub unsent_range: Option<(u64, u64)>,
    /// Whether Studio is currently recording new microphone utterances as unsent after a drop.
    pub tracking_after_drop: bool,
    /// Monotonic per-utterance `(utterance_seq, state)` list for all Dot-tracked utterances.
    pub tracked_utterances: Vec<(u64, UtteranceDotState)>,
}

impl DotDeliveryCursor {
    /// Whether the Dot delivery cursor strip has meaningful status to display.
    #[must_use]
    pub const fn is_visible(&self, dot_armed: bool) -> bool {
        dot_armed
            || self.delivered_count > 0
            || self.queued_count > 0
            || self.in_flight_count > 0
            || self.unsent_count > 0
            || self.tracking_after_drop
    }

    /// Whether there are unsent/missed utterances ready to replay once Dot is ready.
    #[must_use]
    pub const fn has_unsent(&self) -> bool {
        self.unsent_count > 0
    }

    /// Concise single-line cursor status shown in Studio UI.
    #[must_use]
    pub fn summary_text(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(through) = self.delivered_through_seq {
            if self.unsent_count == 0 && self.queued_count == 0 && self.in_flight_count == 0 {
                parts.push(format!(
                    "Dot delivered through #{through} ({} sent)",
                    self.delivered_count
                ));
            } else {
                parts.push(format!("Dot delivered through #{through}"));
            }
        } else if self.unsent_count > 0 {
            parts.push("Dot: 0 delivered".to_owned());
        }

        if self.unsent_count > 0 {
            let range = match self.unsent_range {
                Some((first, last)) if first == last => format!(" (#{first})"),
                Some((first, last)) => format!(" (#{first}–#{last})"),
                None => String::new(),
            };
            parts.push(format!("{} unsent{range}", self.unsent_count));
        }

        if self.in_flight_count > 0 {
            parts.push(format!("{} sending", self.in_flight_count));
        }
        if self.queued_count > 0 {
            parts.push(format!("{} queued", self.queued_count));
        }

        if parts.is_empty() {
            "Dot cursor ready".to_owned()
        } else {
            parts.join(" · ")
        }
    }

    /// Multi-line per-utterance delivery breakdown for hover tooltips.
    #[must_use]
    pub fn detail_tooltip(&self) -> String {
        const MAX_SHOWN: usize = 20;
        if self.tracked_utterances.is_empty() {
            return "No Dot-tracked utterances yet in this session.".to_owned();
        }
        let total = self.tracked_utterances.len();
        let skip = total.saturating_sub(MAX_SHOWN);
        let mut out = String::new();
        if skip > 0 {
            let _ = writeln!(out, "… {skip} earlier tracked utterances …");
        }
        for &(seq, state) in &self.tracked_utterances[skip..] {
            let _ = writeln!(out, "#{seq}: {}", state.label());
        }
        out.trim_end().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_formats_delivered_cursor_and_unsent_span_clearly() {
        let caught_up = DotDeliveryCursor {
            delivered_through_seq: Some(4),
            delivered_count: 4,
            ..DotDeliveryCursor::default()
        };
        assert_eq!(
            caught_up.summary_text(),
            "Dot delivered through #4 (4 sent)"
        );

        let single_unsent = DotDeliveryCursor {
            delivered_through_seq: Some(4),
            delivered_count: 4,
            unsent_count: 1,
            unsent_range: Some((5, 5)),
            ..DotDeliveryCursor::default()
        };
        assert_eq!(
            single_unsent.summary_text(),
            "Dot delivered through #4 · 1 unsent (#5)"
        );

        let multi_unsent = DotDeliveryCursor {
            delivered_through_seq: Some(2),
            delivered_count: 2,
            unsent_count: 3,
            unsent_range: Some((3, 5)),
            ..DotDeliveryCursor::default()
        };
        assert_eq!(
            multi_unsent.summary_text(),
            "Dot delivered through #2 · 3 unsent (#3–#5)"
        );

        let none_delivered = DotDeliveryCursor {
            unsent_count: 2,
            unsent_range: Some((1, 2)),
            ..DotDeliveryCursor::default()
        };
        assert_eq!(
            none_delivered.summary_text(),
            "Dot: 0 delivered · 2 unsent (#1–#2)"
        );
    }
}
