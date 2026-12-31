use super::prepare_phones::ModelPreparePhonesArgs;
use crate::cli::model::prepare::ModelPrepareArgs;
use crate::cli::model::prepare_vad::ModelPrepareVadArgs;
use crate::cli::model::show::ModelShowArgs;
use crate::cli::model::speech::ModelSpeechArgs;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;

/// Local model inspection commands.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct ModelArgs {
    /// The model subcommand to run.
    #[facet(args::subcommand)]
    pub command: ModelCommand,
}

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[repr(u8)]
pub enum ModelCommand {
    #[cfg(feature = "tinyasr-cpu")]
    /// Compare live `TinyASR` hypotheses and file decoding for an explicit WAV.
    Compare(super::compare::ModelCompareArgs),
    /// Show the assumed local model directory and inventory.
    Show(ModelShowArgs),
    /// List, check, or change the default word recognizer for future jobs.
    Speech(ModelSpeechArgs),
    /// Prepare a local canonical Hugging Face safetensors Whisper package.
    Prepare(ModelPrepareArgs),
    /// Prepare local data-only speech detection weights without downloading.
    PrepareVad(ModelPrepareVadArgs),
    /// Select data-only `PhoneticXeus` phone recognition weights.
    PreparePhones(ModelPreparePhonesArgs),
}

impl ModelArgs {
    /// # Errors
    ///
    /// This function will return an error if the model subcommand fails.
    pub async fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &teamy_cancellation::CancellationScope,
    ) -> Result<CliOutput> {
        cancellation.bail_if_cancelled()?;
        match self.command {
            #[cfg(feature = "tinyasr-cpu")]
            ModelCommand::Compare(args) => args.run(app_home, cache_home, cancellation).await,
            ModelCommand::Speech(args) => args.run(app_home, cache_home),
            ModelCommand::Show(args) => args.invoke(app_home, cache_home).await,
            ModelCommand::Prepare(args) => args.invoke(app_home, cache_home).await,
            ModelCommand::PrepareVad(args) => args.invoke().await,
            ModelCommand::PreparePhones(args) => args.invoke(app_home),
        }
    }
}
