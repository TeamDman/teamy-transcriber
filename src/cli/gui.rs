use crate::cli::cuda_whisper_options::resolve_cuda_whisper_options;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Open the native Teamy-Transcriber studio window.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct GuiArgs {
    /// Open the legacy Ash/Vulkan front end instead of the egui studio.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub legacy_vulkan: bool,
}

impl GuiArgs {
    /// # Errors
    ///
    /// Returns an error when the window or graphics backend cannot be
    /// initialized.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        let cuda = resolve_cuda_whisper_options()?;
        if self.legacy_vulkan {
            crate::gui::run(app_home, cache_home, cuda)?;
        } else {
            crate::ui_egui::run(app_home, cache_home, cuda, cancellation)?;
        }
        Ok(CliOutput::none(
            None, /* User-interactive desktop lifetime. */
        ))
    }
}
