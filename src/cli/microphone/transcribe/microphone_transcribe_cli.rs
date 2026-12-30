use crate::capture::LiveAudioSource;
use crate::cli::live_transcribe_args::LiveTranscribeArgs;
pub use crate::cli::live_transcribe_mode::LiveTranscribeMode as MicrophoneTranscribeMode;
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

/// Print microphone transcription live, then drain and exit on Ctrl+C or duration.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct MicrophoneTranscribeArgs {
    /// Microphone endpoint ID from microphone list; defaults to the Windows default microphone.
    #[facet(args::named)]
    pub device_id: Option<String>,
    #[facet(flatten, default)]
    live: LiveTranscribeArgs,
}

cloud_terrastodon_registry::register_thing!(MicrophoneTranscribeArgs);
cloud_terrastodon_registry::register_operation!(MicrophoneTranscribeArgs, provider);

impl ProviderOperation for MicrophoneTranscribeArgs {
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

impl MicrophoneTranscribeArgs {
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
        use crate::daemon::MicSessionKind;
        use teamy_cancellation::CancellationError;

        let mut output = super::transcript_sink::TranscriptSink::new(events);
        let result = self.live.invoke_to_with_session(
            app_home,
            cache_home,
            scope,
            [(LiveAudioSource::Microphone, self.device_id)],
            &mut output,
            MicSessionKind::CtmpListen,
            "CTMP microphone transcribe",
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
