use facet::Facet;

#[derive(Clone, Debug, Eq, Facet, PartialEq)]
pub struct AudioOutputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub state: String,
    pub sample_rate_hz: Option<u32>,
}

#[cfg(windows)]
impl From<super::AudioInputDevice> for AudioOutputDevice {
    fn from(device: super::AudioInputDevice) -> Self {
        Self {
            id: device.id,
            name: device.name,
            is_default: device.is_default,
            state: device.state,
            sample_rate_hz: device.sample_rate_hz,
        }
    }
}
