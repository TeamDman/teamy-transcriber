use super::CaptureOutcome;
use super::DeliveryOptions;
use super::DisarmReason;
use super::IpaSharingTransition;
use super::ReplayUtterance;
use super::TranscriptBatch;
use std::collections::VecDeque;
use std::fmt;
use std::mem;
use std::time::Duration;
use std::time::Instant;

// Device-clock estimation can differ from the wall clock by up to three seconds.
pub(crate) const ARM_GUARD: Duration = Duration::from_millis(3_500);
const ARM_GUARD_MICROS: i128 = 3_500_000;
/// Genuine wall-vs-monotonic clock jump threshold (5 seconds), avoiding false disarms
/// from ordinary Windows `W32Time` adjustments or brief thread preemption.
const CLOCK_DISCONTINUITY_MICROS: i128 = 5_000_000;
/// `WindowRecorder` subtracts 320 ms of pre-roll from `started_at`; allow speech that
/// ends after popup open and started within the pre-roll margin.
const POPUP_PREROLL_MARGIN_MICROS: i128 = 350_000;
const MAX_BYTES: usize = teamy_dot_bridge_protocol::MAX_EXCERPT_BYTES;
/// Bounded in-flight / unsent queue depth. Reclaimed immediately as batches are taken.
pub const MAX_UNSENT_BATCHES: usize = 32;

/// Explicitly armed buffer. Existing history is never read by this type.
#[derive(Default)]
pub struct TranscriptBatcher {
    options: Option<DeliveryOptions>,
    popup: Option<(i64, u32)>,
    popup_only: bool,
    last_sent: Option<Instant>,
    armed: bool,
    arm_clock: Option<(Instant, i64)>,
    pending: String,
    pending_utterances: Vec<u64>,
    first: Option<Instant>,
    last: Option<Instant>,
    ready: VecDeque<TranscriptBatch>,
    issued: u32,
    disarm_reason: Option<DisarmReason>,
    queue_full: bool,
}

fn push_utterance_seq(list: &mut Vec<u64>, seq: Option<u64>) {
    if let Some(seq) = seq
        && !list.contains(&seq)
    {
        list.push(seq);
    }
}

impl TranscriptBatcher {
    #[cfg(test)]
    pub(crate) fn configure(&mut self, options: DeliveryOptions) -> Option<IpaSharingTransition> {
        let (transition, _discarded) = self.configure_tracked(options);
        transition
    }

    /// Update delivery options, returning any text-mode transition and any utterance
    /// sequences discarded when narrowing an armed session back to popup-only.
    pub(crate) fn configure_tracked(
        &mut self,
        options: DeliveryOptions,
    ) -> (Option<IpaSharingTransition>, Vec<u64>) {
        let normalized = options.normalized();
        let previous_text_mode = self
            .options
            .map(|prev| prev.text_mode)
            .or_else(|| self.armed.then_some(DeliveryOptions::default().text_mode));
        let mut discarded = Vec::new();
        // Once the user narrows an armed session, timing changes must not
        // silently restore access to microphone words outside a popup.
        if self.arm_clock.is_some() && !normalized.continuous && !self.popup_only {
            self.restrict_to_popup();
            discarded = self.queued_utterance_seqs();
            self.pending.clear();
            self.pending_utterances.clear();
            self.first = None;
            self.last = None;
            self.ready.clear();
            self.queue_full = false;
        }
        self.options = Some(normalized);
        let transition = previous_text_mode.and_then(|previous| {
            (previous != normalized.text_mode).then_some(IpaSharingTransition {
                previous,
                current: normalized.text_mode,
                armed: self.armed,
                popup_only: self.popup_only,
                queued_batches: self.ready.len(),
                pending_bytes: self.pending.len(),
                issued_sequence: self.issued,
            })
        });
        (transition, discarded)
    }

    /// Whether one finalized microphone window produces non-empty text under the
    /// active delivery text mode.
    #[must_use]
    pub(crate) fn has_shareable_content(&self, words: &str, ipa: &str) -> bool {
        self.options
            .unwrap_or_default()
            .has_shareable_content(words, ipa)
    }

    pub(crate) fn restrict_to_popup(&mut self) {
        self.popup_only = true;
    }

    #[must_use]
    pub(crate) const fn popup_only(&self) -> bool {
        self.popup_only
    }

    #[must_use]
    pub const fn is_armed(&self) -> bool {
        self.armed
    }

    #[must_use]
    pub const fn queue_full(&self) -> bool {
        self.queue_full
    }

    #[must_use]
    pub fn unsent_batches(&self) -> usize {
        self.ready.len() + usize::from(!self.pending.is_empty())
    }

    #[must_use]
    pub const fn disarm_reason(&self) -> Option<DisarmReason> {
        self.disarm_reason
    }

    #[must_use]
    pub const fn needs_rearm(&self) -> bool {
        self.disarm_reason.is_some()
    }

    const fn continuous(&self) -> bool {
        match self.options {
            Some(options) => options.continuous,
            None => true,
        }
    }

    pub(crate) fn open_popup(&mut self, wall: i64) {
        if self.popup.is_some() {
            let _discarded = self.finish_popup(false);
        }
        self.popup = Some((wall, self.issued));
    }

    /// Whether any pending or queued batch still references `utterance_seq`.
    #[must_use]
    pub(crate) fn contains_utterance(&self, utterance_seq: u64) -> bool {
        self.pending_utterances.contains(&utterance_seq)
            || self
                .ready
                .iter()
                .any(|batch| batch.utterance_seqs.contains(&utterance_seq))
    }

    /// Collect every utterance sequence currently buffered in pending or ready batches.
    #[must_use]
    pub(crate) fn queued_utterance_seqs(&self) -> Vec<u64> {
        let mut seqs = Vec::new();
        for batch in &self.ready {
            for &seq in &batch.utterance_seqs {
                push_utterance_seq(&mut seqs, Some(seq));
            }
        }
        for &seq in &self.pending_utterances {
            push_utterance_seq(&mut seqs, Some(seq));
        }
        seqs
    }

