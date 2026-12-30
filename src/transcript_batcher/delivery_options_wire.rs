use super::DeliveryOptions;
use crate::transcript::TranscriptTextMode;
use facet::Facet;

/// Wire representation of [`DeliveryOptions`] preserving backward compatibility
/// with persisted settings that stored the legacy `send_phonemes` boolean.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Facet)]
#[facet(deny_unknown_fields)]
pub(super) struct DeliveryOptionsWire {
    #[facet(default)]
    pub(super) text_mode: Option<TranscriptTextMode>,
    #[facet(default)]
    pub(super) send_phonemes: bool,
    pub(super) paste_on_close: bool,
    pub(super) continuous: bool,
    pub(super) quiet_secs: u32,
    pub(super) maximum_secs: u32,
    pub(super) minimum_gap_secs: u32,
}

impl From<&DeliveryOptions> for DeliveryOptionsWire {
    fn from(options: &DeliveryOptions) -> Self {
        Self {
            text_mode: Some(options.text_mode),
            send_phonemes: options.text_mode.includes_ipa(),
            paste_on_close: options.paste_on_close,
            continuous: options.continuous,
            quiet_secs: options.quiet_secs,
            maximum_secs: options.maximum_secs,
            minimum_gap_secs: options.minimum_gap_secs,
        }
    }
}

impl From<DeliveryOptionsWire> for DeliveryOptions {
    fn from(wire: DeliveryOptionsWire) -> Self {
        let text_mode = wire.text_mode.unwrap_or(if wire.send_phonemes {
            TranscriptTextMode::WordsAndIpa
        } else {
            TranscriptTextMode::Words
        });
        Self {
            text_mode,
            paste_on_close: wire.paste_on_close,
            continuous: wire.continuous,
            quiet_secs: wire.quiet_secs,
            maximum_secs: wire.maximum_secs,
            minimum_gap_secs: wire.minimum_gap_secs,
        }
    }
}
