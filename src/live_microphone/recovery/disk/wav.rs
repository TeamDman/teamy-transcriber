//! Hash the exact Hound header after it patches both sizes. The PCM body is
//! already resident and is serialized as little-endian f32, so a second full
//! file read is unnecessary. Verification on resume still reads the file.
use super::Fault;
use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use sha2::Digest;
use sha2::Sha256;
use std::fs::File;
use std::io::BufWriter;
use std::io::Read;
use std::io::Seek;

const FRAMES: usize = 4096;

/// The staging owner must sync this handle before publication.
pub(super) fn write(
    file: &mut File,
    samples: &[f32],
    rate: u32,
    source_fault: Option<&Fault>,
) -> Result<[u8; 32]> {
    let mut writer = hound::WavWriter::new(
        BufWriter::new(&mut *file),
        hound::WavSpec {
            channels: 1,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )?;
    for chunk in samples.chunks(FRAMES) {
        for &sample in chunk {
            writer.write_sample(sample)?;
        }
        if let Some(fault) = source_fault {
            fault.check("source-write")?;
        }
    }
    if let Some(fault) = source_fault {
        fault.check("source-finalize")?;
    }
    writer.finalize()?;

    let mut header = [0; 256];
    let size = usize::try_from(file.metadata()?.len())?
        .checked_sub(size_of_val(samples))
        .ok_or_else(|| eyre!("incomplete WAV data"))?;
    ensure!(
        (44..=header.len()).contains(&size),
        "unexpected WAV header length"
    );
    file.rewind()?;
    file.read_exact(&mut header[..size])?;
    let mut hash = Sha256::new();
    hash.update(&header[..size]);
    let mut bytes = [[0; size_of::<f32>()]; FRAMES];
    for chunk in samples.chunks(FRAMES) {
        for (sample, dest) in chunk.iter().zip(&mut bytes) {
            *dest = sample.to_le_bytes();
        }
        hash.update(bytes[..chunk.len()].as_flattened());
    }
    Ok(hash.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_receipt_matches_canonical_wav_including_the_last_frame() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let reference = tmp.path().join("reference.wav");
        let mut data = vec![0.0, -0.0, 0.125, -0.5, f32::MIN_POSITIVE, 1.0];
        data.resize(FRAMES * 2, -0.125);
        data.push(-0.375);
        for (len, rate) in [
            (1, 8000),
            (FRAMES, 44_100),
            (FRAMES + 1, 48_000),
            (data.len(), 16_000),
            (data.len(), 192_000),
        ] {
            let mut file = tempfile::NamedTempFile::new_in(tmp.path())?;
            let bytes = &data[..len];
            let hash = write(file.as_file_mut(), bytes, rate, None)?;
            assert_eq!(hash, super::super::digest(file.path())?);
            let reader = hound::WavReader::open(file.path())?;
            assert_eq!(reader.spec().sample_rate, rate);
            assert_eq!(
                reader
                    .into_samples::<f32>()
                    .collect::<hound::Result<Vec<_>>>()?,
                bytes
            );
            if rate == 16_000 {
                crate::media::write_normalized_wav(&reference, bytes)?;
                assert_eq!(std::fs::read(file.path())?, std::fs::read(&reference)?);
            }
        }
        Ok(())
    }
}
