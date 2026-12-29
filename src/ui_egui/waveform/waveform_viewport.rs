//! Rolling time-to-X projection and world-time stable bin grouping for live waveforms.

use super::WaveformEnvelopePoint;
use crate::live_microphone::telemetry::WAVEFORM_BIN_DURATION;
use crate::ui_egui::session::WaveformBin;
use std::mem::take;
use std::time::Duration;
use std::time::Instant;

/// Rolling time-window projection mapping monotonic audio timestamps onto a
/// horizontal pixel span `[left_x, left_x + width]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WaveformViewport {
    left_x: f32,
    width: f32,
    window_secs: f32,
    display_now: Instant,
}

impl WaveformViewport {
    /// Small display lag absorbs telemetry batching and OS wakeup jitter so the
    /// right edge of the rolling waveform never stalls waiting for a packet.
    pub(crate) const DISPLAY_LAG: Duration = Duration::from_millis(35);
    /// Construct a projection directly from an already-resolved display instant.
    #[must_use]
    pub(crate) fn new(left_x: f32, width: f32, window_secs: f32, display_now: Instant) -> Self {
        let safe_width = if width.is_finite() {
            width.max(1.0)
        } else {
            1.0
        };
        let safe_window = if window_secs.is_finite() {
            window_secs.max(0.01)
        } else {
            1.0
        };
        Self {
            left_x,
            width: safe_width,
            window_secs: safe_window,
            display_now,
        }
    }

    /// Resolve the display clock for a live or frozen waveform and construct its projection.
    ///
    /// While `is_live` is `true`, the right edge trails `now` by [`Self::DISPLAY_LAG`]
    /// so freshly arrived bins glide smoothly into view. While idle or draining, the
    /// viewport freezes on the latest waveform bin (or `fallback_at`).
    #[must_use]
    pub(crate) fn from_clock(
        left_x: f32,
        width: f32,
        window_secs: f32,
        bins: &[WaveformBin],
        fallback_at: Option<Instant>,
        is_live: bool,
        now: Instant,
    ) -> Option<Self> {
        let display_now = Self::display_now_for(bins, fallback_at, is_live, now)?;
        Some(Self::new(left_x, width, window_secs, display_now))
    }

    /// Resolve the effective right-edge instant for live scrolling or idle freeze.
    #[must_use]
    pub(crate) fn display_now_for(
        bins: &[WaveformBin],
        fallback_at: Option<Instant>,
        is_live: bool,
        now: Instant,
    ) -> Option<Instant> {
        if is_live {
            Some(now.checked_sub(Self::DISPLAY_LAG).unwrap_or(now))
        } else {
            bins.last().map(|bin| bin.at).or(fallback_at)
        }
    }

    /// Right-edge X coordinate (`left_x + width`).
    #[must_use]
    pub(crate) fn right_x(self) -> f32 {
        self.left_x + self.width
    }

    /// Horizontal pixels traveled per second of audio time.
    #[must_use]
    pub(crate) fn px_per_sec(self) -> f32 {
        self.width / self.window_secs
    }

    /// Map a monotonic sample instant to its continuous floating-point X coordinate.
    #[must_use]
    pub(crate) fn time_to_x(self, at: Instant) -> f32 {
        let px_per_sec = self.px_per_sec();
        let right = self.right_x();
        if self.display_now >= at {
            let age_secs = self.display_now.duration_since(at).as_secs_f32();
            right - age_secs * px_per_sec
        } else {
            let lead_secs = at.duration_since(self.display_now).as_secs_f32();
            right + lead_secs * px_per_sec
        }
    }

