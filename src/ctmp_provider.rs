use crate::cli::Cli;
use crate::cli::daemon::backlog::DaemonBacklogArgs;
use crate::cli::daemon::status::DaemonStatusArgs;
use crate::cli::daemon::stop::DaemonStopArgs;
use crate::cli::document::list::DocumentListArgs;
use crate::cli::document::show::DocumentShowArgs;
#[cfg(feature = "dot")]
use crate::cli::dot_bridge::request_share::DotBridgeRequestShareArgs;
#[cfg(feature = "dot")]
use crate::cli::dot_bridge::status::DotBridgeStatusArgs;
use crate::cli::listen::ListenArgs;
use crate::cli::microphone::transcribe::MicrophoneTranscribeArgs;
#[cfg(feature = "tinyasr-cpu")]
use crate::cli::model::compare::ModelCompareArgs;
use crate::cli::model::show::ModelShowArgs;
use crate::cli::model::speech::ModelSpeechArgs;
use crate::cli::recording::show::RecordingShowArgs;
use crate::cli::recording::start::RecordingStartArgs;
use crate::cli::recording::stop::RecordingStopArgs;
use crate::cli::recording::toggle::RecordingToggleArgs;
use crate::cli::status::StatusArgs;
use crate::cli::transcribe::TranscribeArgs;
use crate::cli::utterances::UtterancesArgs;
use crate::cli::window::capture::WindowCaptureArgs;
use crate::cli::window::focus::WindowFocusArgs;
use crate::cli::window::hide::WindowHideArgs;
use crate::cli::window::list::WindowListArgs;
use crate::cli::window::page::WindowPageArgs;
use crate::cli::window::show::WindowShowArgs;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use cloud_terrastodon_ctmp::Command as CtmpCommand;
use cloud_terrastodon_ctmp::CtmpCallRequest;
use cloud_terrastodon_ctmp::CtmpControlMessage;
use cloud_terrastodon_ctmp::CtmpStreamEvent;
use cloud_terrastodon_ctmp::Manifest;
use cloud_terrastodon_ctmp::ModDescriptor;
use cloud_terrastodon_ctmp::Output;
use cloud_terrastodon_ctmp::PROTOCOL;
use cloud_terrastodon_ctmp::TypeGraph;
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
use facet::Facet;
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
    let config = figue::builder::<Cli>()?.build();
    let mut types = TypeGraph::new("teamy-transcriber");
    let mut root = CtmpCommand::new("teamy-transcriber", &["transcriber"]);
    root.reflect::<Cli>(&config.schema, &mut types)?;
    let text_result = types.export(<std::result::Result<String, String>>::SHAPE)?;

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
    let mic_contract = microphone
        .contract
        .as_mut()
        .ok_or_else(|| eyre!("missing microphone contract"))?;
    mic_contract.output = Output::Stream(text_result.clone());
    // Cooperative capture pause/resume is not implemented in live_microphone; do not advertise it.
    microphone.supports_pause = false;

    let listen = root
        .children
        .iter_mut()
        .find(|node| node.name == "listen")
        .ok_or_else(|| eyre!("CTMP listen stream missing from the CLI catalogue"))?;
    let listen_contract = listen
        .contract
        .as_mut()
        .ok_or_else(|| eyre!("missing listen contract"))?;
    listen_contract.output = Output::Stream(text_result);
    listen.supports_pause = false;

    let descriptor = ModDescriptor {
        id: "teamy-transcriber".into(),
        commands: vec![root],
        things: types.finish(),
    };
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

async fn emit_value<T: Facet<'static>>(events: &Sender<CtmpStreamEvent>, value: &T) -> Result<()> {
    events
        .send(CtmpStreamEvent::Item(Ok(facet_json::to_string(value)?)))
        .await?;
    Ok(())
}

async fn emit_stream_result(events: &Sender<CtmpStreamEvent>, outcome: Result<()>) -> Result<()> {
    if let Err(error) = outcome {
        let row: std::result::Result<String, String> = Err(format!("{error:#}"));
        events
            .send(CtmpStreamEvent::Item(Ok(facet_json::to_string(&row)?)))
            .await?;
    }
    Ok(())
}

