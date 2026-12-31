//! The native loader uses the live caller's resolved options, even if the
//! resident process inherited a different CUDA configuration.
use crate::native_whisper::cuda::CudaWhisperOptions;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use teamy_whisper_native::MAX_BATCH_SIZE;

#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct WindowCuda {
    device: String,
    tf32: bool,
    batch_size: usize,
}

impl From<CudaWhisperOptions> for WindowCuda {
    fn from(options: CudaWhisperOptions) -> Self {
        Self {
            device: options.device.to_string(),
            tf32: options.tf32,
            batch_size: options.batch_size,
        }
    }
}

impl TryFrom<WindowCuda> for CudaWhisperOptions {
    type Error = eyre::Report;

    fn try_from(args: WindowCuda) -> Result<Self> {
        ensure!(
            (1..=MAX_BATCH_SIZE).contains(&args.batch_size),
            "invalid window CUDA batch size"
        );
        Ok(Self {
            device: args
                .device
                .parse()
                .map_err(|error| eyre::eyre!("invalid window CUDA device: {error}"))?,
            tf32: args.tf32,
            batch_size: args.batch_size,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_non_default_options_and_rejects_invalid_requests() -> Result<()> {
        let mut cuda = WindowCuda {
            device: "4".to_owned(),
            tf32: false,
            batch_size: 1,
        };
        let native = CudaWhisperOptions::try_from(cuda.clone())?;
        assert_eq!(WindowCuda::from(native), cuda);
        cuda.batch_size = MAX_BATCH_SIZE + 1;
        let _rejection = CudaWhisperOptions::try_from(cuda.clone()).unwrap_err();
        cuda.batch_size = 1;
        cuda.device = "-1".to_owned();
        let _rejection = CudaWhisperOptions::try_from(cuda).unwrap_err();
        Ok(())
    }
}
