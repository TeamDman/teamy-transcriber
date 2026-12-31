//! Data-only loading. No repository code, environment lookup, network or temporary files.
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use sha2::Digest;
use sha2::Sha256;
use std::fs::File;
use std::io::Read;
use std::path::Path;

pub(crate) const TINY_REV: &str = "0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239";
pub(crate) const TINY_PACKAGE: &str = "TelegramMessenger/TinyASR · en-ru-uk INT4";
pub(crate) const TINY_SOURCE: &str = "c2e03f26442ab2e4b9e14c3919a85eede2f86d84";
pub(super) const ASR: Artifact = Artifact {
    name: "en-ru-uk.tzf.gz",
    size: 33_400_935,
    sha256: "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53",
    #[cfg(feature = "tinyasr-cpu")]
    expanded_size: 38_257_705,
    #[cfg(feature = "tinyasr-cpu")]
    expanded_sha256: "78ab8bfdf294829dcc804ec9403283bb9ce4e69483ea59812c49ea5934b7ee69",
};
pub(super) const VAD: Artifact = Artifact {
    name: "silero_vad.onnx.gz",
    size: 1_936_861,
    sha256: "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
    #[cfg(feature = "tinyasr-cpu")]
    expanded_size: 2_204_103,
    #[cfg(feature = "tinyasr-cpu")]
    expanded_sha256: "f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31",
};

pub(super) struct Artifact {
    pub name: &'static str,
    size: usize,
    pub sha256: &'static str,
    #[cfg(feature = "tinyasr-cpu")]
    expanded_size: usize,
    #[cfg(feature = "tinyasr-cpu")]
    pub expanded_sha256: &'static str,
}

impl Artifact {
    pub(super) fn checked(&self, dir: &Path) -> Result<Vec<u8>> {
        let file = File::open(dir.join(self.name))
            .wrap_err_with(|| format!("missing TinyASR artifact {}", self.name))?;
        ensure!(
            file.metadata()?.len() == self.size as u64,
            "unexpected length for {} (check for an LFS pointer)",
            self.name
        );
        let mut bytes = Vec::with_capacity(self.size);
        file.take(self.size as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() == self.size && format!("{:x}", Sha256::digest(&bytes)) == self.sha256,
            "invalid SHA-256 for {}",
            self.name
        );
        Ok(bytes)
    }

    #[cfg(feature = "tinyasr-cpu")]
    pub(super) fn expand(&self, dir: &Path) -> Result<Vec<u8>> {
        use flate2::read::GzDecoder;
        let bytes = self.checked(dir)?;
        let mut data = Vec::with_capacity(self.expanded_size);
        GzDecoder::new(bytes.as_slice())
            .take(self.expanded_size as u64 + 1)
            .read_to_end(&mut data)?;
        ensure!(
            data.len() == self.expanded_size
                && format!("{:x}", Sha256::digest(&data)) == self.expanded_sha256,
            "invalid expanded TinyASR data in {}",
            self.name
        );
        Ok(data)
    }
}
