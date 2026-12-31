use crate::cli::cuda_whisper_options::resolve_cuda_whisper_options;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use crate::ui_egui::headless;
use crate::ui_egui::headless::PreviewTheme;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Open Studio or run a bounded check in a virtual viewport.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct GuiArgs {
    /// Open the legacy Ash/Vulkan front end instead of the egui studio.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub legacy_vulkan: bool,

    /// Open Studio with all live capture disabled for this launch only.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub no_capture: bool,

    /// Check Live in a virtual viewport with synthetic input, report results and exit.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub headless: bool,

    /// Write synthetic multi-scale PNGs to a folder. Requires --headless.
    #[facet(args::named)]
    pub screenshots: Option<String>,

    /// Synthetic appearance (light, dark, system-light, system-dark). Requires --headless --screenshots.
    #[facet(args::named)]
    #[arbitrary(default)]
    pub preview_theme: Option<PreviewTheme>,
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
        eyre::ensure!(
            self.preview_theme.is_none() || (self.headless && self.screenshots.is_some()),
            "--preview-theme requires --headless --screenshots"
        );
        if self.headless {
            eyre::ensure!(!self.legacy_vulkan, "--headless requires the egui Studio");
            if let Some(folder) = self.screenshots {
                eyre::ensure!(
                    !folder.trim().is_empty(),
                    "Choose a screenshot output folder"
                );
                return Ok(CliOutput::facet(
                    headless::screenshots(
                        std::path::Path::new(&folder),
                        self.preview_theme.unwrap_or_default(),
                    )?,
                    None,
                ));
            }
            return Ok(CliOutput::facet(headless::run()?, None));
        }
        eyre::ensure!(
            !(self.no_capture && self.legacy_vulkan),
            "--no-capture requires Studio"
        );
        eyre::ensure!(
            self.screenshots.is_none(),
            "--screenshots requires --headless"
        );
        let cuda = if self.legacy_vulkan {
            eyre::ensure!(
                crate::speech::Selection::read(app_home)?.engine
                    == crate::speech::SpeechEngine::Whisper,
                "The legacy Vulkan UI supports only Whisper. Use Studio for TinyASR."
            );
            resolve_cuda_whisper_options()?
        } else {
            super::cuda_whisper_options::studio_cuda_options(app_home)?
        };
        if self.legacy_vulkan {
            crate::gui::run(app_home, cache_home, cuda)?;
        } else {
            crate::ui_egui::run_with_capture(
                app_home,
                cache_home,
                cuda,
                cancellation,
                !self.no_capture,
            )?;
        }
        Ok(CliOutput::none(
            None, /* User-interactive desktop lifetime. */
        ))
    }
}
