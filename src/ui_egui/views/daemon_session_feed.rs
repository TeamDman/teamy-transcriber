//! Bounded read-only live waveform and transcript buffer for one observed daemon session.

use super::daemon_session_stream::DaemonSessionStream;
use crate::daemon::SessionEvent;
use crate::daemon::SessionId;
use crate::ui_egui::session::LEVEL_HISTORY_SECS;
use crate::ui_egui::session::WaveformBin;
use std::collections::VecDeque;
use std::time::Duration;
use std::time::Instant;

/// Maximum rolling waveform bins retained per observed session (~15s at 30 Hz + headroom).
const MAX_WAVEFORM_BINS: usize = 512;
/// Maximum transcript lines retained per observed session.
const MAX_TRANSCRIPT_LINES: usize = 200;

/// Read-only live waveform and transcript monitor state for a single daemon session.
pub struct DaemonSessionFeed {
    pub session_id: SessionId,
    pub waveform_bins: VecDeque<WaveformBin>,
    next_bin_id: u64,
    pub latest_peak_dbfs: Option<f32>,
    pub latest_rms_dbfs: Option<f32>,
    pub transcript_lines: VecDeque<String>,
    pub ended_reason: Option<String>,
    pub error: Option<String>,
    stream: Option<DaemonSessionStream>,
}

impl std::fmt::Debug for DaemonSessionFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonSessionFeed")
            .field("session_id", &self.session_id)
            .field("waveform_bins", &self.waveform_bins.len())
            .field("transcript_lines", &self.transcript_lines.len())
            .field("ended_reason", &self.ended_reason)
            .field("connected", &self.stream.is_some())
            .finish_non_exhaustive()
    }
}

impl DaemonSessionFeed {
    /// Start observing `session_id` from a live [`DaemonSessionStream`].
    #[must_use]
    pub const fn new(session_id: SessionId, stream: DaemonSessionStream) -> Self {
        Self {
            session_id,
            waveform_bins: VecDeque::new(),
            next_bin_id: 0,
            latest_peak_dbfs: None,
            latest_rms_dbfs: None,
            transcript_lines: VecDeque::new(),
            ended_reason: None,
            error: None,
            stream: Some(stream),
        }
    }

    /// Create a synthetic feed for deterministic headless UI tests without spawning streams.
    #[cfg(test)]
    #[must_use]
    pub fn fixture(session_id: SessionId, peaks: &[f32], lines: &[&str]) -> Self {
        let mut feed = Self {
            session_id,
            waveform_bins: VecDeque::new(),
            next_bin_id: 0,
            latest_peak_dbfs: None,
            latest_rms_dbfs: None,
            transcript_lines: VecDeque::new(),
            ended_reason: None,
            error: None,
            stream: None,
        };
        let now = Instant::now();
        let count = peaks.len();
        for (index, &peak) in peaks.iter().enumerate() {
            let steps_back = u32::try_from(count.saturating_sub(index + 1)).unwrap_or(0);
            let at = now
                .checked_sub(Duration::from_millis(33).saturating_mul(steps_back))
                .unwrap_or(now);
            feed.push_waveform_sample(peak, peak * 0.7, at);
        }
        for &line in lines {
            feed.push_line(line.to_owned());
        }
        feed
    }

    /// Whether the underlying observer stream is still live.
    #[must_use]
    pub const fn is_live(&self) -> bool {
        self.stream.is_some() && self.ended_reason.is_none()
    }

    /// Poll any ready events from the underlying stream without blocking.
    ///
    /// Returns `true` when new waveform or transcript data arrived.
    pub fn poll(&mut self, now: Instant) -> bool {
        let Some(stream) = self.stream.as_mut() else {
            return false;
        };
        let drained = stream.try_drain();
        let mut changed = false;
        if drained.lagged > 0 {
            self.push_line(format!("[lagged] skipped {} events", drained.lagged));
            changed = true;
        }
        for event in drained.events {
            self.ingest_event(event, now);
            changed = true;
        }
        if drained.closed {
            self.stream = None;
            if self.ended_reason.is_none() {
                self.ended_reason = Some("stream closed".to_owned());
            }
            changed = true;
        }
        changed
    }

    /// Mark this session as ended when it disappears from the active daemon snapshot.
    pub fn mark_ended_if_live(&mut self, reason: &str) {
        if self.ended_reason.is_none() {
            self.ended_reason = Some(reason.to_owned());
        }
        self.stream = None;
    }

