use crate::cli::Cli;
use crate::cli::dot_bridge::request_share::DotBridgeRequestShareArgs;
use crate::cli::dot_bridge::status::DotBridgeStatusArgs;
use crate::cli::microphone::transcribe::MicrophoneTranscribeArgs;
use crate::cli::model::show::ModelShowArgs;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use cloud_terrastodon_ctmp::CtmpCallRequest;
use cloud_terrastodon_ctmp::CtmpControlMessage;
use cloud_terrastodon_ctmp::CtmpStreamEvent;
use cloud_terrastodon_ctmp::Manifest;
use cloud_terrastodon_ctmp::ModDescriptor;
use cloud_terrastodon_ctmp::Output;
use cloud_terrastodon_ctmp::PROTOCOL;
use cloud_terrastodon_ctmp_vox::CtmpService;
use cloud_terrastodon_ctmp_vox::CtmpServiceDispatcher;
use cloud_terrastodon_ctmp_vox::Rx;
use cloud_terrastodon_ctmp_vox::StreamLink;
use cloud_terrastodon_ctmp_vox::Tx;
use cloud_terrastodon_ctmp_vox::acceptor_on;
use cloud_terrastodon_ctmp_vox::dispatch;
use cloud_terrastodon_registry::ProviderOperation;
use eyre::Result;
use eyre::eyre;
use std::collections::BTreeMap;
use std::future::ready;
use std::io::Write;
use std::io::stderr;
use std::io::stdout;
use std::sync::Arc;
use teamy_cancellation::CancellationToken;
use tokio::runtime::Builder;
use tokio::sync::mpsc::Receiver;
use tokio::sync::mpsc::Sender;
use tokio::task::spawn_blocking;

fn registration() -> Result<Manifest> {
    let mut descriptor = ModDescriptor::from_cli::<Cli>("teamy-transcriber", &["transcriber"])?;
    let root = descriptor
        .commands
        .first_mut()
        .ok_or_else(|| eyre!("CTMP root command missing from the CLI catalogue"))?;
    let microphone = root
        .children
        .iter_mut()
        .find(|node| node.name == "microphone")
        .and_then(|node| {
            node.children
                .iter_mut()
                .find(|child| child.name == "transcribe")
        })
        .ok_or_else(|| eyre!("CTMP microphone stream missing from the CLI catalogue"))?;
    let contract = microphone
        .contract
        .as_mut()
        .ok_or_else(|| eyre!("missing microphone contract"))?;
    let Output::Value(ty) = &contract.output else {
        return Err(eyre!("missing microphone line type"));
    };
    contract.output = Output::Stream(ty.clone());
    // Cooperative capture pause/resume is not implemented in live_microphone; do not advertise it.
    microphone.supports_pause = false;
    Ok(Manifest {
        protocol: PROTOCOL,
        provider: env!("CARGO_PKG_NAME").into(),
        version: env!("CARGO_PKG_VERSION").into(),
        mods: vec![descriptor],
        dependencies: BTreeMap::new(),
    })
}

#[derive(Clone)]
struct Provider {
    manifest: Arc<Manifest>,
    description: String,
}

struct CancelOnDrop(Option<CancellationToken>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(token) = self.0.take() {
            token.request_cancel("CTMP invocation dropped");
        }
    }
}

fn watch_controls(mut controls: Receiver<CtmpControlMessage>, token: CancellationToken) {
    tokio::spawn(async move {
        while let Some(control) = controls.recv().await {
            if matches!(control, CtmpControlMessage::Cancel { .. }) {
                token.request_cancel("CTMP operation cancelled by caller");
                return;
            }
        }
        token.request_cancel("CTMP control channel closed");
    });
}

