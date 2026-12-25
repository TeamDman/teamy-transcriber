use eyre::Context;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use tokio::io::AsyncBufRead;
use tokio::io::AsyncBufReadExt;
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
    let mut line = String::new();
    let bytes = reader
        .read_line(&mut line)
        .await
        .wrap_err("reading daemon IPC frame")?;
    if bytes == 0 {
        return Ok(None);
    }
    ensure!(
        bytes <= MAX_FRAME_BYTES,
        "daemon IPC frame exceeds {MAX_FRAME_BYTES} bytes"
    );
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let decoded = facet_json::from_str::<T>(trimmed).wrap_err("decoding daemon IPC frame")?;
    Ok(Some(decoded))
}

#[cfg(windows)]
pub(crate) type LocalStream = NamedPipeClient;

#[cfg(not(windows))]
pub(crate) type LocalStream = tokio::net::TcpStream;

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
