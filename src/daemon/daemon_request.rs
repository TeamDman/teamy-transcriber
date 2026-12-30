use super::mic_session_kind::MicSessionKind;
use super::studio_capture_region::StudioCaptureRegion;
use super::studio_window_reply::StudioWindowReply;
use crate::cli::live_transcribe_mode::LiveTranscribeMode;
use crate::cli::transcribe::TranscribeArgs;
use crate::ui_egui::nav::PageKind;
use facet::Facet;

/// Local IPC request sent from CLI, CTMP, or Studio clients to the resident [`super::DaemonHost`].
#[derive(Debug, PartialEq, Facet)]
#[facet(tag = "op", rename_all = "snake_case")]
#[repr(u8)]
pub enum DaemonRequest {
    Status,
    Backlog,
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
    TranscribeFiles {
        args: TranscribeArgs,
        allow_batch_sidecars: bool,
    },
    StartListen {
        device_id: Option<String>,
        mode: LiveTranscribeMode,
        duration_ms: Option<u64>,
        chunk_duration_ms: u64,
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
