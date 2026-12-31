#[cfg(feature = "tinyasr-cpu")]
pub mod compare;
pub mod prepare;
pub mod prepare_vad;
pub mod show;
pub mod speech;

mod model_cli;

pub use model_cli::*;
pub mod prepare_phones;