    /// Finish the current popup window. Returns `true` if `commit` was `false` and
    /// unsent Dot text for this popup was actually discarded.
    pub(crate) fn finish_popup(&mut self, commit: bool) -> bool {
        self.finish_popup_tracked(commit).0
    }

    /// Finish the current popup window, returning whether text was discarded and
    /// the utterance sequences discarded by cancelling.
    pub(crate) fn finish_popup_tracked(&mut self, commit: bool) -> (bool, Vec<u64>) {
        let Some((_, floor)) = self.popup.take() else {
            return (false, Vec::new());
        };
        if commit {
            self.flush();
            (false, Vec::new())
        } else {
            let had_pending = !self.pending.is_empty();
            let before = self.ready.len();
            let mut discarded = Vec::new();
            for batch in &self.ready {
                if batch.sequence > floor {
                    for &seq in &batch.utterance_seqs {
                        push_utterance_seq(&mut discarded, Some(seq));
                    }
                }
            }
            for &seq in &self.pending_utterances {
                push_utterance_seq(&mut discarded, Some(seq));
            }
            self.pending.clear();
            self.pending_utterances.clear();
            self.first = None;
            self.last = None;
            self.ready.retain(|batch| batch.sequence <= floor);
            if self.ready.len() < MAX_UNSENT_BATCHES {
                self.queue_full = false;
            }
            (had_pending || self.ready.len() < before, discarded)
        }
    }

    /// Apply the spacing limit even to size-split or close-flushed batches.
    pub(crate) fn due(&mut self, now: Instant) -> Option<TranscriptBatch> {
        if self.options.is_some_and(|options| {
            self.last_sent.is_some_and(|sent| {
                now.saturating_duration_since(sent)
                    < Duration::from_secs(u64::from(options.minimum_gap_secs))
            })
        }) {
            return None;
        }
        if !self.continuous()
            && self.popup.is_some_and(|(_, floor)| {
                self.ready
                    .front()
                    .is_some_and(|batch| batch.sequence > floor)
            })
        {
            return None;
        }
        let batch = self.next_batch()?;
        self.last_sent = Some(now);
        Some(batch)
    }

    /// Refuse to replace a session whose queued batches have not been consumed.
    #[must_use]
    pub fn arm(&mut self, now: Instant, wall_micros: i64) -> bool {
        if self.armed || !self.ready.is_empty() {
            return false;
        }
        *self = Self {
            options: self.options,
            popup: self.popup.map(|(stamp, _)| (stamp, 0)),
            popup_only: !self.continuous(),
            armed: true,
            arm_clock: Some((now, wall_micros)),
            ..Self::default()
        };
        true
    }

    /// Arm live microphone capture while keeping any in-progress replay batches
    /// and monotonic sequence numbering intact.
    #[must_use]
    pub(crate) fn arm_preserving_replay(&mut self, now: Instant, wall_micros: i64) -> bool {
        if self.armed {
            return false;
        }
        self.armed = true;
        self.popup_only = !self.continuous();
        self.arm_clock = Some((now, wall_micros));
        self.disarm_reason = None;
        if let Some((stamp, _)) = self.popup {
            self.popup = Some((stamp, self.issued));
        }
        true
    }

    /// Stop immediately, including any batches the receiver has not taken.
    pub fn cancel(&mut self) {
        let _discarded = self.cancel_returning_utterances();
    }

    /// Stop immediately and return all utterance sequences that were buffered
    /// in pending or ready batches.
    pub(crate) fn cancel_returning_utterances(&mut self) -> Vec<u64> {
        let queued = self.queued_utterance_seqs();
        *self = Self {
            options: self.options,
            popup: self.popup.map(|(stamp, _)| (stamp, 0)),
            ..Self::default()
        };
        queued
    }

    /// Enqueue one explicitly user-approved historical unsent utterance for replay.
    ///
    /// Returns `false` if the bounded unsent queue has no room right now (leaving
    /// batcher state unchanged so the caller can retry once capacity drains) or if
    /// sequence numbers are exhausted.
    pub(crate) fn enqueue_replay_utterance(&mut self, utterance: &ReplayUtterance) -> bool {
        let options = self.options.unwrap_or_default();
        let text = options.annotated(&utterance.words, &utterance.phonemes);
        let text = text.trim();
        if text.is_empty() {
            return true;
        }
        let pending_flush_slots = usize::from(!self.pending.is_empty());
        let replay_batches = Self::count_batches_for("", text);
        let total_needed = pending_flush_slots.saturating_add(replay_batches);
        let available_slots = MAX_UNSENT_BATCHES.saturating_sub(self.ready.len());
        if total_needed > available_slots {
            self.queue_full = true;
            return false;
        }
        let remaining_sequences = u32::MAX - self.issued;
        if u32::try_from(total_needed).is_err_and(|_| true)
            || u32::try_from(total_needed).is_ok_and(|needed| needed > remaining_sequences)
        {
            self.flush();
            self.armed = false;
            self.disarm_reason = Some(DisarmReason::SequenceExhausted);
            return false;
        }
        if !self.pending.is_empty() {
            self.flush();
        }
        self.queue_full = false;
        let mut rest = text;
        while !rest.is_empty() {
            let mut take = MAX_BYTES.min(rest.len());
            while !rest.is_char_boundary(take) {
                take -= 1;
            }
            if take == 0 {
                break;
            }
            let Some(next_sequence) = self.issued.checked_add(1) else {
                self.armed = false;
                self.disarm_reason = Some(DisarmReason::SequenceExhausted);
                return false;
            };
            self.issued = next_sequence;
            self.ready.push_back(TranscriptBatch {
                sequence: next_sequence,
                utterance_seqs: vec![utterance.utterance_seq],
                text: rest[..take].to_owned(),
            });
            rest = &rest[take..];
        }
        // Replayed utterances were approved explicitly and must not be withheld
        // or discarded by an unrelated popup window.
        if let Some((_, floor)) = &mut self.popup {
            *floor = self.issued;
        }
        if self.issued == u32::MAX {
            self.armed = false;
            self.disarm_reason = Some(DisarmReason::SequenceExhausted);
        }
        true
    }

