#![cfg(feature = "ctmp-provider")]

#[cfg(feature = "tinyasr-cpu")]
#[path = "ctmp_provider/speech.rs"]
mod speech;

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
#[cfg(feature = "dot")]
use teamy_transcriber::cli::dot_bridge::request_share::DotBridgeRequestShareArgs;
#[cfg(feature = "dot")]
use teamy_transcriber::cli::dot_bridge::status::DotBridgeStatus;
#[cfg(feature = "dot")]
use teamy_transcriber::cli::dot_bridge::status::DotBridgeStatusArgs;
use teamy_transcriber::daemon::DaemonStatusReport;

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

#[cfg(feature = "dot")]
async fn check_dot_operations(client: &CtmpClient, home: &FixtureHome) -> Result<()> {
    // Compare the same read-only operation in both entry points.
    let probe = tokio::process::Command::new(env!("CARGO_BIN_EXE_teamy-transcriber"))
        .env("TEAMY_TRANSCRIBER_HOME_DIR", &home.0)
        .args(["--output-format", "json", "dot-bridge", "status"])
        .output()
        .await?;
    assert!(probe.status.success());
    let expected: DotBridgeStatus = facet_json::from_slice(&probe.stdout)?;
    let status_json = invoke_single_item(
        client,
        &["teamy-transcriber", "dot-bridge", "status"],
        facet_json::to_string(&DotBridgeStatusArgs {})?,
    )
    .await?;
    let status: DotBridgeStatus = facet_json::from_str(&status_json)?;
    assert_eq!(status, expected);

    let prompt_json = invoke_single_item(
        client,
        &["teamy-transcriber", "dot-bridge", "request-share"],
        facet_json::to_string(&DotBridgeRequestShareArgs {})?,
    )
    .await?;
    assert!(prompt_json.contains("Requested"));
    Ok(())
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

        #[cfg(feature = "dot")]
        check_dot_operations(&client, &home).await?;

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
        assert_eq!(marker.exists(), cfg!(feature = "dot"));
        #[cfg(feature = "dot")]
        assert_eq!(std::fs::read(marker)?, Vec::<u8>::new());
        assert_eq!(
            std::fs::read_dir(&home.0)?.count(),
            usize::from(cfg!(feature = "dot"))
        );
        drop(client);
        child.kill().await?;
        Ok::<(), eyre::Report>(())
    })
    .await?
}

#[tokio::test]
async fn daemon_cli_start_serves_status_backlog_and_stops_over_ctmp() -> Result<()> {
    let exe = env!("CARGO_BIN_EXE_teamy-transcriber");
    tokio::time::timeout(Duration::from_secs(15), async {
        let root = tempfile::tempdir()?;
        let app_home = root.path().join("app");
        let cache_home = root.path().join("cache");
        std::fs::create_dir_all(&app_home)?;
        std::fs::create_dir_all(&cache_home)?;

        let mut ctmp = tokio::process::Command::new(exe)
            .env("TEAMY_TRANSCRIBER_HOME_DIR", &app_home)
            .env("TEAMY_TRANSCRIBER_CACHE_DIR", &cache_home)
            .arg("--ctmp-serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let link = StreamLink::new(ctmp.stdout.take().unwrap(), ctmp.stdin.take().unwrap());
        let client = initiator_on(link)
            .establish::<CtmpClient>()
            .await
            .map_err(|e| eyre!("Vox: {e:?}"))?;

        let initial_json = invoke_single_item(
            &client,
            &["teamy-transcriber", "daemon", "status"],
            r"{}".into(),
        )
        .await?;
        let initial_status: DaemonStatusReport = facet_json::from_str(&initial_json)?;
        assert!(!initial_status.running);

        let mut daemon = tokio::process::Command::new(exe)
            .env("TEAMY_TRANSCRIBER_HOME_DIR", &app_home)
            .env("TEAMY_TRANSCRIBER_CACHE_DIR", &cache_home)
            .args(["daemon", "start", "--idle-timeout-minutes", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;

        let mut ready_status = None;
        for _ in 0..80 {
            let status_json = invoke_single_item(
                &client,
                &["teamy-transcriber", "daemon", "status"],
                r"{}".into(),
            )
            .await?;
            let status: DaemonStatusReport = facet_json::from_str(&status_json)?;
            if status.running {
                ready_status = Some(status);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let status =
            ready_status.ok_or_else(|| eyre!("daemon did not become reachable in time"))?;
        assert!(status.running);
        assert_eq!(status.pid, daemon.id());
        assert_eq!(status.idle_timeout_minutes, 0);
        assert!(status.endpoint.is_some());

        let backlog_json = invoke_single_item(
            &client,
            &["teamy-transcriber", "daemon", "backlog"],
            r"{}".into(),
        )
        .await?;
        assert_eq!(backlog_json, "[]");

        let stop_json = invoke_single_item(
            &client,
            &["teamy-transcriber", "daemon", "stop"],
            r"{}".into(),
        )
        .await?;
        assert!(stop_json.contains("shutdown"));

        let exit_status = daemon.wait().await?;
        assert!(exit_status.success());

        drop(client);
        ctmp.kill().await?;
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
