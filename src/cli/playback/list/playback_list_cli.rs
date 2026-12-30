use crate::capture::AudioOutputDevice;
use crate::capture::list_audio_output_devices;
use crate::cli::output::CliOutput;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use std::time::Duration;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct PlaybackListArgs;

/// Active Windows playback audio endpoints.
#[derive(Facet, Debug)]
pub struct PlaybackListReport {
    pub devices: Vec<AudioOutputDevice>,
}

impl PlaybackListArgs {
    pub(in crate::cli::playback) fn invoke() -> Result<CliOutput> {
        Ok(CliOutput::facet(
            PlaybackListReport {
                devices: list_audio_output_devices()?,
            },
            Some(Duration::from_secs(3)),
        ))
    }
}
