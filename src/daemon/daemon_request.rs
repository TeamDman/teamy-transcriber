use super::mic_session_kind::MicSessionKind;
use super::studio_capture_region::StudioCaptureRegion;
use super::studio_window_reply::StudioWindowReply;
use crate::cli::live_transcribe_mode::LiveTranscribeMode;
use crate::cli::recording::transcribe::RecordingTranscribeArgs;
use crate::cli::transcribe::TranscribeArgs;
use crate::live_microphone::recovery::RecoveryAction;
use crate::ui_egui::nav::PageKind;
use facet::Facet;

/// Local IPC request sent from CLI, CTMP, or Studio clients to the resident [`super::DaemonHost`].
#[derive(Debug, PartialEq, Facet)]
#[facet(tag = "op", rename_all = "snake_case")]
#[repr(u8)]
pub enum DaemonRequest {
    Status,
    Backlog,
    /// Metadata only. This listener never serves the private queue.
    Recovery {
        action: RecoveryAction,
    },
    Stop,
    OpenOrFocusStudio,
    RegisterStudioWindow,
    UnregisterStudioWindow,
    SelectStudioPage {
        hwnd: Option<isize>,
        page: PageKind,
    },
    TranscriptControl {
        hwnd: Option<isize>,
        command: super::StudioWindowCommand,
    },
    CaptureStudioWindow {
        hwnd: Option<isize>,
        region: Option<StudioCaptureRegion>,
    },
    AttachStudioControl {
        hwnd: Option<isize>,
    },
    StudioControlReply {
        request_id: u64,
        reply: StudioWindowReply,
    },
    UpdateIdleTimeout {
        minutes: u32,
    },
    UnloadIdleModels,
    #[cfg(feature = "tinyasr-cpu")]
    CompareSpeech {
        model_dir: std::path::PathBuf,
        audio: std::path::PathBuf,
        glossary: Option<String>,
    },
    /// Reserve the model for this connection without requesting capture.
    OpenWindowStream {
        engine: Option<crate::speech::SpeechEngine>,
        model_dir: Option<String>,
        phone_model_dir: Option<String>,
        cuda: Option<super::WindowCuda>,
    },
    /// Release the connection's lease before acknowledging session exit.
    CloseWindowStream,
    RecognizeWindow {
        recording_id: crate::domain::RecordingId,
        phonemes: bool,
        audio: super::PcmFrame,
    },
    WindowWords {
        recording_id: crate::domain::RecordingId,
    },
    WindowPhonemes {
        recording_id: crate::domain::RecordingId,
    },
    TranscribeRecording {
        args: RecordingTranscribeArgs,
    },
    TranscribeFiles {
        args: TranscribeArgs,
        allow_batch_sidecars: bool,
    },
    StartListen {
        device_id: Option<String>,
        mode: LiveTranscribeMode,
        duration_ms: Option<u64>,
        chunk_duration_ms: u64,
        #[facet(default)]
        engine: Option<crate::speech::SpeechEngine>,
        model_dir: Option<String>,
        phone_model_dir: Option<String>,
        inactivity_ms: Option<u64>,
        keep_recording: bool,
        transcript_file: Option<String>,
        save: bool,
        label: String,
        kind: MicSessionKind,
    },
    StopSession {
        session_id: String,
    },
    AttuneSession {
        session_id: String,
    },
}