    /// Only complete capture windows strictly after this session armed are eligible.
    /// Local capture uses wall-clock stamps; compare against monotonic time to fail
    /// closed after a substantial clock jump during the shared session.
    pub(crate) fn captured_microphone_window_tracked(
        &mut self,
        now: Instant,
        wall_now_micros: i64,
        capture_start_micros: Option<i64>,
        duration_ms: u64,
        (words, ipa): (&str, &str),
        utterance_seq: Option<u64>,
    ) -> CaptureOutcome {
        let Some((armed_at, armed_wall)) = self.arm_clock else {
            return CaptureOutcome::OutsideWindow;
        };
        let Some(start) = capture_start_micros else {
            return CaptureOutcome::OutsideWindow;
        };
        let wall_elapsed = i128::from(wall_now_micros) - i128::from(armed_wall);
        let mono_elapsed = i128::try_from(now.saturating_duration_since(armed_at).as_micros())
            .unwrap_or(i128::MAX);
        if (wall_elapsed - mono_elapsed).abs() > CLOCK_DISCONTINUITY_MICROS {
            // Clock discontinuity is distinct from queue pressure: disarm and discard unsent text.
            self.cancel();
            self.disarm_reason = Some(DisarmReason::ClockDiscontinuity);
            return CaptureOutcome::Disarmed(DisarmReason::ClockDiscontinuity);
        }
        let end = i128::from(start) + i128::from(duration_ms) * 1_000;
        // Skip the immediate boundary to leave room for capture-clock jitter.
        if i128::from(start) <= i128::from(armed_wall) + ARM_GUARD_MICROS
            || duration_ms == 0
            || end > i128::from(wall_now_micros)
        {
            return CaptureOutcome::OutsideWindow;
        }
        if (!self.continuous() || self.popup_only)
            && !self.popup.is_some_and(|(opened, _)| {
                start >= opened
                    || (end > i128::from(opened)
                        && i128::from(start) >= i128::from(opened) - POPUP_PREROLL_MARGIN_MICROS)
            })
        {
            return CaptureOutcome::OutsideWindow;
        }
        let text = self.options.unwrap_or_default().annotated(words, ipa);
        // An annotated window always fits one event. Seal the previous batch
        // first if joining it would otherwise leave an orphan IPA fragment.
        if matches!(text, std::borrow::Cow::Owned(_))
            && !self.pending.is_empty()
            && self.pending.len() + 1 + text.len() > MAX_BYTES
        {
            self.flush();
        }
        self.microphone_words_tracked(now, &text, utterance_seq)
    }

    #[cfg(test)]
    pub(crate) fn captured_microphone_window(
        &mut self,
        now: Instant,
        wall_now_micros: i64,
        capture_start_micros: Option<i64>,
        duration_ms: u64,
        content: (&str, &str),
    ) -> bool {
        self.captured_microphone_window_tracked(
            now,
            wall_now_micros,
            capture_start_micros,
            duration_ms,
            content,
            None,
        )
        .is_accepted()
    }

    #[cfg(test)]
    pub(crate) fn captured_microphone_words(
        &mut self,
        now: Instant,
        wall: i64,
        start: Option<i64>,
        duration_ms: u64,
        words: &str,
    ) -> bool {
        self.captured_microphone_window(now, wall, start, duration_ms, (words, ""))
    }

    /// Feed finalized microphone content, never display strings or playback.
    /// Returns `CaptureOutcome::QueueFull` when the bounded unsent queue cannot
    /// fit the utterance atomically, or `CaptureOutcome::Disarmed` on sequence exhaustion.
    fn microphone_words_tracked(
        &mut self,
        now: Instant,
        words: &str,
        utterance_seq: Option<u64>,
    ) -> CaptureOutcome {
        self.tick(now);
        if !self.armed {
            return self
                .disarm_reason
                .map_or(CaptureOutcome::OutsideWindow, CaptureOutcome::Disarmed);
        }
        let words = words.trim();
        if words.is_empty() {
            return CaptureOutcome::Accepted;
        }
        let available_slots = MAX_UNSENT_BATCHES.saturating_sub(self.ready.len());
        if available_slots == 0 {
            self.queue_full = true;
            return CaptureOutcome::QueueFull;
        }
        let batches_needed = Self::count_batches_for(&self.pending, words);
        if batches_needed > available_slots {
            self.queue_full = true;
            return CaptureOutcome::QueueFull;
        }
        let remaining_sequences = u32::MAX - self.issued;
        if u32::try_from(batches_needed).is_err_and(|_| true)
            || u32::try_from(batches_needed).is_ok_and(|needed| needed > remaining_sequences)
        {
            self.flush();
            self.armed = false;
            self.disarm_reason = Some(DisarmReason::SequenceExhausted);
            return CaptureOutcome::Disarmed(DisarmReason::SequenceExhausted);
        }
        self.queue_full = false;
        if !self.pending.is_empty() {
            if self.pending.len() == MAX_BYTES {
                self.flush();
            } else {
                self.pending.push('\n');
            }
        }
        let mut rest = words;
        while !rest.is_empty() {
            if !self.armed {
                return self
                    .disarm_reason
                    .map_or(CaptureOutcome::OutsideWindow, CaptureOutcome::Disarmed);
            }
            let mut take = (MAX_BYTES - self.pending.len()).min(rest.len());
            while !rest.is_char_boundary(take) {
                take -= 1;
            }
            if take == 0 {
                self.flush();
                continue;
            }
            self.first.get_or_insert(now);
            self.last = Some(now);
            push_utterance_seq(&mut self.pending_utterances, utterance_seq);
            self.pending.push_str(&rest[..take]);
            rest = &rest[take..];
            if self.pending.len() == MAX_BYTES || !rest.is_empty() {
                self.flush();
            }
        }
        CaptureOutcome::Accepted
    }

    #[cfg(test)]
    fn microphone_words(&mut self, now: Instant, words: &str) -> bool {
        self.microphone_words_tracked(now, words, None)
            .is_accepted()
    }

