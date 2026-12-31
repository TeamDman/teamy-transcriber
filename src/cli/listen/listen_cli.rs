use crate::capture::LiveAudioSource;
use crate::cli::live_transcribe_args::LiveTranscribeArgs;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
#[cfg(feature = "ctmp-provider")]
use cloud_terrastodon_ctmp::CtmpStreamEvent;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use cloud_terrastodon_registry::SingleActionSubspace;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;
#[cfg(feature = "ctmp-provider")]
use tokio::sync::mpsc::Sender;

/// Stream live microphone utterances until cancelled or `--duration-ms` elapses.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct ListenArgs {
    /// Microphone endpoint ID from microphone list; defaults to the Windows default microphone.
    #[facet(args::named)]
    pub device_id: Option<String>,
    #[facet(flatten, default)]
    live: LiveTranscribeArgs,
}

cloud_terrastodon_registry::register_thing!(ListenArgs);
cloud_terrastodon_registry::register_operation!(ListenArgs, provider);

impl ProviderOperation for ListenArgs {
    type Service = ();
    type Output = String;
    type Error = eyre::Report;
    type Subspace = SingleActionSubspace;

    fn subspace(&self) -> Self::Subspace {
        Self::Subspace::Default
    }

    fn subspace_spec(_: Self::Subspace) -> ActionSubspaceSpec {
        ActionSubspaceSpec::leaf(&[Effect::Read, Effect::Write])
    }

    fn invoke<'a>(
        self,
        (): &'a (),
        scope: &'a CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            let mut text = Vec::new();
            self.live.invoke_to(
                &AppHome::resolve()?,
                &CacheHome::resolve()?,
                scope,
                [(LiveAudioSource::Microphone, self.device_id)],
                &mut text,
            )?;
            Ok(String::from_utf8(text)?)
        })
    }
}

impl ListenArgs {
    /// Whether `--save` was requested to persist paired Studio transcripts.
    #[must_use]
    pub const fn save(&self) -> bool {
        self.live.save
    }

    #[cfg(feature = "ctmp-provider")]
    pub(crate) fn stream(
        self,
        scope: &CancellationScope,
        events: Sender<CtmpStreamEvent>,
    ) -> Result<()> {
        self.stream_with_homes(&AppHome::resolve()?, &CacheHome::resolve()?, scope, events)
    }

