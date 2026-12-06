use arbitrary::Arbitrary;
use facet::Facet;

#[derive(Clone, Copy, Default, Facet, Arbitrary, Debug, PartialEq)]
#[facet(rename_all = "kebab-case")]
#[repr(u8)]
pub enum LiveTranscribeMode {
    #[default]
    Words,
    Phonemes,
    WordsAndPhonemes,
}