    fn count_batches_for(pending: &str, words: &str) -> usize {
        let mut current_len = pending.len();
        let mut batches = 0_usize;
        if current_len > 0 {
            if current_len == MAX_BYTES {
                batches += 1;
                current_len = 0;
            } else {
                current_len += 1; // '\n' separator
            }
        }
        let mut rest = words;
        while !rest.is_empty() {
            let mut take = (MAX_BYTES - current_len).min(rest.len());
            while !rest.is_char_boundary(take) {
                take -= 1;
            }
            if take == 0 {
                batches += 1;
                current_len = 0;
                continue;
            }
            current_len += take;
            rest = &rest[take..];
            if current_len == MAX_BYTES || !rest.is_empty() {
                batches += 1;
                current_len = 0;
            }
        }
        if current_len > 0 {
            batches += 1;
        }
        batches
    }

    /// Seal a batch after quiet or maximum age. Call on a monotonic timer.
    pub fn tick(&mut self, now: Instant) {
        let since = |stamp: Option<Instant>| {
            stamp.map_or(Duration::ZERO, |time| now.saturating_duration_since(time))
        };
        let options = self.options.unwrap_or_default();
        if self.armed
            && self.continuous()
            && (since(self.last) >= Duration::from_secs(u64::from(options.quiet_secs))
                || since(self.first) >= Duration::from_secs(u64::from(options.maximum_secs)))
        {
            self.flush();
        }
    }

    pub fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        if self.ready.len() >= MAX_UNSENT_BATCHES {
            self.queue_full = true;
            return;
        }
        let Some(next_sequence) = self.issued.checked_add(1) else {
            self.pending.clear();
            self.pending_utterances.clear();
            self.first = None;
            self.last = None;
            self.armed = false;
            self.disarm_reason = Some(DisarmReason::SequenceExhausted);
            return;
        };
        self.issued = next_sequence;
        self.ready.push_back(TranscriptBatch {
            sequence: next_sequence,
            utterance_seqs: mem::take(&mut self.pending_utterances),
            text: mem::take(&mut self.pending),
        });
        self.first = None;
        self.last = None;
        if self.issued == u32::MAX {
            self.armed = false;
            self.disarm_reason = Some(DisarmReason::SequenceExhausted);
        }
    }

    pub fn next_batch(&mut self) -> Option<TranscriptBatch> {
        let batch = self.ready.pop_front()?;
        if self.ready.len() < MAX_UNSENT_BATCHES {
            self.queue_full = false;
        }
        Some(batch)
    }
}

