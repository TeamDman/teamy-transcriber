#[derive(Clone, Copy)]
pub(crate) enum TranscriptStream {
    Unnumbered,
    Phonemes,
    Words,
}

impl TranscriptStream {
    pub(crate) const fn prefix(self) -> &'static str {
        match self {
            Self::Unnumbered => "",
            Self::Phonemes => "1| ",
            Self::Words => "2| ",
        }
    }
}
