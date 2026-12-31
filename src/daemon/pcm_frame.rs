//! A bounded lossless f32 wire format for a regular, local window lease.
//! No caller-selected read/write paths. Never format audio in diagnostics.
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use std::sync::Arc;

const HEX: &[u8] = b"0123456789abcdef";
const LIMIT: usize = 30 * 16_000;

#[derive(PartialEq, Facet)]
#[facet(transparent)]
pub struct PcmFrame(String);

impl std::fmt::Debug for PcmFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PcmFrame({} samples)", self.0.len() / 8)
    }
}

impl PcmFrame {
    pub(crate) fn encode(samples: &[f32]) -> Result<Self> {
        ensure!(
            (1..=LIMIT).contains(&samples.len()),
            "invalid window length"
        );
        let mut value = Vec::with_capacity(samples.len() * 8);
        for sample in samples {
            ensure!(sample.is_finite(), "invalid sample");
            for byte in sample.to_le_bytes() {
                value.push(HEX[usize::from(byte >> 4)]);
                value.push(HEX[usize::from(byte & 15)]);
            }
        }
        Ok(Self(String::from_utf8(value)?))
    }

    pub(super) fn decode(self) -> Result<Arc<[f32]>> {
        ensure!(
            (8..=LIMIT * 8).contains(&self.0.len()) && self.0.len().is_multiple_of(8),
            "invalid window length"
        );
        let mut samples = Vec::with_capacity(self.0.len() / 8);
        for code in self.0.as_bytes().as_chunks::<8>().0 {
            let mut bytes = [0u8; 4];
            for (slot, pair) in bytes.iter_mut().zip(code.as_chunks::<2>().0) {
                let [hi, lo] = [pair[0], pair[1]].map(|c| match c {
                    b'0'..=b'9' => c - b'0',
                    b'a'..=b'f' => c - b'a' + 10,
                    _ => 16,
                });
                ensure!(hi < 16 && lo < 16, "invalid PCM encoding");
                *slot = hi << 4 | lo;
            }
            let sample = f32::from_le_bytes(bytes);
            ensure!(sample.is_finite(), "invalid sample");
            samples.push(sample);
        }
        Ok(samples.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_finite_frames_round_trip_without_debug_audio() -> Result<()> {
        let audio = [0., -0., -0.5, 0.2, 1.125];
        let frame = PcmFrame::encode(&audio)?;
        assert_eq!(format!("{frame:?}"), "PcmFrame(5 samples)");
        let wire = facet_json::to_string(&frame)?;
        assert_eq!(&*facet_json::from_str::<PcmFrame>(&wire)?.decode()?, &audio);
        for invalid in ["", "ffff", "zzzzzzzz", "0000807f", "0000c07f"] {
            let _rejection = PcmFrame(invalid.to_owned()).decode().unwrap_err();
        }
        let _rejection = PcmFrame::encode(&vec![0.; LIMIT + 1]).unwrap_err();
        Ok(())
    }
}