async fn invoke(
    request: CtmpCallRequest,
    events: Sender<CtmpStreamEvent>,
    controls: Receiver<CtmpControlMessage>,
) -> Result<Option<String>> {
    let path = request
        .command_path
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let token = CancellationToken::new();
    let mut on_disconnect = CancelOnDrop(Some(token.clone()));
    watch_controls(controls, token.clone());
    match path.as_slice() {
        ["teamy-transcriber", "microphone", "transcribe"] => {
            let args = facet_json::from_str::<MicrophoneTranscribeArgs>(&request.arguments_json)?;
            let capture = token.clone();
            spawn_blocking(move || capture.with_scope(|scope| args.stream(&scope, events)))
                .await??;
        }
        ["teamy-transcriber", "dot-bridge", "request-share"] => {
            let args: DotBridgeRequestShareArgs = facet_json::from_str(&request.arguments_json)?;
            let home = AppHome::resolve()?;
            let reply = token
                .with_async_scope(async |scope| args.invoke(&home, &scope).await)
                .await?;
            events
                .send(CtmpStreamEvent::Item(Ok(facet_json::to_string(&reply)?)))
                .await?;
        }
        ["teamy-transcriber", "dot-bridge", "status"] => {
            let args: DotBridgeStatusArgs = facet_json::from_str(&request.arguments_json)?;
            let state = token
                .with_async_scope(async |scope| args.invoke(&(), &scope).await)
                .await?;
            events
                .send(CtmpStreamEvent::Item(Ok(facet_json::to_string(&state)?)))
                .await?;
        }
        ["teamy-transcriber", "model", "show"] => {
            let args: ModelShowArgs = facet_json::from_str(&request.arguments_json)?;
            let service = (AppHome::resolve()?, CacheHome::resolve()?);
            let model = token
                .with_async_scope(async |scope| {
                    ProviderOperation::invoke(args, &service, &scope).await
                })
                .await?;
            events
                .send(CtmpStreamEvent::Item(Ok(facet_json::to_string(&model)?)))
                .await?;
        }
        _ => return Err(eyre!("unsupported operation for this CTMP provider")),
    }
    on_disconnect.0 = None;
    Ok(None)
}

impl CtmpService for Provider {
    fn describe(&self) -> impl Future<Output = String> {
        ready(self.description.clone())
    }

    async fn invoke(
        &self,
        request: CtmpCallRequest,
        events: Tx<CtmpStreamEvent>,
        control: Rx<CtmpControlMessage>,
    ) -> bool {
        let Some(root_mod) = self.manifest.mods.first() else {
            tracing::error!("CTMP provider manifest contains no mod descriptor");
            return false;
        };
        dispatch(root_mod, request, events, control, invoke).await
    }
}

pub(crate) fn run(flag: &str) -> Result<()> {
    let manifest = Arc::new(registration()?);
    let description = manifest.encode()?;
    match flag {
        "--ctmp-export" => stdout().lock().write_all(description.as_bytes())?,
        "--ctmp-serve" => {
            let _initialized = tracing_subscriber::fmt()
                .with_writer(stderr)
                .with_ansi(false)
                .try_init();
            Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let connection =
                        acceptor_on(StreamLink::stdio().max_receive_frame_bytes(1024 * 1024))
                            .on_lane(CtmpServiceDispatcher::new(Provider {
                                manifest,
                                description,
                            }))
                            .establish_connection()
                            .await
                            .map_err(|error| eyre!("CTMP connection failed: {error:?}"))?;
                    connection.closed().await;
                    Ok::<(), eyre::Report>(())
                })?;
        }
        _ => {
            return Err(eyre!(
                "CTMP v3 uses --ctmp-serve; reinstall the mod from this executable"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud_terrastodon_registry::Effect;

    #[test]
    fn manifest_describes_capture_and_read_only_dot_status() -> Result<()> {
        let manifest = registration()?;
        let decoded = Manifest::decode(manifest.encode()?.as_bytes())?;
        let root = &decoded.mods[0].commands[0];
        let mic = root
            .child("microphone")
            .unwrap()
            .child("transcribe")
            .unwrap();
        assert!(matches!(
            mic.contract.as_ref().unwrap().output,
            Output::Stream(_)
        ));
        assert!(!mic.supports_pause);
        let bridge = root.child("dot-bridge").unwrap();
        assert_eq!(bridge.children.len(), 4);
        let connect = bridge.child("connect").unwrap().contract.as_ref().unwrap();
        assert!(matches!(connect.output, Output::Unavailable));
        let send = bridge.child("send").unwrap().contract.as_ref().unwrap();
        assert!(matches!(send.output, Output::Unavailable));
        let request = bridge
            .child("request-share")
            .unwrap()
            .contract
            .as_ref()
            .unwrap();
        assert_eq!(request.effects, [Effect::Write]);
        let status = bridge.child("status").unwrap().contract.as_ref().unwrap();
        assert!(matches!(status.output, Output::Value(_)));
        assert_eq!(status.effects, [Effect::Read]);
        Ok(())
    }
}