    #[cfg(feature = "ctmp-provider")]
    pub(crate) fn stream_with_homes(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        scope: &CancellationScope,
        events: Sender<CtmpStreamEvent>,
    ) -> Result<()> {
        use crate::cli::microphone::transcribe::transcript_sink::TranscriptSink;
        use crate::daemon::MicSessionKind;
        use teamy_cancellation::CancellationError;

        let mut output = TranscriptSink::new(events);
        let result = self.live.invoke_to_with_session(
            app_home,
            cache_home,
            scope,
            [(LiveAudioSource::Microphone, self.device_id)],
            &mut output,
            MicSessionKind::CtmpListen,
            "CTMP listen",
        );
        match result {
            Ok(_) => Ok(()),
            Err(error) if error.downcast_ref::<CancellationError>().is_some() => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// # Errors
    /// Returns capture, model, persistence or output errors with recovery information.
    pub fn invoke(
        self,
        app_home: &AppHome,
        cache_home: &CacheHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        self.live.invoke(
            app_home,
            cache_home,
            cancellation,
            [(LiveAudioSource::Microphone, self.device_id)],
        )
    }
}

#[cfg(all(test, feature = "ctmp-provider"))]
mod tests {
    use super::*;
    use crate::daemon::DaemonEndpoint;
    use crate::daemon::DaemonRequest;
    use crate::daemon::DaemonResponse;
    use crate::daemon::MicSessionKind;
    use crate::daemon::SessionEvent;
    use crate::daemon::read_json_line;
    use crate::daemon::write_json_line;
    use teamy_cancellation::CancellationToken;
    use tokio::io::BufReader;
    use tokio::sync::mpsc::channel;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ctmp_listen_stream_from_spawn_blocking_delivers_daemon_utterances_without_panicking()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let app_home = AppHome(root.path().join("app"));
        let cache_home = CacheHome(root.path().join("cache"));

        #[cfg(windows)]
        let (address, server_task) = {
            use tokio::net::windows::named_pipe::ServerOptions;
            let pipe_name = DaemonEndpoint::generate_pipe_address();
            let server = ServerOptions::new()
                .first_pipe_instance(true)
                .create(&pipe_name)?;
            let task = tokio::spawn(async move {
                server.connect().await?;
                serve_mock_listen_stream(server).await
            });
            (pipe_name, task)
        };

        #[cfg(not(windows))]
        let (address, server_task) = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?.to_string();
            let task = tokio::spawn(async move {
                let (stream, _) = listener.accept().await?;
                serve_mock_listen_stream(stream).await
            });
            (addr, task)
        };

        DaemonEndpoint::new(&app_home, 15, address).publish(&app_home)?;

        let (events_tx, mut events_rx) = channel::<CtmpStreamEvent>(16);
        let token = CancellationToken::new();
        let stream_home = app_home.clone();
        let stream_cache = cache_home.clone();
        let args: ListenArgs = facet_json::from_str("{}")?;

        // Matches `src/ctmp_provider.rs`: run `ListenArgs::stream` inside `spawn_blocking`
        // so `TranscriptSink::flush` calls `blocking_send` while a Tokio runtime is active.
        let handle = tokio::task::spawn_blocking(move || {
            token.with_scope(|scope| {
                args.stream_with_homes(&stream_home, &stream_cache, &scope, events_tx)
            })
        });

        let mut received_lines = Vec::new();
        let mut progress_count = 0_usize;
        while let Some(event) = events_rx.recv().await {
            match event {
                CtmpStreamEvent::Item(Ok(json)) => {
                    let row: std::result::Result<String, String> = facet_json::from_str(&json)?;
                    received_lines.push(row.expect("expected Ok transcript line"));
                }
                CtmpStreamEvent::Item(Err(error)) => {
                    eyre::bail!("unexpected CTMP item error: {error:?}");
                }
                CtmpStreamEvent::Progress { .. } => {
                    progress_count += 1;
                }
                other @ (CtmpStreamEvent::StateUpdate { .. }
                | CtmpStreamEvent::Diagnostic(_)
                | CtmpStreamEvent::Completed { .. }
                | CtmpStreamEvent::Cancelled { .. }
                | CtmpStreamEvent::Failed(_)) => {
                    eyre::bail!("unexpected CTMP stream event: {other:?}");
                }
            }
        }

        handle.await??;
        server_task.await??;

        assert_eq!(
            received_lines,
            vec![
                "hello live voice".to_owned(),
                "second utterance".to_owned(),
                "third utterance".to_owned(),
            ]
        );
        assert_eq!(progress_count, 3);
        Ok(())
    }

    async fn serve_mock_listen_stream<S>(stream: S) -> Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let (read_half, mut write_half) = tokio::io::split(stream);
        let mut reader = BufReader::new(read_half);
        let request: Option<DaemonRequest> = read_json_line(&mut reader).await?;
        let Some(DaemonRequest::StartListen { kind, .. }) = request else {
            eyre::bail!("expected DaemonRequest::StartListen, got {request:?}");
        };
        assert_eq!(kind, MicSessionKind::CtmpListen);

        let session_id = "11111111-2222-3333-4444-555555555555".to_owned();
        write_json_line(
            &mut write_half,
            &DaemonResponse::SessionStarted {
                session_id: session_id.clone(),
            },
        )
        .await?;
        // Include an AudioLevel event to confirm Listen stream ignores waveform telemetry cleanly.
        write_json_line(
            &mut write_half,
            &DaemonResponse::SessionEvent {
                event: SessionEvent::AudioLevel {
                    session_id: session_id.clone(),
                    peak_permille: 420,
                    rms_permille: 210,
                },
            },
        )
        .await?;
        for (idx, line) in ["hello live voice", "second utterance", "third utterance"]
            .into_iter()
            .enumerate()
        {
            write_json_line(
                &mut write_half,
                &DaemonResponse::SessionEvent {
                    event: SessionEvent::Utterance {
                        session_id: session_id.clone(),
                        timestamp: format!("2026-12-30T08:40:0{idx}.000Z"),
                        text: line.to_owned(),
                        phonemes: None,
                        is_playback: false,
                    },
                },
            )
            .await?;
        }
        write_json_line(&mut write_half, &DaemonResponse::StreamCompleted).await?;
        Ok(())
    }
}
