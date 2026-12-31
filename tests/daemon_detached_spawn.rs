//! Regression test verifying that auto-starting the detached daemon never leaks
//! the caller's stdout/stderr pipe handles on Windows.

use eyre::Result;
use eyre::ensure;
use eyre::eyre;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;
use teamy_transcriber::daemon::DaemonClient;
use teamy_transcriber::paths::APP_CACHE_ENV_VAR;
use teamy_transcriber::paths::APP_HOME_ENV_VAR;
use teamy_transcriber::paths::AppHome;
use teamy_transcriber::paths::CacheHome;
use tokio::task::spawn_blocking;
use tokio::time::sleep;
use tokio::time::timeout;

const CHILD_ROLE_ENV: &str = "TEAMY_TRANSCRIBER_PIPE_TEST_CHILD";
const DAEMON_EXE_ENV: &str = "TEAMY_TRANSCRIBER_PIPE_TEST_DAEMON_EXE";

struct StopDaemonOnDrop {
    app_home: AppHome,
}

impl Drop for StopDaemonOnDrop {
    fn drop(&mut self) {
        let home = self.app_home.clone();
        let _ = DaemonClient::block_on(async move {
            if let Some(mut client) = DaemonClient::connect_if_running(&home).await? {
                let _ = client.stop().await;
            }
            Ok(())
        });
    }
}

async fn run_child_autostart_helper() -> Result<()> {
    let daemon_exe = PathBuf::from(
        std::env::var_os(DAEMON_EXE_ENV).expect("child helper must receive daemon executable path"),
    );
    let app_home = AppHome::resolve()?;
    let cache_home = CacheHome::resolve()?;
    let mut client =
        DaemonClient::connect_or_start_with_executable(&daemon_exe, &app_home, &cache_home, 15)
            .await?;
    let status = client.status().await?;
    ensure!(status.running, "spawned daemon reported not running");
    let pid = status
        .pid
        .ok_or_else(|| eyre!("spawned daemon missing PID"))?;
    // Emit the daemon PID onto the caller's piped stdout and exit immediately while the
    // detached daemon stays resident. If the daemon inherited stdout, the parent's pipe
    // read would hang until the 15-minute idle timeout!
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "DAEMON_PID={pid}")?;
    stdout.flush()?;
    Ok(())
}

#[tokio::test]
async fn detached_daemon_does_not_inherit_caller_stdout_pipe() -> Result<()> {
    if std::env::var_os(CHILD_ROLE_ENV).is_some() {
        return run_child_autostart_helper().await;
    }

    let root = tempfile::tempdir()?;
    let app_home = AppHome(root.path().join("app"));
    let cache_home = CacheHome(root.path().join("cache"));
    std::fs::create_dir_all(app_home.as_ref())?;
    std::fs::create_dir_all(cache_home.as_ref())?;
    let _cleanup = StopDaemonOnDrop {
        app_home: app_home.clone(),
    };

    let test_exe = std::env::current_exe()?;
    let daemon_exe = env!("CARGO_BIN_EXE_teamy-transcriber");

    // Spawn the child helper with piped stdout and stderr (exactly like `cmd | ConvertFrom-Json`).
    let child = Command::new(test_exe)
        .args([
            "--exact",
            "detached_daemon_does_not_inherit_caller_stdout_pipe",
            "--nocapture",
        ])
        .env(CHILD_ROLE_ENV, "1")
        .env(DAEMON_EXE_ENV, daemon_exe)
        .env(APP_HOME_ENV_VAR, app_home.as_os_str())
        .env(APP_CACHE_ENV_VAR, cache_home.as_os_str())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    // Reading stdout/stderr to EOF MUST complete promptly once the child exits, proving the
    // detached daemon did NOT inherit the stdout/stderr pipe handles.
    let output = timeout(
        Duration::from_secs(10),
        spawn_blocking(move || child.wait_with_output()),
    )
    .await
    .map_err(|elapsed| {
        eyre!(
            "timed out ({elapsed}) waiting for child stdout pipe EOF; detached daemon likely inherited stdout handle"
        )
    })???;
    let stdout_text = String::from_utf8_lossy(&output.stdout);
    let stderr_text = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.success(),
        "child autostart helper failed (status={:?})\nstdout:\n{stdout_text}\nstderr:\n{stderr_text}",
        output.status
    );
    // With one test thread, libtest prefixes the marker with the test name
    // on the same line. The reported PID must still match live daemon status.
    let pid_line = stdout_text
        .split_ascii_whitespace()
        .find_map(|word| word.strip_prefix("DAEMON_PID="))
        .ok_or_else(|| eyre!("child output did not contain DAEMON_PID marker:\n{stdout_text}"))?;
    let spawned_pid: u32 = pid_line.trim().parse()?;

    // Confirm the detached daemon is STILL running after the child's stdout pipe reached EOF.
    let mut client = DaemonClient::connect_if_running(&app_home)
        .await?
        .ok_or_else(|| eyre!("detached daemon was not reachable after child exit"))?;
    let status = client.status().await?;
    assert!(status.running);
    assert_eq!(status.pid, Some(spawned_pid));

    // Cleanly stop the detached daemon.
    let stop_ack = client.stop().await?;
    assert!(stop_ack.contains("shutdown"));

    // Confirm the daemon exits promptly after stop.
    let mut exited = false;
    for _ in 0..40 {
        if DaemonClient::connect_if_running(&app_home).await?.is_none() {
            exited = true;
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    assert!(exited, "daemon did not exit after stop request");
    Ok(())
}
