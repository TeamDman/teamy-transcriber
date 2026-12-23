/// One previously unsent finalized microphone utterance queued for explicit Dot replay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReplayUtterance {
    pub utterance_seq: u64,
    pub words: String,
    pub phonemes: String,
}
