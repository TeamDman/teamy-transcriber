//! The Connect path has no input for audio, text, or a send request.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use teamy_cancellation::CancellationScope;
use teamy_dot_bridge_protocol::RelayState;
use teamy_dot_bridge_protocol::RelayStatus;
use teamy_dot_bridge_protocol::launch::Action;
use teamy_dot_bridge_protocol::managed::Endpoint;
use teamy_dot_bridge_protocol::managed::Paired;
use teamy_dot_bridge_protocol::managed::{self};
use uuid::Uuid;

/// Realistic wait budget covering 1Password unlock and Teamy Broker approval prompts.
const CONNECT_TIMEOUT: Duration = Duration::from_mins(5);

#[derive(Clone, Debug)]
pub(crate) struct BridgeConfig {
    pub endpoint: Endpoint,
    pub status: RelayStatus,
}

pub(crate) const fn describe_state(state: RelayState) -> &'static str {
    match state {
        RelayState::NotConfigured => {
            "no Dot connection configured (run teamy-codex dot-jobs config set)"
        }
        RelayState::Stopped => "Teamy Codex relay is stopped",
        RelayState::Starting => "Teamy Codex relay is starting",
        RelayState::PairingRejected => "Windows local pairing was rejected",
        RelayState::Incompatible => "Teamy Codex relay version or identity mismatch",
        RelayState::Unreachable => "Teamy Codex relay is unreachable",
        RelayState::Paired => "paired locally",
        RelayState::DeliveryReady => "delivery ready",
    }
}

fn selected() -> Result<Uuid, RelayState> {
    managed::selection()
        .map_err(|error| {
            tracing::warn!(%error, "could not read Dot bridge connection selection");
            RelayState::Incompatible
        })?
        .ok_or(RelayState::NotConfigured)
}

pub(crate) async fn inspect() -> Result<Paired, RelayState> {
    let id = selected()?;
    let exe = Action::EnsureRunning.executable().map_err(|error| {
        tracing::warn!(%error, "could not locate sibling teamy-codex executable");
        RelayState::Unreachable
    })?;
    managed::probe(id, &exe).await
}

pub(crate) async fn connect(scope: Option<&CancellationScope>) -> Result<Paired, RelayState> {
    connect_with_stop(scope, None).await
}

pub(crate) async fn connect_with_stop(
    scope: Option<&CancellationScope>,
    stop: Option<&Arc<AtomicBool>>,
) -> Result<Paired, RelayState> {
    let id = selected()?;
    let exe = Action::EnsureRunning.executable().map_err(|error| {
        tracing::warn!(%error, "could not locate sibling teamy-codex executable");
        RelayState::Unreachable
    })?;
    let mut launcher = Action::EnsureRunning.spawn(id).map_err(|error| {
        tracing::warn!(%error, "could not spawn teamy-codex dot-jobs ensure-running");
        RelayState::Unreachable
    })?;
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let code = loop {
        if scope.is_some_and(CancellationScope::is_cancelled)
            || stop.is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            if let Err(error) = launcher.terminate() {
                tracing::warn!(%error, "could not terminate cancelled ensure-running launcher");
            }
            return Err(RelayState::Stopped);
        }
        match launcher.try_wait() {
            Ok(Some(code)) => break code,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "failed checking ensure-running launcher status");
                let _ = launcher.terminate();
                return Err(RelayState::Unreachable);
            }
        }
        if Instant::now() >= deadline {
            tracing::warn!(
                timeout_secs = CONNECT_TIMEOUT.as_secs(),
                "timed out waiting for teamy-codex dot-jobs ensure-running"
            );
            if let Err(error) = launcher.terminate() {
                tracing::warn!(%error, "could not terminate timed-out ensure-running launcher");
            }
            return Err(RelayState::Unreachable);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    if selected()? != id {
        tracing::warn!("selected Dot connection changed while connecting");
        return Err(RelayState::Incompatible);
    }
    if code != 0 {
        tracing::warn!(
            exit_code = code,
            "teamy-codex dot-jobs ensure-running exited non-zero"
        );
        return Err(RelayState::Unreachable);
    }
    managed::probe(id, &exe).await
}

impl BridgeConfig {
    pub const fn ready(&self) -> bool {
        matches!(self.status.state, RelayState::DeliveryReady)
    }

    // A restarted relay or a different selection requires a new consent action.
    pub async fn delivery_lane(&self) -> Result<Paired, RelayState> {
        if !self.ready() {
            return Err(self.status.state);
        }
        let paired = inspect().await?;
        if paired.endpoint != self.endpoint {
            tracing::warn!("Dot relay endpoint changed during active delivery session");
            return Err(RelayState::Incompatible);
        }
        if paired.status.state != RelayState::DeliveryReady {
            tracing::warn!(state = ?paired.status.state, "Dot relay is no longer delivery ready");
            return Err(paired.status.state);
        }
        Ok(paired)
    }
}