    /// Choose a power-of-two bin stride based solely on viewport width and time
    /// window so world-time grouping (`bin.id / stride`) stays invariant across
    /// frames (zero shimmer).
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "positive clamped bin stride always fits in 1..=64 u64"
    )]
    pub(crate) fn stable_bin_stride(self) -> u64 {
        let bins_in_window = self.window_secs / WAVEFORM_BIN_DURATION.as_secs_f32();
        let target = ((bins_in_window / self.width) * 1.5)
            .round()
            .clamp(1.0, 64.0) as u64;
        target.next_power_of_two().min(64)
    }

    /// Group dense 5 ms [`WaveformBin`]s into world-time stable envelope runs
    /// using [`Self::stable_bin_stride`].
    #[must_use]
    pub(crate) fn envelope_runs(
        self,
        bins: &[WaveformBin],
        margin_px: f32,
    ) -> Vec<Vec<WaveformEnvelopePoint>> {
        self.envelope_runs_with_stride(bins, self.stable_bin_stride(), margin_px)
    }

    /// Group [`WaveformBin`]s into continuous envelope runs using an explicit
    /// power-of-two `stride`, splitting across capture pauses.
    #[must_use]
    pub(crate) fn envelope_runs_with_stride(
        self,
        bins: &[WaveformBin],
        stride: u64,
        margin_px: f32,
    ) -> Vec<Vec<WaveformEnvelopePoint>> {
        if bins.is_empty() {
            return Vec::new();
        }
        let stride = stride.max(1);
        let stride_u32 = u32::try_from(stride).unwrap_or(1);
        let group_span = WAVEFORM_BIN_DURATION.saturating_mul(stride_u32);
        let half_group_offset =
            WAVEFORM_BIN_DURATION.saturating_mul(stride_u32.saturating_sub(1)) / 2;
        let margin = margin_px.max(0.0);
        let min_x = self.left_x - margin;
        let max_x = self.right_x() + margin;
        let gap_threshold = group_span.saturating_mul(4);

        // Skip bins far older than the visible left edge plus margin and two full
        // groups so shorter windows (like the 4.5 s overlay) do not scan 15 s of history
        // while keeping every boundary group completely intact.
        let left_margin_secs =
            f64::from(self.window_secs) + f64::from(margin) / f64::from(self.px_per_sec());
        let cull_span = Duration::try_from_secs_f64(left_margin_secs)
            .unwrap_or(Duration::MAX)
            .saturating_add(group_span.saturating_mul(2));
        let min_bin_at = self.display_now.checked_sub(cull_span);

        let mut runs: Vec<Vec<WaveformEnvelopePoint>> = Vec::new();
        let mut current: Vec<WaveformEnvelopePoint> = Vec::new();
        let mut prev_at: Option<Instant> = None;

        let mut flush_group = |center_at: Instant, peak: f32| {
            let x = self.time_to_x(center_at);
            if x < min_x || x > max_x {
                if !current.is_empty() {
                    runs.push(take(&mut current));
                }
                prev_at = None;
                return;
            }
            let has_gap = prev_at.is_some_and(|prev| {
                center_at
                    .checked_duration_since(prev)
                    .is_none_or(|gap| gap > gap_threshold)
            });
            if has_gap && !current.is_empty() {
                runs.push(take(&mut current));
            }
            current.push(WaveformEnvelopePoint { x, peak });
            prev_at = Some(center_at);
        };

        let mut pending: Option<(u64, Instant, f32)> = None;
        for &bin in bins {
            if let Some(cutoff) = min_bin_at
                && bin.at < cutoff
            {
                continue;
            }
            let group_id = bin.id / stride;
            let offset_in_group = u32::try_from(bin.id % stride).unwrap_or(0);
            let group_start = bin
                .at
                .checked_sub(WAVEFORM_BIN_DURATION.saturating_mul(offset_in_group))
                .unwrap_or(bin.at);
            let center_at = group_start + half_group_offset;
            if let Some((last_group_id, last_center_at, last_peak)) = &mut pending
                && *last_group_id == group_id
                && center_at
                    .checked_duration_since(*last_center_at)
                    .is_none_or(|gap| gap <= gap_threshold)
            {
                *last_peak = last_peak.max(bin.peak.abs());
            } else if let Some((_, prev_center, prev_peak)) =
                pending.replace((group_id, center_at, bin.peak.abs()))
            {
                flush_group(prev_center, prev_peak);
            }
        }
        if let Some((_, prev_center, prev_peak)) = pending {
            flush_group(prev_center, prev_peak);
        }
        if !current.is_empty() {
            runs.push(current);
        }
        runs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_bins(base: Instant, count: u64, spike_id: u64) -> Vec<WaveformBin> {
        (0..count)
            .map(|id| WaveformBin {
                id,
                at: base + WAVEFORM_BIN_DURATION.saturating_mul(u32::try_from(id).unwrap()),
                peak: if id == spike_id {
                    0.92
                } else if id % 7 == 0 {
                    0.35
                } else {
                    0.12
                },
            })
            .collect()
    }

    #[test]
    fn time_to_x_advances_smoothly_at_subpixel_intervals_without_jumping() {
        let base = Instant::now();
        // 1500 px / 15 s = 100 px/s -> 8 ms frame shifts by exactly 0.8 px.
        let v0 = WaveformViewport::new(100.0, 1_500.0, 15.0, base + Duration::from_secs(1));
        let v1 = WaveformViewport::new(100.0, 1_500.0, 15.0, base + Duration::from_millis(1_008));
        let shift = v0.time_to_x(base) - v1.time_to_x(base);
        assert!(
            (shift - 0.8).abs() < 0.01,
            "expected smooth 0.8 px shift per 8 ms frame, got {shift}"
        );
    }

    #[test]
    fn stable_envelope_grouping_translates_monotonically_with_invariant_peaks_across_16ms_frames() {
        let base = Instant::now();
        let bins = synthetic_bins(base, 240, 113);
        let width = 406.0;
        let window_secs = 4.5;
        let expected_dx = 0.016 * (width / window_secs);

        let v0 = WaveformViewport::from_clock(
            12.0,
            width,
            window_secs,
            &bins,
            None,
            true,
            base + Duration::from_millis(1_400),
        )
        .unwrap();
        let mut prev = v0.envelope_runs(&bins, 40.0);
        assert_eq!(prev.len(), 1);
        assert!(prev[0].len() > 10);

        for frame in 1..=12_u64 {
            let now = base + Duration::from_millis(1_400 + frame * 16);
            let viewport =
                WaveformViewport::from_clock(12.0, width, window_secs, &bins, None, true, now)
                    .unwrap();
            let curr = viewport.envelope_runs(&bins, 40.0);
            assert_eq!(curr.len(), 1);
            assert_eq!(curr[0].len(), prev[0].len());
            for (before, after) in prev[0].iter().zip(curr[0].iter()) {
                assert!(
                    (before.peak - after.peak).abs() < f32::EPSILON,
                    "frame {frame}: grouped peak must stay identical across sub-bin shifts"
                );
                let dx = before.x - after.x;
                assert!(
                    (dx - expected_dx).abs() < 0.002,
                    "frame {frame}: expected uniform shift {expected_dx}, got {dx}"
                );
            }
            prev = curr;
        }
    }

    #[test]
    fn display_lag_keeps_leading_bins_ready_at_the_right_edge() {
        let base = Instant::now();
        let bins = synthetic_bins(base, 100, 95);
        // Latest bin is at base + 495 ms; at now = base + 500 ms, display_now = base + 465 ms.
        let viewport = WaveformViewport::from_clock(
            0.0,
            406.0,
            4.5,
            &bins,
            None,
            true,
            base + Duration::from_millis(500),
        )
        .unwrap();
        let runs = viewport.envelope_runs(&bins, 40.0);
        assert_eq!(runs.len(), 1);
        let newest_x = runs[0].last().unwrap().x;
        assert!(
            newest_x > viewport.right_x(),
            "buffered bins within WAVEFORM_DISPLAY_LAG must extend past right edge ({newest_x} <= {})",
            viewport.right_x()
        );
    }

    #[test]
    fn viewport_freezes_at_last_sample_when_idle_and_splits_across_pauses() {
        let base = Instant::now();
        let bins = vec![
            WaveformBin {
                id: 0,
                at: base,
                peak: 0.4,
            },
            WaveformBin {
                id: 1,
                at: base + Duration::from_millis(5),
                peak: 0.5,
            },
            WaveformBin {
                id: 2,
                at: base + Duration::from_secs(2),
                peak: 0.6,
            },
            WaveformBin {
                id: 3,
                at: base + Duration::from_millis(2_005),
                peak: 0.7,
            },
        ];
        let idle_now =
            WaveformViewport::display_now_for(&bins, None, false, base + Duration::from_secs(10));
        assert_eq!(idle_now, Some(base + Duration::from_millis(2_005)));

        let viewport = WaveformViewport::new(0.0, 1_500.0, 15.0, idle_now.unwrap());
        let runs = viewport.envelope_runs_with_stride(&bins, 1, 40.0);
        assert_eq!(runs.len(), 2, "a 2-second pause must split into two runs");
    }

    #[test]
    fn culling_old_history_preserves_every_visible_group_in_short_overlay_window() {
        let base = Instant::now();
        // 15 seconds of 5 ms bins = 3,000 bins (full Studio history).
        let bins = synthetic_bins(base, 3_000, 2_500);
        let now = base + Duration::from_secs(15);
        let viewport =
            WaveformViewport::from_clock(0.0, 406.0, 4.5, &bins, None, true, now).unwrap();
        let runs = viewport.envelope_runs(&bins, 40.0);
        assert_eq!(runs.len(), 1);
        // The spike at id=2500 is at 12.5 s (age 2.465 s inside the 4.5 s window).
        let spike_point = runs[0]
            .iter()
            .find(|pt| (pt.peak - 0.92).abs() < f32::EPSILON)
            .expect("spike inside 4.5 s window must remain intact after culling old bins");
        assert!(spike_point.x > 0.0 && spike_point.x < 406.0);
        // First visible point should extend smoothly to or past the left clip boundary.
        assert!(runs[0].first().unwrap().x <= 0.0);
    }
}
