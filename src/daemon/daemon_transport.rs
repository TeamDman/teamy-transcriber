use eyre::Context;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use tokio::io::AsyncBufRead;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncReadExt as _;
use tokio::io::AsyncWrite;
use tokio::io::AsyncWriteExt;
#[cfg(windows)]
use tokio::net::windows::named_pipe::NamedPipeClient;

/// Maximum JSON line frame accepted on the local daemon IPC channel (64 MiB).
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// Serialize one Facet value as a single newline-delimited JSON line and flush it.
///
/// # Errors
///
/// Returns an error if serialization or writing fails.
pub(crate) async fn write_json_line<W, T>(writer: &mut W, value: &T) -> Result<()>
where
    W: AsyncWrite + Unpin,
    T: Facet<'static>,
{
    let mut encoded = facet_json::to_string(value).wrap_err("serializing daemon IPC frame")?;
    encoded.push('\n');
    writer
        .write_all(encoded.as_bytes())
        .await
        .wrap_err("writing daemon IPC frame")?;
    writer.flush().await.wrap_err("flushing daemon IPC frame")?;
    Ok(())
}

/// Read and decode one newline-delimited JSON line, returning `Ok(None)` on clean EOF.
///
/// # Errors
///
/// Returns an error on oversized frames, I/O errors, or invalid JSON.
pub(crate) async fn read_json_line<R, T>(reader: &mut R) -> Result<Option<T>>
where
    R: AsyncBufRead + Unpin,
    T: Facet<'static>,
{
    let mut line = Vec::new();
    let bytes = reader
        .take((MAX_FRAME_BYTES + 1) as u64)
        .read_until(b'\n', &mut line)
        .await
        .wrap_err("reading daemon IPC frame")?;
    if bytes == 0 {
        return Ok(None);
    }
    ensure!(
        bytes <= MAX_FRAME_BYTES,
        "daemon IPC frame exceeds {MAX_FRAME_BYTES} bytes"
    );
    let json =
        std::str::from_utf8(&line).map_err(|err| eyre::eyre!("invalid daemon IPC frame: {err}"))?;
    if json.trim().is_empty() {
        return Ok(None);
    }
    let decoded = facet_json::from_str::<T>(json.trim_end()).map_err(|err| {
        eyre::eyre!(
            "invalid daemon IPC frame: {}",
            crate::diagnostic::json(&err)
        )
    })?;
    Ok(Some(decoded))
}

#[cfg(windows)]
pub(crate) type LocalStream = NamedPipeClient;

#[cfg(not(windows))]
pub(crate) type LocalStream = tokio::net::TcpStream;

/// A file that advertises support for PCM is insufficient. Check the actual
/// connected peer before allowing audio across the local transport.
#[cfg(windows)]
pub(super) fn local_window_peer(stream: &LocalStream, endpoint: &super::DaemonEndpoint) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
    let Some(suffix) = endpoint
        .address
        .strip_prefix(r"\\.\pipe\teamy-transcriber-daemon-")
    else {
        return false;
    };
    if uuid::Uuid::parse_str(suffix).is_err() {
        return false;
    }
    let mut pid = 0;
    // SAFETY: borrowed handle stays open for this call, pid is writable.
    let ok = unsafe { GetNamedPipeServerProcessId(HANDLE(stream.as_raw_handle()), &raw mut pid) };
    ok.is_ok() && pid != 0 && pid == endpoint.pid
}

#[cfg(not(windows))]
pub(super) fn local_window_peer(stream: &LocalStream, _: &super::DaemonEndpoint) -> bool {
    stream.peer_addr().is_ok_and(|peer| peer.ip().is_loopback())
}

/// Connect to the daemon's local IPC endpoint, retrying briefly on transient Windows pipe-busy errors.
///
/// # Errors
///
/// Returns an error if the endpoint cannot be reached.
#[cfg(windows)]
pub(crate) async fn connect_local(address: &str) -> Result<LocalStream> {
    use std::time::Duration;
    use tokio::net::windows::named_pipe::ClientOptions;

    const ERROR_PIPE_BUSY: i32 = 231;
    let mut attempts = 0_u32;
    loop {
        match ClientOptions::new().open(address) {
            Ok(client) => return Ok(client),
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempts < 50 => {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => {
                return Err(error).wrap_err_with(|| format!("connecting to daemon pipe {address}"));
            }
        }
    }
}

/// Connect to the daemon's local loopback endpoint on non-Windows platforms.
///
/// # Errors
///
/// Returns an error if the endpoint cannot be reached.
#[cfg(not(windows))]
pub(crate) async fn connect_local(address: &str) -> Result<LocalStream> {
    tokio::net::TcpStream::connect(address)
        .await
        .wrap_err_with(|| format!("connecting to daemon endpoint {address}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn malformed_ipc_identifies_the_problem_without_echoing_input() -> Result<()> {
        let mut input = &b"{\"synthetic-private-key\":\"redacted\"}\n\xff\n  42\r\n"[..];
        let error = read_json_line::<_, u32>(&mut input).await.unwrap_err();
        let cause = format!("{error:#}");
        assert!(cause.starts_with("invalid daemon IPC frame: "), "{cause}");
        assert!(cause.contains("byte"), "{cause}");
        assert!(!cause.contains("synthetic") && !cause.contains("redacted"));
        let error = read_json_line::<_, u32>(&mut input).await.unwrap_err();
        assert!(error.to_string().contains("index 0"));
        assert_eq!(read_json_line::<_, u32>(&mut input).await?, Some(42));
        assert_eq!(read_json_line::<_, u32>(&mut input).await?, None);
        Ok(())
    }
}
