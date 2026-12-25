use super::studio_window_command::StudioWindowCommand;
use super::studio_window_reply::StudioWindowReply;
use tokio::sync::oneshot;

/// In-process or bridge-local window control request paired with its reply channel.
#[derive(Debug)]
pub struct LocalWindowRequest {
    pub command: StudioWindowCommand,
    pub reply: oneshot::Sender<StudioWindowReply>,
}
