use crate::cli::output::CliOutput;
use crate::dot_bridge::BridgeConfig;
use crate::dot_bridge::{self};
use crate::dot_message::OneMessage;
use crate::paths::AppHome;
use crate::ui_egui::studio_settings::StudioSettings;
use arbitrary::Arbitrary;
use eyre::Context;
use eyre::ensure;
use eyre::eyre;
use facet::Facet;
use figue as args;
use std::io::IsTerminal;
use std::io::Read;
use std::io::{self};
use teamy_cancellation::CancellationScope;
use teamy_dot_bridge_protocol::MAX_EXCERPT_BYTES;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[facet(rename_all = "kebab-case")]
pub struct DotBridgeSendArgs {
    /// Permit this one message to the currently verified destination.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    share_this_message: bool,
}

impl DotBridgeSendArgs {
    pub(crate) async fn invoke(
        self,
        home: &AppHome,
        scope: &CancellationScope,
    ) -> eyre::Result<CliOutput> {
        ensure!(
            self.share_this_message,
            "Pass --share-this-message to approve one message"
        );
        ensure!(!io::stdin().is_terminal(), "Pipe UTF-8 text to stdin");
        let mut text = String::new();
        io::stdin()
            .take((MAX_EXCERPT_BYTES + 1) as u64)
            .read_to_string(&mut text)
            .wrap_err("Expected bounded UTF-8 input")?;
        ensure!(
            !text.trim().is_empty() && text.len() <= MAX_EXCERPT_BYTES,
            "Expected 1 to {MAX_EXCERPT_BYTES} bytes of nonblank text"
        );
        scope.bail_if_cancelled()?;
        let _guard = StudioSettings::lock_home(home, true)?;
        let private = StudioSettings::load(home)?.private;
        ensure!(!private, "Sharing is disabled in Private mode");
        let paired = dot_bridge::inspect().await.map_err(|state| {
            eyre!(
                "Connect and verify Dot first ({})",
                dot_bridge::describe_state(state)
            )
        })?;
        let config = BridgeConfig {
            endpoint: paired.endpoint,
            status: paired.status,
        };
        let message = OneMessage::prepare(&config, private, self.share_this_message, &text)?;
        let state = tokio::select! {
            biased;
            () = scope.cancelled() => return Err(eyre!("Send cancelled")),
            result = message.send() => result?,
        };
        Ok(CliOutput::facet(state, None))
    }
}
