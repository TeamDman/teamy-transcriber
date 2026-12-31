use super::window_page_report::WindowPageReport;
use crate::cli::output::CliOutput;
use crate::daemon::DaemonClient;
use crate::daemon::StudioWindowReply;
use crate::paths::AppHome;
use crate::ui_egui::nav::PageKind;
use arbitrary::Arbitrary;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use cloud_terrastodon_registry::SingleActionSubspace;
use eyre::Result;
use facet::Facet;
use figue as args;
use std::time::Duration;
use teamy_cancellation::CancellationScope;

/// Navigate an open Teamy Transcriber Studio window to a specific page.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct WindowPageArgs {
    /// Destination Studio page (`live`, `timeline`, `waveforms`, `event-log`, `recordings`, `hotkeys`, `diagnostics`, `backlog`, `history`, or `daemon`).
    #[facet(args::positional)]
    pub page: PageKind,
    /// Optional Win32 window handle from `window list`.
    #[facet(args::named)]
    pub hwnd: Option<isize>,
}

cloud_terrastodon_registry::register_thing!(WindowPageArgs);
cloud_terrastodon_registry::register_operation!(WindowPageArgs, provider);

impl ProviderOperation for WindowPageArgs {
    type Service = AppHome;
    type Output = WindowPageReport;
    type Error = eyre::Report;
    type Subspace = SingleActionSubspace;

    fn subspace(&self) -> Self::Subspace {
        Self::Subspace::Default
    }

    fn subspace_spec(_: Self::Subspace) -> ActionSubspaceSpec {
        ActionSubspaceSpec::leaf(&[Effect::Write])
    }

    fn invoke<'a>(
        self,
        service: &'a Self::Service,
        scope: &'a CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            select_page(self, service, scope).await
        })
    }
}

impl WindowPageArgs {
    /// # Errors
    ///
    /// Returns an error if no matching Studio window is attached to the daemon or IPC fails.
    pub async fn invoke(
        self,
        app_home: &AppHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        let report = select_page(self, app_home, cancellation).await?;
        Ok(CliOutput::facet(report, Some(Duration::from_secs(5))))
    }
}

async fn select_page(
    args: WindowPageArgs,
    app_home: &AppHome,
    cancellation: &CancellationScope,
) -> Result<WindowPageReport> {
    let mut client = DaemonClient::connect_if_running(app_home)
        .await?
        .ok_or_else(|| {
            eyre::eyre!(
                "no running Teamy Transcriber daemon found for {}; launch Studio first",
                app_home.display()
            )
        })?;
    let reply = client
        .select_studio_page(args.hwnd, args.page, cancellation)
        .await?;
    match reply {
        StudioWindowReply::PageSelected { page, hwnd } => Ok(WindowPageReport { page, hwnd }),
        StudioWindowReply::Error { message } => Err(eyre::eyre!("{message}")),
        other @ (StudioWindowReply::Captured { .. }
        | StudioWindowReply::Composer { .. }
        | StudioWindowReply::Recovery { .. }) => Err(eyre::eyre!(
            "unexpected Studio window page reply: {other:?}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::WindowPageArgs;
    use crate::cli::Cli;
    use crate::cli::Command;
    use crate::cli::window::WindowArgs;
    use crate::cli::window::WindowCommand;
    use crate::ui_egui::nav::PageKind;

    #[test]
    fn parses_window_page_daemon_slug_and_all_page_slugs() {
        for page in PageKind::ALL {
            let cli: Cli = figue::from_slice(&["window", "page", page.slug()])
                .into_result()
                .unwrap()
                .value;
            assert_eq!(
                cli.command,
                Some(Command::Window(WindowArgs {
                    command: WindowCommand::Page(WindowPageArgs { page, hwnd: None }),
                }))
            );
        }
    }
}
