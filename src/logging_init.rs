use crate::cli::global_args::GlobalArgs;
use crate::console_log_buffer::BufferedTeeMakeWriter;
use crate::console_log_buffer::CONSOLE_LOG_BUFFER;
use chrono::Local;
use eyre::bail;
use std::fs::File;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use teamy_cancellation::CancellationToken;
use teamy_tracing::capture::CaptureLayer;
use teamy_tracing::capture::LogBuffer;
use tracing::Metadata;
use tracing::debug;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::Registry;
use tracing_subscriber::filter::FilterExt;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::fmt::writer::BoxMakeWriter;
use tracing_subscriber::prelude::*;
use tracing_subscriber::util::SubscriberInitExt;

const LOG_BUFFER_CAPACITY: usize = 4096;

static SHARED_LOG_BUFFER: OnceLock<LogBuffer> = OnceLock::new();

/// Shared in-memory log capture for GUI event-log and timeline views.
///
/// The buffer is bounded so a long-running session cannot grow without limit.
/// Clones share the same underlying store.
///
/// # Panics
///
/// Panics only if the compile-time buffer capacity were zero.
#[must_use]
pub fn shared_log_buffer() -> LogBuffer {
    SHARED_LOG_BUFFER
        .get_or_init(|| {
            LogBuffer::bounded(
                NonZeroUsize::new(LOG_BUFFER_CAPACITY)
                    .expect("log buffer capacity is a nonzero constant"),
            )
        })
        .clone()
}

fn exclude_tracy_frame_mark(meta: &Metadata<'_>) -> bool {
    meta.fields().field("tracy.frame_mark").is_none()
}

fn default_log_filter(global_args: &GlobalArgs) -> eyre::Result<EnvFilter> {
    if let Some(filter) = global_args.log_filter.as_ref() {
        if global_args.debug {
            bail!("cannot specify log filter with --debug");
        }
        return EnvFilter::builder().parse(filter).map_err(Into::into);
    }

    let own_level = if global_args.debug { "debug" } else { "info" };
    EnvFilter::builder()
        .parse(format!("warn,teamy_transcriber={own_level}"))
        .map_err(Into::into)
}

#[cfg(any(test, all(feature = "tracy", not(test))))]
fn tracy_log_filter_directives() -> [&'static str; 7] {
    [
        "trace",
        "cranelift_codegen=warn",
        "cranelift_frontend=warn",
        "cranelift_jit=warn",
        "cranelift_native=warn",
        "regalloc2=warn",
        "wasmtime=warn",
    ]
}

#[cfg(all(feature = "tracy", not(test)))]
fn tracy_log_filter() -> eyre::Result<EnvFilter> {
    EnvFilter::builder()
        .parse(tracy_log_filter_directives().join(","))
        .map_err(Into::into)
}

/// Initialize logging based on the provided configuration.
///
/// # Errors
///
/// This function will return an error if creating the log file or directories fails.
///
/// # Panics
///
/// This function may panic if locking or cloning the log file handle fails.
pub fn init_logging(
    global_args: &GlobalArgs,
    cancellation_token: CancellationToken,
) -> eyre::Result<()> {
    let subscriber = Registry::default();

    let stderr_writer = BufferedTeeMakeWriter::new(
        CONSOLE_LOG_BUFFER.clone(),
        BoxMakeWriter::new(std::io::stderr),
    );
    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_file(cfg!(debug_assertions))
        .with_line_number(cfg!(debug_assertions))
        .with_target(true)
        .with_writer(stderr_writer)
        .pretty()
        .without_time()
        .with_filter(default_log_filter(global_args)?.and(filter_fn(exclude_tracy_frame_mark)));
    let subscriber = subscriber.with(stderr_layer);
    let capture_layer = CaptureLayer::new(
        &shared_log_buffer(),
        Arc::new(|| true),
        |_record: &teamy_tracing::capture::LogRecord| {},
    )
    .with_filter(LevelFilter::DEBUG.and(filter_fn(exclude_tracy_frame_mark)));
    let subscriber = subscriber.with(capture_layer);
    let subscriber = subscriber.with(
        global_args
            .stop_after
            .stop_after_span_layer(cancellation_token),
    );

    let json_log_path = match global_args.log_file.as_ref() {
        None => None,
        Some(path) if PathBuf::from(path).is_dir() => {
            let timestamp = Local::now().format("%Y-%m-%d_%H-%M-%S");
            let filename = format!("log_{timestamp}.ndjson");
            Some(PathBuf::from(path).join(filename))
        }
        Some(path) => Some(PathBuf::from(path)),
    };
    let json_layer = if let Some(ref json_log_path) = json_log_path {
        if let Some(parent) = json_log_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = File::create(json_log_path)?;
        let file = Arc::new(Mutex::new(file));
        let json_writer = BoxMakeWriter::new(move || {
            file.lock()
                .expect("failed to lock json log file")
                .try_clone()
                .expect("failed to clone json log file handle")
        });

        let diagnostics = teamy_tracing::Diagnostics::default();
        let json_layer = teamy_tracing::json_layer(json_writer, diagnostics.clone())
            .event_format(
                teamy_tracing::FacetJson::default()
                    .with_diagnostics(diagnostics)
                    .with_file(true)
                    .with_target(false)
                    .with_line_number(true),
            )
            .with_filter(default_log_filter(global_args)?.and(filter_fn(exclude_tracy_frame_mark)));
        Some(json_layer)
    } else {
        None
    };
    let subscriber = subscriber.with(json_layer);

    #[cfg(all(feature = "tracy", not(test)))]
    let subscriber =
        subscriber.with(tracing_tracy::TracyLayer::default().with_filter(tracy_log_filter()?));

    if let Err(error) = subscriber.try_init() {
        report_subscriber_error(format_args!(
            "Failed to initialize tracing subscriber - are you running `cargo test`? If so, multiple test entrypoints may be running from the same process. https://github.com/tokio-rs/console/issues/505 : {error}"
        ));
        return Ok(());
    }

    #[cfg(all(feature = "tracy", not(test)))]
    tracing::info!(
        "Tracy profiling layer added, memory usage will increase until a client is connected"
    );

    debug!(
        ?json_log_path,
        debug = global_args.debug,
        "Tracing initialized"
    );
    Ok(())
}

#[expect(
    clippy::disallowed_macros,
    reason = "Report subscriber initialization failures before tracing is available"
)]
fn report_subscriber_error(message: std::fmt::Arguments<'_>) {
    eprintln!("{message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_log_buffer_is_bounded() {
        let buffer = shared_log_buffer();
        assert!(format!("{buffer:?}").contains("capacity: Some(4096)"));
        assert!(format!("{:?}", shared_log_buffer()).contains("capacity: Some(4096)"));
    }

    #[test]
    fn capture_layer_retains_debug_events() {
        let buffer = teamy_tracing::capture::LogBuffer::new();
        let subscriber =
            Registry::default().with(CaptureLayer::new(&buffer, Arc::new(|| true), |_| {}));
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!(answer = 42, "captured debug");
        });
        let mut cursor = 0;
        let records = buffer.records_since(&mut cursor);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].message.as_ref(), "captured debug");
    }

    #[test]
    fn user_log_filter_does_not_change_tracy_trace_filter() {
        let global_args = GlobalArgs {
            log_filter: Some(String::from("error")),
            ..GlobalArgs::default()
        };

        default_log_filter(&global_args).expect("human log filter should parse");
        assert_eq!(tracy_log_filter_directives()[0], "trace");
    }
}
