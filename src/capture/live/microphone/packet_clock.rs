//! Translate WASAPI's first-frame QPC to the same monotonic clock as F23.
//! No wall time or consumer-side delivery time participates in this cut.
use super::ClockInstant;
use std::time::Duration;
use std::time::Instant;

pub(super) struct PacketClock<T> {
    previous: Option<(T, Instant)>,
}

impl<T> Default for PacketClock<T> {
    fn default() -> Self {
        Self { previous: None }
    }
}

impl<T: ClockInstant> PacketClock<T> {
    pub(super) fn first_frame(
        &mut self,
        captured: T,
        callback: T,
        frames: u32,
        rate: u32,
        arrived: Instant,
    ) -> Instant {
        // The IAudioClock callback stamp can be zero or lag capture.
        // Packet duration still gives an upper bound on the first frame.
        let span = Duration::from_secs_f64(f64::from(frames) / f64::from(rate));
        let age = callback
            .elapsed_since(captured)
            .filter(|d| *d <= Duration::from_secs(5))
            .unwrap_or_default()
            .max(span);
        let latest = arrived.checked_sub(age).unwrap_or(arrived);
        // Preserve hardware spacing through delayed callbacks. Re-anchor
        // after a reset, stuck counter, or a discontinuity beyond the queue.
        let at = self
            .previous
            .and_then(|(prev, start)| {
                let delta = captured.elapsed_since(prev)?;
                if delta.is_zero() {
                    return None;
                }
                let candidate = start.checked_add(delta)?;
                (latest.saturating_duration_since(candidate) <= Duration::from_secs(5))
                    .then_some(candidate.min(latest))
            })
            .unwrap_or(latest);
        if frames != 0 {
            self.previous = Some((captured, at));
        }
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl ClockInstant for Duration {
        fn elapsed_since(self, earlier: Self) -> Option<Duration> {
            self.checked_sub(earlier)
        }
    }

    #[test]
    fn a_late_publication_does_not_make_old_microphone_frames_new() {
        let ms = Duration::from_millis;
        let start = Instant::now();
        let mut clock = PacketClock::default();
        let packet = |clock: &mut PacketClock<Duration>, capture, callback, arrival| {
            clock.first_frame(ms(capture), ms(callback), 160, 16_000, start + ms(arrival))
        };
        assert_eq!(packet(&mut clock, 500, 0, 10), start);
        assert_eq!(packet(&mut clock, 510, 509, 720), start + ms(10));
        assert_eq!(packet(&mut clock, 520, 530, 721), start + ms(20));
        assert_eq!(packet(&mut clock, 0, 0, 740), start + ms(730));
        assert_eq!(packet(&mut clock, 0, 0, 750), start + ms(740));
        assert_eq!(packet(&mut clock, 30, 55, 770), start + ms(745));
    }
}