async fn invoke_op<A>(
    arguments_json: &str,
    service: &A::Service,
    token: &CancellationToken,
    events: &Sender<CtmpStreamEvent>,
) -> Result<()>
where
    A: ProviderOperation<Error = eyre::Report> + Facet<'static>,
    A::Service: Sync,
    A::Output: Facet<'static>,
{
    let args: A = facet_json::from_str(arguments_json)?;
    let value = token
        .with_async_scope(async |scope| ProviderOperation::invoke(args, service, &scope).await)
        .await?;
    emit_value(events, &value).await
}

#[expect(
    clippy::too_many_lines,
    reason = "CTMP dispatch table matches each supported command path explicitly"
)]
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
    let json = request.arguments_json.as_str();
    match path.as_slice() {
        ["teamy-transcriber", "microphone", "transcribe"] => {
            let args = facet_json::from_str::<MicrophoneTranscribeArgs>(json)?;
            let capture = token.clone();
            let stream_events = events.clone();
            let outcome = spawn_blocking(move || {
                capture.with_scope(|scope| args.stream(&scope, stream_events))
            })
            .await?;
            emit_stream_result(&events, outcome).await?;
        }
        ["teamy-transcriber", "listen"] => {
            let args = facet_json::from_str::<ListenArgs>(json)?;
            let capture = token.clone();
            let stream_events = events.clone();
            let outcome = spawn_blocking(move || {
                capture.with_scope(|scope| args.stream(&scope, stream_events))
            })
            .await?;
            emit_stream_result(&events, outcome).await?;
        }
        ["teamy-transcriber", "recording", "show"] => {
            invoke_op::<RecordingShowArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "recording", "start"] => {
            invoke_op::<RecordingStartArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "recording", "stop"] => {
            invoke_op::<RecordingStopArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "recording", "toggle"] => {
            invoke_op::<RecordingToggleArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "document", "list"] => {
            invoke_op::<DocumentListArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "document", "show"] => {
            invoke_op::<DocumentShowArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "utterances"] => {
            invoke_op::<UtterancesArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "window", "list"] => {
            invoke_op::<WindowListArgs>(json, &(), &token, &events).await?;
        }
        ["teamy-transcriber", "window", "page"] => {
            invoke_op::<WindowPageArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "window", "capture"] => {
            invoke_op::<WindowCaptureArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "window", "show"] => {
            invoke_op::<WindowShowArgs>(json, &(), &token, &events).await?;
        }
        ["teamy-transcriber", "window", "focus"] => {
            invoke_op::<WindowFocusArgs>(json, &(), &token, &events).await?;
        }
        ["teamy-transcriber", "window", "hide"] => {
            invoke_op::<WindowHideArgs>(json, &(), &token, &events).await?;
        }
        #[cfg(feature = "dot")]
        ["teamy-transcriber", "dot-bridge", "request-share"] => {
            invoke_op::<DotBridgeRequestShareArgs>(json, &AppHome::resolve()?, &token, &events)
                .await?;
        }
        #[cfg(feature = "dot")]
        ["teamy-transcriber", "dot-bridge", "status"] => {
            invoke_op::<DotBridgeStatusArgs>(json, &(), &token, &events).await?;
        }
        ["teamy-transcriber", "model", "speech"] => {
            let service = (AppHome::resolve()?, CacheHome::resolve()?);
            invoke_op::<ModelSpeechArgs>(json, &service, &token, &events).await?;
        }
        #[cfg(feature = "tinyasr-cpu")]
        ["teamy-transcriber", "model", "compare"] => {
            let service = (AppHome::resolve()?, CacheHome::resolve()?);
            invoke_op::<ModelCompareArgs>(json, &service, &token, &events).await?;
        }
        ["teamy-transcriber", "model", "show"] => {
            let service = (AppHome::resolve()?, CacheHome::resolve()?);
            invoke_op::<ModelShowArgs>(json, &service, &token, &events).await?;
        }
        ["teamy-transcriber", "transcribe"] => {
            let service = (AppHome::resolve()?, CacheHome::resolve()?);
            invoke_op::<TranscribeArgs>(json, &service, &token, &events).await?;
        }
        ["teamy-transcriber", "daemon", "status"] => {
            invoke_op::<DaemonStatusArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "status"] => {
            invoke_op::<StatusArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "daemon", "backlog"] => {
            invoke_op::<DaemonBacklogArgs>(json, &AppHome::resolve()?, &token, &events).await?;
        }
        ["teamy-transcriber", "daemon", "stop"] => {
            invoke_op::<DaemonStopArgs>(json, &AppHome::resolve()?, &token, &events).await?;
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
    use cloud_terrastodon_ctmp::Thing;
    use cloud_terrastodon_registry::Effect;

    #[test]
    fn manifest_describes_capture_voice_and_enabled_operations() -> Result<()> {
        let manifest = registration()?;
        let decoded = Manifest::decode(manifest.encode()?.as_bytes())?;
        let descriptor = &decoded.mods[0];
        let root = &descriptor.commands[0];

        for path in [
            "model speech",
            #[cfg(feature = "tinyasr-cpu")]
            "model compare",
            "recording show",
            "recording start",
            "recording stop",
            "recording toggle",
            "document list",
            "document show",
            "utterances",
            "listen",
            "transcribe",
            "daemon status",
            "daemon backlog",
            "daemon stop",
            "status",
            "window list",
            "window page",
            "window capture",
            "window show",
            "window focus",
            "window hide",
        ] {
            let node = path
                .split_whitespace()
                .try_fold(root, |parent, name| parent.child(name))
                .unwrap_or_else(|| panic!("missing transcriber command {path}"));
            let contract = node
                .contract
                .as_ref()
                .unwrap_or_else(|| panic!("missing contract on {path}"));
            assert!(
                !matches!(contract.output, Output::Unavailable),
                "{path} has unavailable output metadata"
            );
        }

        for stream_node in [
            root.child("listen").unwrap(),
            root.child("microphone")
                .unwrap()
                .child("transcribe")
                .unwrap(),
        ] {
            let Output::Stream(item_type) = &stream_node.contract.as_ref().unwrap().output else {
                panic!("expected stream output on {}", stream_node.name);
            };
            assert!(matches!(
                descriptor.things.get(item_type),
                Some(Thing::Result { ok, error }) if ok == "core::String" && error == "core::String"
            ));
            assert!(!stream_node.supports_pause);
        }

        assert_eq!(root.child("dot-bridge").is_some(), cfg!(feature = "dot"));

        let transcribe = root.child("transcribe").unwrap().contract.as_ref().unwrap();
        assert!(matches!(transcribe.output, Output::Value(_)));
        assert_eq!(transcribe.effects, [Effect::Read, Effect::Write]);
        Ok(())
    }

    #[cfg(feature = "dot")]
    #[test]
    fn dot_manifest_exposes_status_and_prompt_without_authorizing_delivery() -> Result<()> {
        let manifest = registration()?;
        let root = &manifest.mods[0].commands[0];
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

    #[test]
    fn transcribe_contract_exports_structured_value_and_validates_payloads() -> Result<()> {
        use crate::cli::transcribe::TranscribeFileOutput;
        use crate::cli::transcribe::TranscribeOutput;
        use crate::cli::transcribe::TranscribeSegment;
        use cloud_terrastodon_ctmp::validate_ctmp_payload;
        use std::path::PathBuf;

        let manifest = registration()?;
        let decoded = Manifest::decode(manifest.encode()?.as_bytes())?;
        let descriptor = &decoded.mods[0];
        let root = &descriptor.commands[0];
        let transcribe = root.child("transcribe").expect("missing transcribe node");
        let contract = transcribe
            .contract
            .as_ref()
            .expect("missing transcribe contract");
        let Output::Value(output_type_id) = &contract.output else {
            panic!(
                "expected Output::Value for transcribe, got {:?}",
                contract.output
            );
        };

        let request = CtmpCallRequest {
            command_path: vec!["teamy-transcriber".into(), "transcribe".into()],
            arguments_json: r#"{"sources":["clip.wav"],"phonemes":true}"#.into(),
            pipeline_input_json: None,
            streaming: false,
        };
        request.validate(descriptor)?;
        let decoded_args: TranscribeArgs = facet_json::from_str(&request.arguments_json)?;
        assert_eq!(decoded_args.sources, vec!["clip.wav".to_owned()]);
        assert!(decoded_args.phonemes);
        assert_eq!(decoded_args.output, None);

        let sample_output = TranscribeOutput::from_files(
            vec![TranscribeFileOutput {
                chunk_count: 1,
                source: Some("clip.wav".into()),
                recording_id: "00000000-0000-0000-0000-000000000001".into(),
                text: "həloʊ".into(),
                phonemes: Some("həloʊ".into()),
                no_speech: false,
                segments: vec![TranscribeSegment {
                    start_ms: 0,
                    end_ms: 600,
                    text: "həloʊ".into(),
                }],
                output_path: Some(PathBuf::from("out.txt")),
            }],
            true,
        );
        let output_json = facet_json::to_string(&sample_output)?;
        validate_ctmp_payload(descriptor, output_type_id, &output_json)?;
        Ok(())
    }

    #[test]
    fn listen_args_repro_empty_ctmp_payload_validates_and_decodes() -> Result<()> {
        let manifest = registration()?;
        let descriptor = &manifest.mods[0];
        let request = CtmpCallRequest {
            command_path: vec!["teamy-transcriber".into(), "listen".into()],
            arguments_json: "{}".into(),
            pipeline_input_json: None,
            streaming: true,
        };
        request.validate(descriptor)?;
        let decoded: ListenArgs = facet_json::from_str(&request.arguments_json)?;
        assert_eq!(decoded.device_id, None);
        assert!(!decoded.save());
        Ok(())
    }

    #[test]
    fn listen_args_save_flag_validates_and_defaults_to_false() -> Result<()> {
        let manifest = registration()?;
        let descriptor = &manifest.mods[0];
        let request = CtmpCallRequest {
            command_path: vec!["teamy-transcriber".into(), "listen".into()],
            arguments_json: r#"{"save":true,"duration_ms":5000}"#.into(),
            pipeline_input_json: None,
            streaming: true,
        };
        request.validate(descriptor)?;
        let decoded: ListenArgs = facet_json::from_str(&request.arguments_json)?;
        assert!(decoded.save());
        Ok(())
    }

    #[test]
    fn listen_args_repro_outer_field_only_validates_and_decodes() -> Result<()> {
        let manifest = registration()?;
        let descriptor = &manifest.mods[0];
        let request = CtmpCallRequest {
            command_path: vec!["teamy-transcriber".into(), "listen".into()],
            arguments_json: r#"{"device_id":"mic-1"}"#.into(),
            pipeline_input_json: None,
            streaming: true,
        };
        request.validate(descriptor)?;
        let decoded: ListenArgs = facet_json::from_str(&request.arguments_json)?;
        assert_eq!(decoded.device_id.as_deref(), Some("mic-1"));
        Ok(())
    }

    #[test]
    fn listen_args_contrast_flattened_field_validates_and_decodes() -> Result<()> {
        let manifest = registration()?;
        let descriptor = &manifest.mods[0];
        let request = CtmpCallRequest {
            command_path: vec!["teamy-transcriber".into(), "listen".into()],
            arguments_json: r#"{"mode":"phonemes","duration_ms":5000,"keep_recording":true}"#
                .into(),
            pipeline_input_json: None,
            streaming: true,
        };
        request.validate(descriptor)?;
        let decoded: ListenArgs = facet_json::from_str(&request.arguments_json)?;
        assert_eq!(decoded.device_id, None);
        assert!(!decoded.save());
        Ok(())
    }

    #[test]
    fn microphone_transcribe_args_repro_empty_ctmp_payload_validates_and_decodes() -> Result<()> {
        let manifest = registration()?;
        let descriptor = &manifest.mods[0];
        let request = CtmpCallRequest {
            command_path: vec![
                "teamy-transcriber".into(),
                "microphone".into(),
                "transcribe".into(),
            ],
            arguments_json: "{}".into(),
            pipeline_input_json: None,
            streaming: true,
        };
        request.validate(descriptor)?;
        let decoded: MicrophoneTranscribeArgs = facet_json::from_str(&request.arguments_json)?;
        assert_eq!(decoded.device_id, None);
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "integration test validates every zero-required-arg CTMP command against the exported manifest"
    )]
    fn all_transcribe_args_and_ctmp_commands_match_manifest_and_decode_minimal_payloads()
    -> Result<()> {
        use crate::cli::playback::transcribe::PlaybackTranscribeArgs;
        use crate::cli::transcript::live::TranscriptLiveArgs;

        fn check_empty<T: Facet<'static>>(
            descriptor: &ModDescriptor,
            path: &[&str],
            streaming: bool,
        ) -> Result<()> {
            let request = CtmpCallRequest {
                command_path: path.iter().map(|s| (*s).to_owned()).collect(),
                arguments_json: "{}".into(),
                pipeline_input_json: None,
                streaming,
            };
            request.validate(descriptor)?;
            let _decoded: T = facet_json::from_str(&request.arguments_json)?;
            Ok(())
        }

        let manifest = registration()?;
        let descriptor = &manifest.mods[0];
        let root = &descriptor.commands[0];

        // Every reflected CLI argument name must exist in the command's exported input record so
        // ForeignInvocation::invoke can serialize every bound CLI argument without mismatch.
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if let Some(contract) = &node.contract
                && !matches!(contract.output, Output::Unavailable)
            {
                let Some(Thing::Record(fields)) = descriptor.things.get(&contract.input) else {
                    panic!(
                        "expected Thing::Record input for CTMP command {}",
                        node.name
                    );
                };
                for arg in &node.arguments {
                    assert!(
                        fields.contains_key(&arg.name),
                        "CTMP command {} argument {:?} missing from exported Thing::Record fields {:?}",
                        node.name,
                        arg.name,
                        fields.keys().collect::<Vec<_>>()
                    );
                }
            }
            stack.extend(&node.children);
        }

        // Every zero-required-arg CTMP command must both validate and decode `{}`.
        check_empty::<ListenArgs>(descriptor, &["teamy-transcriber", "listen"], true)?;
        check_empty::<MicrophoneTranscribeArgs>(
            descriptor,
            &["teamy-transcriber", "microphone", "transcribe"],
            true,
        )?;
        check_empty::<RecordingShowArgs>(
            descriptor,
            &["teamy-transcriber", "recording", "show"],
            false,
        )?;
        check_empty::<RecordingStartArgs>(
            descriptor,
            &["teamy-transcriber", "recording", "start"],
            false,
        )?;
        check_empty::<RecordingStopArgs>(
            descriptor,
            &["teamy-transcriber", "recording", "stop"],
            false,
        )?;
        check_empty::<RecordingToggleArgs>(
            descriptor,
            &["teamy-transcriber", "recording", "toggle"],
            false,
        )?;
        check_empty::<DocumentListArgs>(
            descriptor,
            &["teamy-transcriber", "document", "list"],
            false,
        )?;
        check_empty::<DocumentShowArgs>(
            descriptor,
            &["teamy-transcriber", "document", "show"],
            false,
        )?;
        check_empty::<UtterancesArgs>(descriptor, &["teamy-transcriber", "utterances"], false)?;
        check_empty::<WindowListArgs>(descriptor, &["teamy-transcriber", "window", "list"], false)?;
        #[cfg(feature = "dot")]
        check_empty::<DotBridgeStatusArgs>(
            descriptor,
            &["teamy-transcriber", "dot-bridge", "status"],
            false,
        )?;
        check_empty::<ModelSpeechArgs>(
            descriptor,
            &["teamy-transcriber", "model", "speech"],
            false,
        )?;
        check_empty::<ModelShowArgs>(descriptor, &["teamy-transcriber", "model", "show"], false)?;
        check_empty::<TranscribeArgs>(descriptor, &["teamy-transcriber", "transcribe"], false)?;
        check_empty::<DaemonStatusArgs>(
            descriptor,
            &["teamy-transcriber", "daemon", "status"],
            false,
        )?;
        check_empty::<DaemonBacklogArgs>(
            descriptor,
            &["teamy-transcriber", "daemon", "backlog"],
            false,
        )?;
        check_empty::<DaemonStopArgs>(descriptor, &["teamy-transcriber", "daemon", "stop"], false)?;
        check_empty::<StatusArgs>(descriptor, &["teamy-transcriber", "status"], false)?;

        let playback: PlaybackTranscribeArgs = facet_json::from_str("{}")?;
        assert_eq!(playback.device_id, None);
        let live: TranscriptLiveArgs = facet_json::from_str("{}")?;
        assert_eq!(live.mic_device_id, None);
        assert_eq!(live.playback_device_id, None);
        Ok(())
    }
}
