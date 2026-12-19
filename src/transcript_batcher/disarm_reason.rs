/// Why an armed batcher session automatically stopped accepting new speech.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisarmReason {
    ClockDiscontinuity,
    SequenceExhausted,
}
