use arbitrary::Arbitrary;
use facet::Facet;

/// Scheduling priority for transcription inference work.
///
/// Live microphone utterances always preempt queued batch file transcriptions.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Facet, Arbitrary)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum InferencePriority {
    /// Background audio/video file transcription (`transcribe` jobs).
    Batch = 0,
    /// Interactive live microphone speech utterance (`listen` / Studio).
    Live = 1,
}

impl InferencePriority {
    /// Human-readable label for tables and CLI output.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Live => "Live",
            Self::Batch => "Batch",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_priority_outranks_batch() {
        assert!(InferencePriority::Live > InferencePriority::Batch);
    }
}