    /// Apply one [`SessionEvent`] to this feed's bounded waveform and transcript buffers.
    pub fn ingest_event(&mut self, event: SessionEvent, now: Instant) {
        match event {
            SessionEvent::AudioLevel {
                peak_permille,
                rms_permille,
                ..
            } => {
                let peak = (f32::from(peak_permille) / 1000.0).clamp(0.0, 1.0);
                let rms = (f32::from(rms_permille) / 1000.0).clamp(0.0, 1.0);
                self.push_waveform_sample(peak, rms, now);
            }
            SessionEvent::Utterance {
                timestamp,
                text,
                phonemes,
                ..
            } => {
                let compact_ts = timestamp
                    .split_once('T')
                    .map_or(timestamp.as_str(), |(_, time)| time);
                let line = match (text.is_empty(), phonemes.as_deref()) {
                    (false, Some(ipa)) => format!("[{compact_ts}] {text}  /{ipa}/"),
                    (false, None) => format!("[{compact_ts}] {text}"),
                    (true, Some(ipa)) => format!("[{compact_ts}] /{ipa}/"),
                    (true, None) => return,
                };
                self.push_line(line);
            }
            SessionEvent::Status { message, .. } => {
                self.push_line(format!("[status] {message}"));
            }
            SessionEvent::Ended { reason, .. } => {
                self.ended_reason = Some(reason.clone());
                self.stream = None;
                self.push_line(format!("[ended] {reason}"));
            }
        }
    }

    /// Copy-ready plain text of all currently mirrored transcript lines.
    #[must_use]
    pub fn transcript_text(&self) -> String {
        self.transcript_lines
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn push_waveform_sample(&mut self, peak: f32, rms: f32, at: Instant) {
        let clamped_peak = if peak.is_finite() {
            peak.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let clamped_rms = if rms.is_finite() {
            rms.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let id = self.next_bin_id;
        self.next_bin_id = self.next_bin_id.saturating_add(1);
        self.waveform_bins.push_back(WaveformBin {
            id,
            at,
            peak: clamped_peak,
        });
        let retention = Duration::from_secs(u64::try_from(LEVEL_HISTORY_SECS + 1).unwrap_or(16));
        if let Some(cutoff) = at.checked_sub(retention) {
            while self
                .waveform_bins
                .front()
                .is_some_and(|front| front.at < cutoff)
            {
                self.waveform_bins.pop_front();
            }
        }
        while self.waveform_bins.len() > MAX_WAVEFORM_BINS {
            self.waveform_bins.pop_front();
        }
        self.latest_peak_dbfs = Some(linear_to_dbfs(clamped_peak));
        self.latest_rms_dbfs = Some(linear_to_dbfs(clamped_rms));
    }

    fn push_line(&mut self, line: String) {
        if self.transcript_lines.len() >= MAX_TRANSCRIPT_LINES {
            self.transcript_lines.pop_front();
        }
        self.transcript_lines.push_back(line);
    }
}

fn linear_to_dbfs(amplitude: f32) -> f32 {
    if amplitude <= 1e-5 {
        -96.0
    } else {
        (20.0 * amplitude.log10()).clamp(-96.0, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::broadcast;

    #[test]
    fn session_feed_ingests_audio_levels_and_utterances_within_bounded_buffers() {
        let (tx, rx) = broadcast::channel(64);
        let session_id = SessionId::new();
        let mut feed = DaemonSessionFeed::new(session_id, DaemonSessionStream::InProcess(rx));
        let start = Instant::now();

        for idx in 0..600_u32 {
            feed.ingest_event(
                SessionEvent::AudioLevel {
                    session_id: session_id.to_string(),
                    peak_permille: u16::try_from((idx % 1000).max(50)).unwrap_or(500),
                    rms_permille: 200,
                },
                start + Duration::from_millis(u64::from(idx) * 2),
            );
        }
        assert!(feed.waveform_bins.len() <= MAX_WAVEFORM_BINS);
        assert!(feed.latest_peak_dbfs.is_some());

        let _ = tx.send(SessionEvent::Utterance {
            session_id: session_id.to_string(),
            timestamp: "2026-12-30T08:40:00.000Z".into(),
            text: "heard from notebook".into(),
            phonemes: Some("hɜːd".into()),
            is_playback: false,
        });
        assert!(feed.poll(start));
        assert_eq!(feed.transcript_lines.len(), 1);
        assert!(feed.transcript_lines[0].contains("heard from notebook"));
        assert!(feed.transcript_lines[0].contains("/hɜːd/"));

        let _ = tx.send(SessionEvent::Ended {
            session_id: session_id.to_string(),
            reason: "completed".into(),
        });
        assert!(feed.poll(start));
        assert!(!feed.is_live());
        assert_eq!(feed.ended_reason.as_deref(), Some("completed"));
    }
}
