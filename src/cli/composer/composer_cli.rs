use crate::cli::output::CliOutput;
use crate::composition::ComposerCommand;
use crate::composition::ComposerStatus;
use crate::composition::MAX_TYPED_BYTES;
use crate::daemon::DaemonClient;
use crate::daemon::StudioWindowCommand;
use crate::daemon::StudioWindowReply;
use crate::paths::AppHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use std::io::IsTerminal;
use std::io::Read;
use teamy_cancellation::CancellationScope;

/// Work with the live local appendix only. No launch, arming, or delivery.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct ComposerArgs {
    #[facet(args::subcommand)]
    pub command: ComposerAction,
}

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[repr(u8)]
pub enum ComposerAction {
    /// Report the current document identity, revision and autosave state without text.
    Status(super::status::ComposerStatusArgs),
    /// Append UTF-8 from piped stdin, on a new line when needed.
    Append(super::append::ComposerAppendArgs),
    /// Replace the typed appendix from piped UTF-8 stdin. Empty input clears it.
    Edit(super::edit::ComposerEditArgs),
}

impl ComposerArgs {
    pub(crate) async fn invoke(
        self,
        home: &AppHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        let (hwnd, command) = match self.command {
            ComposerAction::Status(a) => a.request(),
            ComposerAction::Append(a) => a.request()?,
            ComposerAction::Edit(a) => a.request()?,
        };
        let mut client = DaemonClient::connect_if_running(home)
            .await?
            .ok_or_else(|| {
                eyre::eyre!("No running Studio owner. Open Studio to edit the live appendix.")
            })?;
        if let ComposerCommand::Append {
            document, revision, ..
        }
        | ComposerCommand::Edit {
            document, revision, ..
        } = &command
        {
            // Old Studio builds do not know this operation. Never send stdin
            // to an incompatible owner or one already on a different document.
            // Studio checks again when applying the edit to cover races.
            let status = send(&mut client, hwnd, ComposerCommand::Status, cancellation).await?;
            eyre::ensure!(
                status.document == *document && status.revision == *revision,
                "Document or appendix changed. Refresh composer status before editing."
            );
        }
        Ok(CliOutput::facet(
            send(&mut client, hwnd, command, cancellation).await?,
            None,
        ))
    }
}

async fn send(
    client: &mut DaemonClient,
    hwnd: Option<isize>,
    command: ComposerCommand,
    cancellation: &CancellationScope,
) -> Result<ComposerStatus> {
    match client
        .transcript_control(hwnd, StudioWindowCommand::Compose { command }, cancellation)
        .await?
    {
        StudioWindowReply::Composer { status } => Ok(status),
        StudioWindowReply::Error { message } => Err(eyre::eyre!("{message}")),
        _ => Err(eyre::eyre!("Unexpected composer reply")),
    }
}

pub(super) fn read_text() -> Result<String> {
    let stdin = std::io::stdin();
    eyre::ensure!(!stdin.is_terminal(), "Pipe UTF-8 text on stdin");
    bounded_input(stdin.lock())
}

fn bounded_input(reader: impl Read) -> Result<String> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_TYPED_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    eyre::ensure!(bytes.len() <= MAX_TYPED_BYTES, "Appendix exceeds 64 KiB");
    String::from_utf8(bytes).map_err(|_invalid_utf8| eyre::eyre!("Expected UTF-8 text on stdin"))
}

#[test]
fn excessive_multibyte_input_reports_the_limit_without_echoing_content() {
    let text = "β".repeat(MAX_TYPED_BYTES / 2 + 1);
    assert_eq!(
        bounded_input(text.as_bytes()).unwrap_err().to_string(),
        "Appendix exceeds 64 KiB"
    );
    assert_eq!(
        bounded_input([0xff].as_slice()).unwrap_err().to_string(),
        "Expected UTF-8 text on stdin"
    );
}
