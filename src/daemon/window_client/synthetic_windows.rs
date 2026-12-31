//! No hardware or launch. Use a private, random pipe and an isolated app home.
use super::*;
use crate::daemon::daemon_lock_guard::DaemonLockGuard;
use crate::daemon::daemon_transport::read_json_line;
use teamy_cancellation::CancellationToken;
use tokio::io::BufReader;
use tokio::net::windows::named_pipe::ServerOptions;

fn attach(home: &AppHome, scope: &CancellationScope) -> Result<Option<WindowClient>> {
    WindowClient::connect(
        home,
        None,
        SpeechEngine::Whisper,
        &WhisperModelDir::from(home.join("fixture")),
        &Recognition::Words,
        CudaWhisperOptions {
            tf32: false,
            batch_size: 1,
            ..CudaWhisperOptions::default()
        },
        scope,
    )
}

fn register(home: &AppHome, address: &str) -> Result<DaemonLockGuard> {
    let mut lock = DaemonLockGuard::acquire(home)?;
    DaemonEndpoint::new(home, 15, address.to_owned()).publish(home)?;
    lock.set_endpoint_address(address.to_owned());
    Ok(lock)
}

#[test]
fn a_registered_unreachable_owner_prevents_local_fallback() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = AppHome(temp.path().to_path_buf());
    let _lock = register(&home, &DaemonEndpoint::generate_pipe_address())?;
    let error = CancellationToken::new()
        .with_scope(|scope| attach(&home, &scope))
        .err()
        .expect("must fail closed");
    assert!(
        error.to_string().contains("resident daemon is unavailable"),
        "{error:#}"
    );
    assert!(DaemonEndpoint::load(&home)?.is_some());
    Ok(())
}

#[tokio::test]
async fn stop_interrupts_waiting_for_the_resident_before_any_capture() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = AppHome(temp.path().to_path_buf());
    let address = DaemonEndpoint::generate_pipe_address();
    let pipe = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&address)?;
    let _lock = register(&home, &address)?;
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let worker =
        tokio::task::spawn_blocking(move || token.with_scope(|scope| attach(&home, &scope)));
    let limit = Duration::from_secs(5);
    tokio::time::timeout(limit, pipe.connect()).await??;
    let mut reader = BufReader::new(pipe);
    let request =
        tokio::time::timeout(limit, read_json_line::<_, DaemonRequest>(&mut reader)).await??;
    let Some(DaemonRequest::OpenWindowStream {
        cuda: Some(cuda), ..
    }) = request
    else {
        return Err(eyre!("no CUDA options"));
    };
    let native = CudaWhisperOptions::try_from(cuda)?;
    assert!(!native.tf32);
    assert_eq!(native.batch_size, 1);
    // Hold the reservation open without a reply. Stop must close that pipe.
    cancel.request_cancel("synthetic stop");
    let result = tokio::time::timeout(limit, worker).await??;
    assert!(result.is_err());
    let eof =
        tokio::time::timeout(limit, read_json_line::<_, DaemonRequest>(&mut reader)).await??;
    assert!(eof.is_none());
    Ok(())
}
