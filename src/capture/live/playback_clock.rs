use chrono::DateTime;
use chrono::TimeDelta;
use chrono::Utc;
use eyre::Result;
use eyre::ensure;
use std::time::Instant;
use windows::Win32::System::Performance::QueryPerformanceCounter;
use windows::Win32::System::Performance::QueryPerformanceFrequency;

/// Correlates the common system counter used by WASAPI with a fixed UTC anchor.
pub(super) struct PlaybackClock {
    qpc_100ns: i128,
    instant: Instant,
    utc: DateTime<Utc>,
}

impl PlaybackClock {
    pub(super) fn new() -> Result<Self> {
        let mut frequency = 0;
        // Safety: the frequency is written to a valid pointer on this stack.
        unsafe { QueryPerformanceFrequency(&raw mut frequency) }?;
        ensure!(
            frequency > 0,
            "invalid Windows performance counter frequency"
        );
        let mut counter = 0;
        // Safety: the counter is written to a valid pointer on this stack.
        unsafe { QueryPerformanceCounter(&raw mut counter) }?;
        let utc = Utc::now();
        let instant = Instant::now();
        let qpc_100ns = i128::from(counter) * 10_000_000 / i128::from(frequency);
        Ok(Self {
            qpc_100ns,
            instant,
            utc,
        })
    }

    pub(super) fn packet_time(&self, position_100ns: u64) -> Option<DateTime<Utc>> {
        let delta_100ns = i128::from(position_100ns) - self.qpc_100ns;
        let delta_ns = i64::try_from(delta_100ns * 100).ok()?;
        self.utc
            .checked_add_signed(TimeDelta::nanoseconds(delta_ns))
    }

    pub(super) fn now(&self) -> DateTime<Utc> {
        TimeDelta::from_std(self.instant.elapsed())
            .ok()
            .and_then(|elapsed| self.utc.checked_add_signed(elapsed))
            .unwrap_or_else(Utc::now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_positions_on_both_sides_of_the_clock_anchor() {
        let anchor_utc = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let clock = PlaybackClock {
            qpc_100ns: 20_000,
            instant: Instant::now(),
            utc: anchor_utc,
        };
        assert_eq!(
            clock.packet_time(10_000),
            Some(anchor_utc - TimeDelta::milliseconds(1))
        );
        assert_eq!(
            clock.packet_time(25_000),
            Some(anchor_utc + TimeDelta::microseconds(500))
        );
    }
}
