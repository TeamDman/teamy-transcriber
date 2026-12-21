//! One explicit message, separate from microphone sessions. No capture, history,
//! retries, launcher or persisted consent.
use crate::dot_bridge::BridgeConfig;
use crate::dot_bridge::describe_state;
use eyre::Context;
use eyre::ensure;
use eyre::eyre;
use std::time::Duration;
use teamy_dot_bridge_protocol::ExcerptState;
use teamy_dot_bridge_protocol::MAX_EXCERPT_BYTES;
use teamy_dot_bridge_protocol::Receipt;
use teamy_dot_bridge_protocol::SubmitExcerpt;
use tokio::time::timeout;
use uuid::Uuid;

pub(crate) struct OneMessage {
    config: BridgeConfig,
    excerpt: SubmitExcerpt,
}

impl OneMessage {
    pub(crate) fn prepare(
        config: &BridgeConfig,
        private: bool,
        consent: bool,
        text: &str,
    ) -> eyre::Result<Self> {
        ensure!(
            !private && consent,
            "Explicit permission for this message is required outside Private mode"
        );
        ensure!(config.ready(), "Verify the private Dot destination first");
        ensure!(
            !text.trim().is_empty() && text.len() <= MAX_EXCERPT_BYTES,
            "Expected 1 to {MAX_EXCERPT_BYTES} bytes of nonblank text"
        );
        Ok(Self {
            config: config.clone(),
            excerpt: SubmitExcerpt {
                batch_id: Uuid::new_v4().to_string(),
                session_id: Uuid::new_v4().to_string(),
                sequence: 1,
                text: text.to_owned(),
            },
        })
    }

    #[cfg(test)]
    pub(crate) fn into_fixture(self) -> SubmitExcerpt {
        self.excerpt
    }

    pub(crate) async fn send(self) -> eyre::Result<ExcerptState> {
        timeout(Duration::from_secs(45), async {
            // Probe the selected process and verified destination again just before submission.
            let lane = self.config.delivery_lane().await.map_err(|state| {
                eyre!(
                    "Reconnect and verify the destination ({})",
                    describe_state(state)
                )
            })?;
            match lane.client.submit_excerpt(lane.pairing, self.excerpt).await {
                Ok(Receipt::Accepted(state)) if state != ExcerptState::DeliveryFailed => Ok(state),
                Ok(_) => Err(eyre!("Dot did not accept the message")),
                Err(error) => {
                    tracing::warn!(?error, "Dot manual send RPC failed");
                    Err(eyre!(
                        "Send unconfirmed. Check the private chat before sending again."
                    ))
                }
            }
        })
        .await
        .wrap_err("Send timed out. Check the private chat before sending again.")?
    }
}
