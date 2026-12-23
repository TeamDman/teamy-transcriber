#![cfg(feature = "ctmp-provider")]

use cloud_terrastodon_ctmp::CtmpCallRequest;
use cloud_terrastodon_ctmp::CtmpStreamEvent;
use cloud_terrastodon_ctmp::Manifest;
use cloud_terrastodon_ctmp::PROTOCOL;
use cloud_terrastodon_ctmp_vox::CtmpClient;
use cloud_terrastodon_ctmp_vox::StreamLink;
use cloud_terrastodon_ctmp_vox::channel;
use cloud_terrastodon_ctmp_vox::initiator_on;
use eyre::Result;
use eyre::eyre;
use std::process::Stdio;
use std::time::Duration;
use teamy_transcriber::cli::dot_bridge::request_share::DotBridgeRequestShareArgs;
use teamy_transcriber::cli::dot_bridge::status::DotBridgeStatus;
use teamy_transcriber::cli::dot_bridge::status::DotBridgeStatusArgs;

async fn invoke_single_item(
    client: &CtmpClient,
    command_path: &[&str],
    arguments_json: String,
) -> Result<String> {
    let (events, mut replies) = channel();
    let (_keep_controls_open, controls) = channel();
    let request = CtmpCallRequest {
        command_path: command_path.iter().map(|part| (*part).into()).collect(),
        arguments_json,
        pipeline_input_json: None,
        streaming: false,
    };
    let consume = async {
        let mut payload = None;
        loop {
            let frame = replies
                .recv()
                .await?
                .ok_or_else(|| eyre!("no terminal message"))?;
            let mut event = None;
            frame.map(|value| event = Some(value));
            match event {
                Some(CtmpStreamEvent::Item(Ok(encoded))) => {
                    assert!(payload.is_none());
                    payload = Some(encoded);
                }
                Some(CtmpStreamEvent::Completed { .. }) => {
                    return payload.ok_or_else(|| eyre!("stream completed without an item"));
                }
                other => return Err(eyre!("unexpected CTMP event: {other:?}")),
            }
        }
    };
    let (invoked, received) = tokio::join!(client.invoke(request, events, controls), consume);
    assert!(invoked?);
    received
}

#[tokio::test]
async fn binary_exports_and_serves_a_read_only_v3_operation() -> Result<()> {
    let exe = env!("CARGO_BIN_EXE_teamy-transcriber");
    tokio::time::timeout(Duration::from_secs(12), async {
        let mut export = tokio::process::Command::new(exe);
        let exported = export
            .arg("--ctmp-export")
            .kill_on_drop(true)
            .output()
            .await?;
        eyre::ensure!(
            exported.status.success(),
            "manifest export failed: {}",
            String::from_utf8_lossy(&exported.stderr)
        );
        let manifest = Manifest::decode(&exported.stdout)?;
        assert_eq!(manifest.protocol, PROTOCOL);

        let home = std::env::temp_dir().join(format!("teamy-ctmp-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&home)?;
        let home = FixtureHome(home);
        // The app-owned routing selection is shared with the CTMP process.
        // Compare against a read-only probe instead of assuming a fresh machine.
        let probe = tokio::process::Command::new(exe)
            .args(["--output-format", "json", "dot-bridge", "status"])
            .output()
            .await?;
        assert!(probe.status.success());
        let expected: DotBridgeStatus = facet_json::from_slice(&probe.stdout)?;
        let mut child = tokio::process::Command::new(exe)
            .env("TEAMY_TRANSCRIBER_HOME_DIR", &home.0)
            .arg("--ctmp-serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .env_remove("TEAMY_DOT_BRIDGE_ADDRESS")
            .env_remove("TEAMY_DOT_BRIDGE_PAIRING")
            .kill_on_drop(true)
            .spawn()?;
        let link = StreamLink::new(child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let client = initiator_on(link)
            .establish::<CtmpClient>()
            .await
            .map_err(|e| eyre!("Vox: {e:?}"))?;
        assert_eq!(client.describe().await?, manifest.encode()?);

        let status_json = invoke_single_item(
            &client,
            &["teamy-transcriber", "dot-bridge", "status"],
            facet_json::to_string(&DotBridgeStatusArgs {})?,
        )
        .await?;
        let status: DotBridgeStatus = facet_json::from_str(&status_json)?;
        assert_eq!(status, expected);

        let prompt_json = invoke_single_item(
            &client,
            &["teamy-transcriber", "dot-bridge", "request-share"],
            facet_json::to_string(&DotBridgeRequestShareArgs {})?,
        )
        .await?;
        assert!(prompt_json.contains("Requested"));

        let docs_json = invoke_single_item(
            &client,
            &["teamy-transcriber", "document", "list"],
            r"{}".into(),
        )
        .await?;
        assert_eq!(docs_json, "[]");

        let utterances_json =
            invoke_single_item(&client, &["teamy-transcriber", "utterances"], r"{}".into()).await?;
        assert_eq!(utterances_json, "[]");

        let recording_json = invoke_single_item(
            &client,
            &["teamy-transcriber", "recording", "show"],
            r"{}".into(),
        )
        .await?;
        assert!(recording_json.contains("\"desired_state\""));

        let windows_json = invoke_single_item(
            &client,
            &["teamy-transcriber", "window", "list"],
            r"{}".into(),
        )
        .await?;
        assert!(windows_json.starts_with('['));

        let marker = home.0.join("dot-share-request");
        assert_eq!(std::fs::read(marker)?, Vec::<u8>::new());
        assert_eq!(std::fs::read_dir(&home.0)?.count(), 1);
        drop(client);
        child.kill().await?;
        Ok::<(), eyre::Report>(())
    })
    .await?
}

struct FixtureHome(std::path::PathBuf);

impl Drop for FixtureHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join("dot-share-request"));
        let _ = std::fs::remove_dir(&self.0);
    }
}
