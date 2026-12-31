use super::window_capture_report::WindowCaptureReport;
use crate::cli::output::CliOutput;
use crate::daemon::DaemonClient;
use crate::daemon::StudioCaptureRegion;
use crate::daemon::StudioWindowReply;
use crate::paths::AppHome;
use arbitrary::Arbitrary;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use cloud_terrastodon_registry::SingleActionSubspace;
use eyre::Context;
use eyre::Result;
use eyre::bail;
use eyre::ensure;
use facet::Facet;
use figue as args;
use std::fs;
use std::fs::File;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use teamy_cancellation::CancellationScope;
use uuid::Uuid;

/// Capture an open Teamy Transcriber Studio window frame as a PNG file.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct WindowCaptureArgs {
    /// Destination PNG file path (refuses to overwrite an existing file).
    #[facet(args::positional)]
    pub path: String,
    /// Optional Win32 window handle from `window list`.
    #[facet(args::named)]
    pub hwnd: Option<isize>,
    /// Optional crop region in screenshot pixels (`x,y,width,height`).
    #[facet(args::named)]
    pub region: Option<StudioCaptureRegion>,
}

cloud_terrastodon_registry::register_thing!(WindowCaptureArgs);
cloud_terrastodon_registry::register_operation!(WindowCaptureArgs, provider);

impl ProviderOperation for WindowCaptureArgs {
    type Service = AppHome;
    type Output = WindowCaptureReport;
    type Error = eyre::Report;
    type Subspace = SingleActionSubspace;

    fn subspace(&self) -> Self::Subspace {
        Self::Subspace::Default
    }

    fn subspace_spec(_: Self::Subspace) -> ActionSubspaceSpec {
        ActionSubspaceSpec::leaf(&[Effect::Read, Effect::Write])
    }

    fn invoke<'a>(
        self,
        service: &'a Self::Service,
        scope: &'a CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            capture_window(self, service, scope).await
        })
    }
}

impl WindowCaptureArgs {
    /// # Errors
    ///
    /// Returns an error if the output path is invalid or already exists, if no matching
    /// Studio window is attached to the daemon, or if PNG writing fails.
    pub async fn invoke(
        self,
        app_home: &AppHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        let report = capture_window(self, app_home, cancellation).await?;
        Ok(CliOutput::facet(report, Some(Duration::from_secs(10))))
    }
}

async fn capture_window(
    args: WindowCaptureArgs,
    app_home: &AppHome,
    cancellation: &CancellationScope,
) -> Result<WindowCaptureReport> {
    let trimmed = args.path.trim();
    ensure!(!trimmed.is_empty(), "capture output path must not be empty");
    let output_path = PathBuf::from(trimmed);
    ensure!(
        !output_path.exists(),
        "refusing to overwrite existing file {}",
        output_path.display()
    );

    let mut client = DaemonClient::connect_if_running(app_home)
        .await?
        .ok_or_else(|| {
            eyre::eyre!(
                "no running Teamy Transcriber daemon found for {}; launch Studio first",
                app_home.display()
            )
        })?;
    let reply = client
        .capture_studio_window(args.hwnd, args.region, cancellation)
        .await?;
    let (png_bytes, width, height, hwnd) = match reply {
        StudioWindowReply::Captured {
            png_bytes,
            width,
            height,
            hwnd,
        } => (png_bytes, width, height, hwnd),
        StudioWindowReply::Error { message } => return Err(eyre::eyre!("{message}")),
        other @ (StudioWindowReply::PageSelected { .. }
        | StudioWindowReply::Composer { .. }
        | StudioWindowReply::Recovery { .. }) => {
            return Err(eyre::eyre!(
                "unexpected Studio window capture reply: {other:?}"
            ));
        }
    };
    let bytes = png_bytes.len();
    write_png_atomic_no_clobber(&output_path, &png_bytes)?;
    Ok(WindowCaptureReport {
        path: output_path,
        width,
        height,
        bytes,
        hwnd,
    })
}

pub(crate) fn write_png_atomic_no_clobber(path: &Path, png_bytes: &[u8]) -> Result<()> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            fs::create_dir_all(parent)
                .wrap_err_with(|| format!("creating capture directory {}", parent.display()))?;
            parent
        }
        _ => Path::new("."),
    };
    let temp_path = parent.join(format!(".teamy-capture-{}.tmp", Uuid::new_v4()));
    let write_temp = (|| -> Result<()> {
        let mut temp = File::create_new(&temp_path)
            .wrap_err_with(|| format!("creating temporary capture file {}", temp_path.display()))?;
        temp.write_all(png_bytes)?;
        temp.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_temp {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }

    let link_result = fs::hard_link(&temp_path, path);
    match link_result {
        Ok(()) => {
            let _ = fs::remove_file(&temp_path);
            Ok(())
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&temp_path);
            bail!("refusing to overwrite existing file {}", path.display());
        }
        Err(error) => {
            let _ = fs::remove_file(&temp_path);
            Err(error).wrap_err_with(|| format!("saving capture to {}", path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_png_atomic_no_clobber_creates_file_and_refuses_overwrite() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("nested").join("shot.png");
        let bytes = b"\x89PNG\r\n\x1a\ntest";
        write_png_atomic_no_clobber(&target, bytes)?;
        assert_eq!(fs::read(&target)?, bytes);

        let err = write_png_atomic_no_clobber(&target, b"different").unwrap_err();
        assert!(err.to_string().contains("refusing to overwrite"));
        assert_eq!(fs::read(&target)?, bytes);
        Ok(())
    }
}
