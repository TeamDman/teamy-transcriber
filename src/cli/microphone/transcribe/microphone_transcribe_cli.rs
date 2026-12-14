use crate::capture::LiveAudioSource;
use crate::cli::live_transcribe_args::LiveTranscribeArgs;
pub use crate::cli::live_transcribe_mode::LiveTranscribeMode as MicrophoneTranscribeMode;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

/// Print microphone transcription live, then drain and exit on Ctrl+C or duration.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct MicrophoneTranscribeArgs {
    /// Microphone endpoint ID from microphone list; defaults to the Windows default microphone.
    #[facet(args::named)]
    pub device_id: Option<String>,
    #[facet(flatten)]
    live: LiveTranscribeArgs,
}

cloud_terrastodon_registry::register_thing!(MicrophoneTranscribeArgs);
cloud_terrastodon_registry::register_operation!(MicrophoneTranscribeArgs, provider);

impl cloud_terrastodon_registry::ProviderOperation for MicrophoneTranscribeArgs {
    type Service = ();
    type Output = String;
    type Error = eyre::Report;
    type Subspace = cloud_terrastodon_registry::SingleActionSubspace;

    fn subspace(&self) -> Self::Subspace {
        Self::Subspace::Default
    }

    fn subspace_spec(_: Self::Subspace) -> cloud_terrastodon_registry::ActionSubspaceSpec {
        use cloud_terrastodon_registry::Effect;
        cloud_terrastodon_registry::ActionSubspaceSpec::leaf(&[Effect::Read, Effect::Write])
    }

    fn invoke<'a>(
        self,
        _: &'a (),
        scope: &'a CancellationScope,
    ) -> cloud_terrastodon_registry::ExecutionFuture<'a, Self::Output> {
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
    pub(crate) fn stream(self,scope:&CancellationScope,events:tokio::sync::mpsc::UnboundedSender<cloud_terrastodon_ctmp_vox::AudioEvent>)->Result<()>{
        let mut output=super::transcript_sink::TranscriptSink::new(events.clone());
        let result=self.live.invoke_to(&AppHome::resolve()?,&CacheHome::resolve()?,scope,[(LiveAudioSource::Microphone,self.device_id)],&mut output);
        if let Err(error)=result && !scope.is_cancelled(){
            events.send(cloud_terrastodon_ctmp_vox::AudioEvent::Batch(vec![Err(format!("{error:#}"))]))?;
        }
        Ok(())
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
