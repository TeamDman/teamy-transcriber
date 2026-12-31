use facet::Facet;

/// Times are offsets within the normalized audio or clip, never wall clock.
#[derive(Clone, Debug, PartialEq, Eq, Facet)]
pub struct TimedWord {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub join: bool,
}

#[cfg(feature = "tinyasr-cpu")]
impl TimedWord {
    pub(super) fn convert(value: &tinyasr::Word, max_ms: u64) -> Self {
        fn millis(t: f32, maximum: u64) -> u64 {
            if !t.is_finite() || t < 0.0 {
                return 0;
            }
            std::time::Duration::try_from_secs_f32(t)
                .ok()
                .and_then(|dur| u64::try_from(dur.as_millis()).ok())
                .unwrap_or(maximum)
                .min(maximum)
        }
        let start_ms = millis(value.start, max_ms);
        Self {
            text: value.text.clone(),
            start_ms,
            end_ms: millis(value.end, max_ms).max(start_ms),
            join: value.join,
        }
    }
}