impl fmt::Debug for TranscriptBatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TranscriptBatcher")
            .field("armed", &self.armed)
            .field("pending_bytes", &self.pending.len())
            .field("ready_count", &self.ready.len())
            .field("issued", &self.issued)
            .field("queue_full", &self.queue_full)
            .field("disarm_reason", &self.disarm_reason)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUIET: Duration = Duration::from_secs(5);

    #[test]
    fn on_close_and_continuous_emit_each_word_once() {
        let mut batcher = TranscriptBatcher::default();
        let now = Instant::now();
        batcher.configure(DeliveryOptions::default());
        assert!(batcher.arm(now, 0));
        batcher.open_popup(0);
        assert!(batcher.microphone_words(now, "one"));
        batcher.tick(now + Duration::from_secs(100));
        assert!(batcher.due(now).is_none());
        assert!(!batcher.finish_popup(true));
        assert_eq!(batcher.due(now).unwrap().text, "one");
        assert!(!batcher.finish_popup(true));
        batcher.open_popup(0);
        assert!(batcher.microphone_words(now, "cancel"));
        assert!(batcher.finish_popup(false));
        assert!(batcher.due(now + Duration::from_secs(4)).is_none());
        batcher.configure(DeliveryOptions {
            continuous: true,
            quiet_secs: 1,
            maximum_secs: 4,
            ..DeliveryOptions::default()
        });
        batcher.open_popup(0);
        assert!(batcher.microphone_words(now, "two"));
        batcher.tick(now + Duration::from_secs(1));
        assert!(batcher.due(now + Duration::from_secs(1)).is_none());
        assert_eq!(
            batcher.due(now + Duration::from_secs(3)).unwrap().text,
            "two"
        );
        assert!(batcher.microphone_words(now + Duration::from_secs(4), "three"));
        assert!(!batcher.finish_popup(true));
        assert_eq!(
            batcher.due(now + Duration::from_secs(6)).unwrap().text,
            "three"
        );
        assert!(batcher.due(now + Duration::from_secs(10)).is_none());
    }

    #[test]
    fn popup_only_ignores_words_before_and_after_while_allowing_preroll() {
        let mut batcher = TranscriptBatcher::default();
        let now = Instant::now();
        batcher.configure(DeliveryOptions::default());
        assert!(batcher.arm(now, 0));
        let capture = |b: &mut TranscriptBatcher, start, duration_ms, text| {
            b.captured_microphone_words(
                now + Duration::from_secs(8),
                8_000_000,
                Some(start),
                duration_ms,
                text,
            )
        };
        assert!(!capture(&mut batcher, 4_000_000, 100, "before popup"));
        batcher.open_popup(5_000_000);
        // Window ending at/before popup open is rejected.
        assert!(!capture(&mut batcher, 4_900_000, 100, "ended at open"));
        // Opening utterance shifted back by 320 ms pre-roll is accepted.
        assert!(capture(&mut batcher, 4_730_000, 500, "immediate"));
        assert!(capture(&mut batcher, 5_300_000, 100, "sample"));
        assert!(!batcher.finish_popup(true));
        assert!(!capture(&mut batcher, 6_000_000, 100, "after close"));
        assert_eq!(batcher.due(now).unwrap().text, "immediate\nsample");
    }

    #[test]
    fn changing_popup_timing_cannot_widen_an_armed_session() {
        let mut batcher = TranscriptBatcher::default();
        let now = Instant::now();
        batcher.configure(DeliveryOptions::default());
        assert!(batcher.arm(now, 0));
        let continuous = DeliveryOptions {
            continuous: true,
            ..DeliveryOptions::default()
        };
        batcher.configure(continuous);
        let capture = |b: &mut TranscriptBatcher| {
            b.captured_microphone_words(
                now + Duration::from_secs(8),
                8_000_000,
                Some(5_000_000),
                100,
                "sample",
            )
        };
        assert!(batcher.popup_only());
        assert!(!capture(&mut batcher));
        batcher.open_popup(4_000_000);
        assert!(capture(&mut batcher));
        assert!(batcher.finish_popup(false));
        assert!(!capture(&mut batcher));
        batcher.cancel();
        assert!(batcher.arm(now, 0));
        assert!(capture(&mut batcher));
        batcher.configure(DeliveryOptions::default());
        batcher.configure(continuous);
        assert!(!capture(&mut batcher));
        batcher.tick(now + Duration::from_secs(20));
        assert!(batcher.next_batch().is_none());
    }

    #[test]
    fn narrowing_discards_queued_speech_even_after_many_batches() {
        let mut batcher = TranscriptBatcher::default();
        let now = Instant::now();
        assert!(batcher.arm(now, 0));
        for _ in 0..15 {
            assert!(batcher.microphone_words(now, "synthetic"));
            batcher.flush();
        }
        assert!(batcher.is_armed());
        assert!(!batcher.needs_rearm());
        batcher.configure(DeliveryOptions::default());
        assert!(batcher.next_batch().is_none());
    }

    #[test]
    fn default_is_off_and_short_utterances_coalesce() {
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        assert!(!batcher.microphone_words(now, "old"));
        assert!(batcher.arm(now, 0));
        assert!(batcher.microphone_words(now, "one"));
        assert!(batcher.microphone_words(now + Duration::from_secs(4), "two"));
        batcher.tick(now + Duration::from_secs(8));
        assert_eq!(batcher.next_batch(), None);
        batcher.tick(now + Duration::from_secs(9));
        assert_eq!(batcher.next_batch().unwrap().text, "one\ntwo");
    }

    #[test]
    fn sustained_input_has_maximum_age_and_cancel_discards_pending() {
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        assert!(batcher.arm(now, 0));
        for second in (0..20).step_by(4) {
            assert!(batcher.microphone_words(now + Duration::from_secs(second), "word"));
        }
        batcher.tick(now + Duration::from_secs(20));
        assert!(batcher.next_batch().is_some());
        assert!(batcher.microphone_words(now + Duration::from_secs(21), "discard"));
        batcher.cancel();
        batcher.tick(now + Duration::from_secs(50));
        assert_eq!(batcher.next_batch(), None);
    }

    #[test]
    fn unicode_splits_without_loss_and_unsent_budget_rejects_atomically_then_recovers() {
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        assert!(batcher.arm(now, 0));
        let source = "a".repeat(MAX_BYTES - 2) + &"🦀".repeat(50);
        assert!(batcher.microphone_words(now, &source));
        batcher.flush();
        let got = std::iter::from_fn(|| batcher.next_batch())
            .map(|batch| {
                assert!(batch.text.len() <= MAX_BYTES);
                batch.text
            })
            .collect::<String>();
        assert_eq!(got, source);

        // Oversized utterance exceeding all unsent slots is rejected atomically without disarming.
        assert!(!batcher.microphone_words(now, &"a".repeat(MAX_BYTES * (MAX_UNSENT_BATCHES + 1))));
        assert!(batcher.queue_full());
        assert!(batcher.is_armed());
        assert!(!batcher.needs_rearm());
        assert_eq!(batcher.next_batch(), None);

        // Normal speech succeeds immediately once it fits in unsent capacity.
        assert!(batcher.microphone_words(now, "recovered"));
        assert!(!batcher.queue_full());
        batcher.flush();
        assert_eq!(batcher.next_batch().unwrap().text, "recovered");
    }

    #[test]
    fn single_opt_in_delivers_nine_ten_eleven_twenty_five_and_long_run() {
        use crate::transcript::TranscriptTextMode;
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        batcher.configure(DeliveryOptions {
            continuous: true,
            quiet_secs: 2,
            maximum_secs: 10,
            minimum_gap_secs: 1,
            paste_on_close: false,
            text_mode: TranscriptTextMode::Words,
        });
        assert!(batcher.arm(now, 0));

        // Prove 9, 10, 11, 25, and 100 messages under a single opt-in with reclaimed capacity.
        let mut clock = now + Duration::from_secs(4);
        let mut wall = 4_000_000_i64;
        for expected_seq in 1..=100_u32 {
            let text = format!("message {expected_seq}");
            assert!(batcher.captured_microphone_words(
                clock,
                wall,
                Some(wall - 200_000),
                150,
                &text,
            ));
            clock += Duration::from_secs(2);
            wall += 2_000_000;
            batcher.tick(clock);
            let batch = batcher.due(clock).expect("batch should be due");
            assert_eq!(batch.sequence, expected_seq);
            assert_eq!(batch.text, text);
            assert!(batcher.is_armed());
            assert!(!batcher.needs_rearm());
            assert!(!batcher.queue_full());
        }
    }

    #[test]
    fn ipa_is_opt_in_atomic_and_dropped_on_cancel_even_across_rearm() {
        use crate::transcript::TranscriptTextMode;
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        for mode in [TranscriptTextMode::Words, TranscriptTextMode::WordsAndIpa] {
            let enabled = mode.includes_ipa();
            batcher.configure(DeliveryOptions {
                continuous: true,
                text_mode: mode,
                ..Default::default()
            });
            assert!(batcher.arm(now, 0));
            let capture = |b: &mut TranscriptBatcher, words: &str, ipa: &str| {
                b.captured_microphone_window(
                    now + Duration::from_secs(6),
                    6_000_000,
                    Some(5_000_000),
                    100,
                    (words, ipa),
                )
            };
            let full = "x".repeat(MAX_BYTES - 3);
            assert!(capture(&mut batcher, &full, ""));
            assert!(capture(&mut batcher, "sun", "sʌn"));
            if enabled {
                let first = batcher.next_batch().unwrap();
                assert_eq!(first.sequence, 1);
                assert_eq!(first.text, full);
                batcher.flush();
                assert_eq!(batcher.next_batch().unwrap().text, "sun\nIPA: sʌn");
            } else {
                batcher.flush();
                let joined: String = std::iter::from_fn(|| batcher.next_batch())
                    .map(|b| b.text)
                    .collect();
                assert_eq!(joined, format!("{full}\nsun"));
            }
            assert!(capture(&mut batcher, "", "never alone"));
            assert!(capture(
                &mut batcher,
                "only words",
                &"ʃ".repeat(MAX_BYTES / 2)
            ));
            batcher.flush();
            assert_eq!(batcher.next_batch().unwrap().text, "only words");
            assert!(batcher.next_batch().is_none());
            assert!(capture(&mut batcher, "discard", "dɪs"));
            batcher.cancel();
            assert!(!capture(&mut batcher, "late", "leɪt"));
            assert!(batcher.arm(now + Duration::from_secs(6), 6_000_000));
            assert!(!capture(&mut batcher, "late", "leɪt"));
            assert!(batcher.captured_microphone_window(
                now + Duration::from_secs(12),
                12_000_000,
                Some(11_000_000),
                100,
                ("new", "nuː")
            ));
            batcher.flush();
            let first = batcher.next_batch().unwrap();
            assert_eq!(first.sequence, 1);
            assert_eq!(first.text, if enabled { "new\nIPA: nuː" } else { "new" });
            batcher.cancel();
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "keep one deterministic batch timeline beside its expected payloads"
    )]
    fn toggling_ipa_while_armed_applies_immediately_and_preserves_queued_payloads_verbatim() {
        use crate::transcript::TranscriptTextMode;
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        let mut options = DeliveryOptions {
            continuous: true,
            text_mode: TranscriptTextMode::Words,
            quiet_secs: 2,
            maximum_secs: 10,
            minimum_gap_secs: 1,
            paste_on_close: false,
        };
        // Initial baseline configuration while disarmed must not emit a spurious transition.
        assert_eq!(batcher.configure(options), None);
        assert!(batcher.arm(now, 0));

        // Capture utterance 1 with Words only and leave it sealed in the ready queue.
        assert!(batcher.captured_microphone_window(
            now + Duration::from_secs(5),
            5_000_000,
            Some(4_500_000),
            200,
            ("queued plain", "pleɪn"),
        ));
        batcher.flush();
        // Capture utterance 2 with Words only and leave it unflushed in pending.
        assert!(batcher.captured_microphone_window(
            now + Duration::from_secs(6),
            6_000_000,
            Some(5_500_000),
            200,
            ("pending plain", "pɛndɪŋ"),
        ));

        // Switch Words -> WordsAndIpa while armed.
        options.text_mode = TranscriptTextMode::WordsAndIpa;
        let to_words_and_ipa = batcher
            .configure(options)
            .expect("words->words+ipa transition should be reported");
        assert_eq!(to_words_and_ipa.label(), "words->words+ipa");
        assert_eq!(to_words_and_ipa.previous, TranscriptTextMode::Words);
        assert_eq!(to_words_and_ipa.current, TranscriptTextMode::WordsAndIpa);
        assert!(to_words_and_ipa.armed);
        assert!(!to_words_and_ipa.popup_only);
        assert_eq!(to_words_and_ipa.queued_batches, 1);
        assert_eq!(to_words_and_ipa.pending_bytes, "pending plain".len());
        assert_eq!(to_words_and_ipa.issued_sequence, 1);
        // Repeating configure with the same options emits no duplicate transition.
        assert_eq!(batcher.configure(options), None);

        // Subsequent utterance 3 immediately includes IPA while utterance 2 stays plain.
        assert!(batcher.captured_microphone_window(
            now + Duration::from_secs(7),
            7_000_000,
            Some(6_500_000),
            200,
            ("live ipa", "aɪpiːeɪ"),
        ));
        batcher.flush();

        // Capture utterance 4 with Words + IPA and seal it before switching to IPA only.
        assert!(batcher.captured_microphone_window(
            now + Duration::from_secs(8),
            8_000_000,
            Some(7_500_000),
            200,
            ("queued ipa", "kjuːd"),
        ));
        batcher.flush();

        // Switch WordsAndIpa -> IpaOnly while armed.
        options.text_mode = TranscriptTextMode::IpaOnly;
        let to_ipa_only = batcher
            .configure(options)
            .expect("words+ipa->ipa transition should be reported");
        assert_eq!(to_ipa_only.label(), "words+ipa->ipa");
        assert_eq!(to_ipa_only.previous, TranscriptTextMode::WordsAndIpa);
        assert_eq!(to_ipa_only.current, TranscriptTextMode::IpaOnly);
        assert!(to_ipa_only.armed);
        assert_eq!(to_ipa_only.queued_batches, 3);
        assert_eq!(to_ipa_only.pending_bytes, 0);
        assert_eq!(to_ipa_only.issued_sequence, 3);

        // Subsequent utterance 5 immediately emits IPA only without English words.
        assert!(batcher.captured_microphone_window(
            now + Duration::from_secs(9),
            9_000_000,
            Some(8_500_000),
            200,
            ("never leak these words", "oʊnli aɪpiːeɪ"),
        ));
        // Phonemes-only recognition window (empty words) is also emitted in IpaOnly mode.
        assert!(batcher.captured_microphone_window(
            now + Duration::from_secs(10),
            10_000_000,
            Some(9_500_000),
            200,
            ("", "foʊniːmz"),
        ));
        // Words-only recognition window (empty phonemes) emits nothing and never leaks words.
        assert!(batcher.captured_microphone_window(
            now + Duration::from_secs(11),
            11_000_000,
            Some(10_500_000),
            200,
            ("words without phonemes", ""),
        ));
        batcher.flush();

        // Switch IpaOnly -> Words while armed.
        options.text_mode = TranscriptTextMode::Words;
        let to_words = batcher
            .configure(options)
            .expect("ipa->words transition should be reported");
        assert_eq!(to_words.label(), "ipa->words");
        assert_eq!(to_words.previous, TranscriptTextMode::IpaOnly);
        assert_eq!(to_words.current, TranscriptTextMode::Words);

        // Subsequent utterance 6 immediately emits English words only.
        assert!(batcher.captured_microphone_window(
            now + Duration::from_secs(12),
            12_000_000,
            Some(11_500_000),
            200,
            ("back to plain", "bæk"),
        ));
        batcher.flush();

        // Drain every queued batch and verify verbatim preservation across all transitions.
        let drained: Vec<_> = std::iter::from_fn(|| batcher.next_batch())
            .map(|batch| (batch.sequence, batch.text))
            .collect();
        assert_eq!(
            drained,
            vec![
                (1, "queued plain".to_owned()),
                (2, "pending plain\nlive ipa\nIPA: aɪpiːeɪ".to_owned()),
                (3, "queued ipa\nIPA: kjuːd".to_owned()),
                (4, "/oʊnli aɪpiːeɪ/\n/foʊniːmz/".to_owned()),
                (5, "back to plain".to_owned()),
            ]
        );
    }

    #[test]
    fn toggling_ipa_while_armed_in_popup_mode_preserves_popup_window_and_applies_live() {
        use crate::transcript::TranscriptTextMode;
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        let mut options = DeliveryOptions {
            continuous: false,
            text_mode: TranscriptTextMode::Words,
            ..DeliveryOptions::default()
        };
        assert_eq!(batcher.configure(options), None);
        assert!(batcher.arm(now, 0));
        assert!(batcher.popup_only());
        batcher.open_popup(4_000_000);

        assert!(batcher.captured_microphone_window(
            now + Duration::from_secs(5),
            5_000_000,
            Some(4_500_000),
            200,
            ("first phrase", "fɜːst"),
        ));

        options.text_mode = TranscriptTextMode::IpaOnly;
        let transition = batcher
            .configure(options)
            .expect("words->ipa in popup mode should emit transition");
        assert_eq!(transition.previous, TranscriptTextMode::Words);
        assert_eq!(transition.current, TranscriptTextMode::IpaOnly);
        assert!(transition.armed && transition.popup_only);

        assert!(batcher.captured_microphone_window(
            now + Duration::from_secs(6),
            6_000_000,
            Some(5_500_000),
            200,
            ("second phrase", "sɛkənd"),
        ));
        assert!(!batcher.finish_popup(true));
        let delivered = batcher.due(now + Duration::from_secs(6)).unwrap();
        assert_eq!(delivered.text, "first phrase\n/sɛkənd/");
    }

    #[test]
    fn stalled_delivery_bounds_unsent_queue_and_recovers_as_batches_drain() {
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        assert!(batcher.arm(now, 0));

        for seq in 1..=u32::try_from(MAX_UNSENT_BATCHES).unwrap() {
            assert!(batcher.microphone_words(now, &format!("queued {seq}")));
            batcher.flush();
        }
        assert!(!batcher.queue_full());
        // Next utterance hits the bounded unsent queue while delivery is stalled.
        assert!(!batcher.microphone_words(now, "overflow while stalled"));
        assert!(batcher.queue_full());
        assert!(batcher.is_armed());
        assert!(!batcher.needs_rearm());

        // Drain 5 batches and verify capacity recovers with monotonic sequence continuation.
        for seq in 1..=5_u32 {
            let drained = batcher.next_batch().unwrap();
            assert_eq!(drained.sequence, seq);
        }
        assert!(!batcher.queue_full());
        assert!(batcher.microphone_words(now, "after recovery"));
        batcher.flush();
        let mut last_seq = 5_u32;
        while let Some(batch) = batcher.next_batch() {
            last_seq += 1;
            assert_eq!(batch.sequence, last_seq);
        }
        assert_eq!(last_seq, u32::try_from(MAX_UNSENT_BATCHES + 1).unwrap());
    }

    #[test]
    fn multiple_popup_cycles_preserve_monotonic_sequence_and_cancel_at_boundary() {
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        batcher.configure(DeliveryOptions {
            continuous: false,
            minimum_gap_secs: 1,
            ..DeliveryOptions::default()
        });
        assert!(batcher.arm(now, 0));
        let mut clock = now + Duration::from_secs(5);
        let mut wall = 5_000_000_i64;

        // 12 popup cycles, cancelling cycle 6 and verifying cycles 10, 11, 12 keep flowing.
        let mut delivered = Vec::new();
        for cycle in 1..=12_u32 {
            batcher.open_popup(wall);
            clock += Duration::from_secs(1);
            wall += 1_000_000;
            assert!(batcher.captured_microphone_words(
                clock,
                wall,
                Some(wall - 200_000),
                150,
                &format!("popup {cycle}"),
            ));
            let commit = cycle != 6;
            let discarded = batcher.finish_popup(commit);
            assert_eq!(discarded, !commit);
            if let Some(batch) = batcher.due(clock) {
                delivered.push((batch.sequence, batch.text));
            }
            clock += Duration::from_secs(1);
            wall += 1_000_000;
        }
        assert_eq!(delivered.len(), 11);
        assert_eq!(delivered[8], (9, "popup 10".to_owned()));
        assert_eq!(delivered[9], (10, "popup 11".to_owned()));
        assert_eq!(delivered[10], (11, "popup 12".to_owned()));
        assert!(delivered.iter().all(|(_, text)| text != "popup 6"));
    }

    #[test]
    fn sequence_exhaustion_stops_cleanly_without_panicking() {
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        assert!(batcher.arm(now, 0));
        batcher.issued = u32::MAX - 1;
        assert!(batcher.microphone_words(now, "final valid"));
        batcher.flush();
        assert_eq!(batcher.next_batch().unwrap().sequence, u32::MAX);
        assert!(!batcher.is_armed());
        assert_eq!(
            batcher.disarm_reason(),
            Some(DisarmReason::SequenceExhausted)
        );
        assert!(!batcher.microphone_words(now, "after max"));
    }

    #[test]
    fn completion_after_arming_does_not_release_earlier_capture() {
        let first = Instant::now();
        let second = first + Duration::from_secs(2);
        let mut batcher = TranscriptBatcher::default();
        assert!(batcher.arm(first, 1_000_000));
        batcher.cancel();
        assert!(batcher.arm(second, 3_000_000));
        let complete = second + Duration::from_secs(6);
        assert!(!batcher.captured_microphone_words(
            complete,
            9_000_000,
            Some(1_200_000),
            200,
            "previous arming"
        ));
        assert!(!batcher.captured_microphone_words(
            complete,
            9_000_000,
            Some(2_900_000),
            250,
            "straddles arm"
        ));
        assert!(!batcher.captured_microphone_words(
            complete,
            9_000_000,
            None,
            200,
            "unknown origin"
        ));
        assert!(!batcher.captured_microphone_words(
            complete,
            9_000_000,
            Some(3_050_000),
            200,
            "boundary jitter"
        ));
        assert!(!batcher.captured_microphone_words(
            complete,
            9_000_000,
            Some(8_950_000),
            200,
            "impossible end"
        ));
        assert!(batcher.captured_microphone_words(
            complete,
            9_000_000,
            Some(6_900_000),
            200,
            "eligible mic words"
        ));
        batcher.tick(complete + QUIET);
        assert_eq!(batcher.next_batch().unwrap().text, "eligible mic words");
        assert_eq!(batcher.next_batch(), None);
    }

    #[test]
    fn clock_jump_disarms_while_ordinary_jitter_does_not() {
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        assert!(batcher.arm(now, 1_000_000));
        let later = now + Duration::from_secs(6);
        // 250 ms wall-clock jitter (e.g. W32Time slew) does NOT falsely disarm.
        assert!(batcher.captured_microphone_words(
            later,
            7_250_000,
            Some(6_000_000),
            100,
            "jitter ok"
        ));
        assert!(batcher.is_armed());
        // A genuine 23-second clock jump disarms and discards unsent words.
        assert!(!batcher.captured_microphone_words(
            later,
            30_000_000,
            Some(20_000_000),
            100,
            "clock jump"
        ));
        assert!(!batcher.is_armed());
        assert_eq!(
            batcher.disarm_reason(),
            Some(DisarmReason::ClockDiscontinuity)
        );
        batcher.tick(later + QUIET);
        assert_eq!(batcher.next_batch(), None);
    }

    #[test]
    fn capture_window_must_start_after_the_arming_guard() {
        let start = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        assert!(batcher.arm(start, 1_000_000));
        let complete = start + Duration::from_secs(6);
        assert!(!batcher.captured_microphone_words(
            complete,
            7_000_000,
            Some(1_600_000),
            200,
            "early"
        ));
        assert!(!batcher.captured_microphone_words(
            complete,
            7_000_000,
            Some(4_200_000),
            700,
            "crossing"
        ));
        assert!(batcher.captured_microphone_words(
            complete,
            7_000_000,
            Some(5_200_000),
            200,
            "ready"
        ));
        batcher.tick(complete + QUIET);
        assert_eq!(batcher.next_batch().unwrap().text, "ready");
        assert!(batcher.next_batch().is_none());
    }

    #[test]
    fn tracks_utterance_sequences_across_coalescing_splits_and_replay() {
        use crate::transcript::TranscriptTextMode;
        let now = Instant::now();
        let mut batcher = TranscriptBatcher::default();
        batcher.configure(DeliveryOptions {
            continuous: true,
            text_mode: TranscriptTextMode::WordsAndIpa,
            minimum_gap_secs: 1,
            ..DeliveryOptions::default()
        });
        assert!(batcher.arm(now, 0));

        // Utterances 1 and 2 coalesce into a single batch carrying both sequence IDs.
        assert_eq!(
            batcher.captured_microphone_window_tracked(
                now + Duration::from_secs(5),
                5_000_000,
                Some(4_500_000),
                200,
                ("one", "wʌn"),
                Some(1),
            ),
            CaptureOutcome::Accepted
        );
        assert_eq!(
            batcher.captured_microphone_window_tracked(
                now + Duration::from_secs(6),
                6_000_000,
                Some(5_500_000),
                200,
                ("two", "tuː"),
                Some(2),
            ),
            CaptureOutcome::Accepted
        );
        assert!(batcher.contains_utterance(1));
        assert!(batcher.contains_utterance(2));
        batcher.flush();
        let first = batcher.next_batch().unwrap();
        assert_eq!(first.utterance_seqs, vec![1, 2]);
        assert!(!batcher.contains_utterance(1));

        // A large utterance #3 splits across multiple batches; contains_utterance stays true until last chunk pops.
        let large = "w".repeat(MAX_BYTES + 40);
        assert_eq!(
            batcher.captured_microphone_window_tracked(
                now + Duration::from_secs(7),
                7_000_000,
                Some(6_500_000),
                200,
                (&large, ""),
                Some(3),
            ),
            CaptureOutcome::Accepted
        );
        batcher.flush();
        let part_one = batcher.next_batch().unwrap();
        assert_eq!(part_one.utterance_seqs, vec![3]);
        assert!(batcher.contains_utterance(3));
        let part_two = batcher.next_batch().unwrap();
        assert_eq!(part_two.utterance_seqs, vec![3]);
        assert!(!batcher.contains_utterance(3));

        // Explicit replay works even while disarmed, honors text_mode, and preserves utterance_seqs.
        batcher.cancel();
        assert!(!batcher.is_armed());
        assert!(batcher.enqueue_replay_utterance(&ReplayUtterance {
            utterance_seq: 42,
            words: "missed phrase".into(),
            phonemes: "mɪst".into(),
        }));
        let replayed = batcher.next_batch().unwrap();
        assert_eq!(replayed.sequence, 1);
        assert_eq!(replayed.utterance_seqs, vec![42]);
        assert_eq!(replayed.text, "missed phrase\nIPA: mɪst");

        // Replay in IpaOnly mode emits IPA without English words.
        batcher.configure(DeliveryOptions {
            continuous: true,
            text_mode: TranscriptTextMode::IpaOnly,
            minimum_gap_secs: 1,
            ..DeliveryOptions::default()
        });
        assert!(batcher.enqueue_replay_utterance(&ReplayUtterance {
            utterance_seq: 43,
            words: "hidden english".into(),
            phonemes: "hɪdən".into(),
        }));
        let replayed_ipa = batcher.next_batch().unwrap();
        assert_eq!(replayed_ipa.sequence, 2);
        assert_eq!(replayed_ipa.utterance_seqs, vec![43]);
        assert_eq!(replayed_ipa.text, "/hɪdən/");
    }
}
