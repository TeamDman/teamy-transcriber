//! Executable Studio actions exposed through the keyboard command palette.

use super::studio_command_context::StudioCommandContext;

/// Every action executable from Studio's Command Palette (`Ctrl+K` / `Ctrl+Shift+P`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StudioCommand {
    ToggleRecording,
    StartRecording,
    StopRecording,
    CopyActiveTranscriptPlain,
    CopyActivePlainTranscriptPath,
    CopyActiveDetailedTranscriptPath,
    OpenActivePlainTranscriptInVsCode,
    OpenActiveDetailedTranscriptInVsCode,
    OpenTranscriptFolder,
    ToggleSettingsDrawer,
    ToggleKeepRecordings,
    ToggleKeepTranscripts,
    ToggleLogConsole,
    StartNewDocument,
    BrowseHistory,
}

impl StudioCommand {
    /// All palette commands in presentation order.
    pub const ALL: [Self; 15] = [
        Self::ToggleRecording,
        Self::StartRecording,
        Self::StopRecording,
        Self::CopyActiveTranscriptPlain,
        Self::CopyActivePlainTranscriptPath,
        Self::CopyActiveDetailedTranscriptPath,
        Self::OpenActivePlainTranscriptInVsCode,
        Self::OpenActiveDetailedTranscriptInVsCode,
        Self::OpenTranscriptFolder,
        Self::ToggleSettingsDrawer,
        Self::ToggleKeepRecordings,
        Self::ToggleKeepTranscripts,
        Self::ToggleLogConsole,
        Self::StartNewDocument,
        Self::BrowseHistory,
    ];

    /// Primary human-readable label displayed in the command palette.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ToggleRecording => "Toggle recording",
            Self::StartRecording => "Start recording",
            Self::StopRecording => "Stop recording",
            Self::CopyActiveTranscriptPlain => "Copy active transcript (plain)",
            Self::CopyActivePlainTranscriptPath => "Copy active transcript path (plain)",
            Self::CopyActiveDetailedTranscriptPath => {
                "Copy active detailed transcript path (.detailed.ndjson)"
            }
            Self::OpenActivePlainTranscriptInVsCode => "Open active transcript in VS Code (plain)",
            Self::OpenActiveDetailedTranscriptInVsCode => {
                "Open active transcript in VS Code (detailed .ndjson)"
            }
            Self::OpenTranscriptFolder => "Open transcript folder",
            Self::ToggleSettingsDrawer => "Toggle Settings drawer",
            Self::ToggleKeepRecordings => "Toggle Keep recordings",
            Self::ToggleKeepTranscripts => "Toggle Keep transcripts",
            Self::ToggleLogConsole => "Toggle Log console",
            Self::StartNewDocument => "Start new document",
            Self::BrowseHistory => "Browse transcript history",
        }
    }

    /// Short category pill for visual grouping and filtering.
    #[must_use]
    pub const fn category(self) -> &'static str {
        match self {
            Self::ToggleRecording | Self::StartRecording | Self::StopRecording => "Capture",
            Self::CopyActiveTranscriptPlain
            | Self::CopyActivePlainTranscriptPath
            | Self::CopyActiveDetailedTranscriptPath
            | Self::OpenActivePlainTranscriptInVsCode
            | Self::OpenActiveDetailedTranscriptInVsCode
            | Self::OpenTranscriptFolder
            | Self::BrowseHistory
            | Self::StartNewDocument => "Transcript",
            Self::ToggleSettingsDrawer
            | Self::ToggleKeepRecordings
            | Self::ToggleKeepTranscripts
            | Self::ToggleLogConsole => "Studio",
        }
    }

    /// Secondary searchable terms matched alongside the label and category.
    #[must_use]
    pub const fn keywords(self) -> &'static str {
        match self {
            Self::ToggleRecording => "record mic live start stop capture",
            Self::StartRecording => "record mic live begin capture",
            Self::StopRecording => "record mic live end halt drain",
            Self::CopyActiveTranscriptPlain => "clipboard text words ipa plain",
            Self::CopyActivePlainTranscriptPath => "clipboard file path plain txt",
            Self::CopyActiveDetailedTranscriptPath => "clipboard file path detailed ndjson json",
            Self::OpenActivePlainTranscriptInVsCode => "code editor file plain txt",
            Self::OpenActiveDetailedTranscriptInVsCode => "code editor file detailed ndjson json",
            Self::OpenTranscriptFolder => "explorer directory transcripts files",
            Self::ToggleSettingsDrawer => "preferences options drawer panel config",
            Self::ToggleKeepRecordings => "audio wav save disk keep recordings",
            Self::ToggleKeepTranscripts => "save disk auto transcripts plain detailed",
            Self::ToggleLogConsole => "diagnostics terminal window logs console",
            Self::StartNewDocument => "new doc clear fresh document",
            Self::BrowseHistory => {
                "previous transcripts sessions recover saved texts appendix notes links"
            }
        }
    }

    /// Optional live state badge shown on the right side of the row.
    #[must_use]
    pub const fn status_badge(self, context: &StudioCommandContext) -> Option<&'static str> {
        match self {
            Self::ToggleRecording => {
                if context.is_draining {
                    Some("Draining")
                } else if context.is_running {
                    Some("Stop")
                } else {
                    Some("Start")
                }
            }
            Self::ToggleSettingsDrawer => Some(if context.settings_open {
                "Open"
            } else {
                "Closed"
            }),
            Self::ToggleKeepRecordings => Some(if context.keep_recording { "On" } else { "Off" }),
            Self::ToggleKeepTranscripts => Some(if context.keep_transcripts {
                "On"
            } else {
                "Off"
            }),
            _ => None,
        }
    }

    /// Whether this command can currently execute given live Studio state.
    #[must_use]
    pub const fn is_enabled(self, context: &StudioCommandContext) -> bool {
        match self {
            Self::ToggleRecording => !context.is_draining,
            Self::StartRecording | Self::ToggleKeepRecordings | Self::ToggleKeepTranscripts => {
                !context.is_running
            }
            Self::StopRecording => context.is_running && !context.is_draining,
            Self::CopyActiveTranscriptPlain => context.has_active_utterances,
            Self::CopyActivePlainTranscriptPath | Self::OpenActivePlainTranscriptInVsCode => {
                context.has_active_plain_transcript
            }
            Self::CopyActiveDetailedTranscriptPath | Self::OpenActiveDetailedTranscriptInVsCode => {
                context.has_active_detailed_transcript
            }
            Self::ToggleLogConsole => context.log_console_available,
            Self::OpenTranscriptFolder
            | Self::ToggleSettingsDrawer
            | Self::BrowseHistory
            | Self::StartNewDocument => true,
        }
    }

    /// Short hint explaining why a command is currently disabled.
    #[must_use]
    pub const fn disabled_reason(self, context: &StudioCommandContext) -> Option<&'static str> {
        if self.is_enabled(context) {
            return None;
        }
        Some(match self {
            Self::ToggleRecording | Self::StopRecording if context.is_draining => "draining",
            Self::StartRecording => "already running",
            Self::StopRecording => "not running",
            Self::CopyActiveTranscriptPlain => "transcript empty",
            Self::CopyActivePlainTranscriptPath
            | Self::CopyActiveDetailedTranscriptPath
            | Self::OpenActivePlainTranscriptInVsCode
            | Self::OpenActiveDetailedTranscriptInVsCode => "no active file",
            Self::ToggleKeepRecordings | Self::ToggleKeepTranscripts => "stop recording first",
            Self::ToggleLogConsole
            | Self::ToggleRecording
            | Self::OpenTranscriptFolder
            | Self::ToggleSettingsDrawer
            | Self::BrowseHistory
            | Self::StartNewDocument => "unavailable",
        })
    }

    /// Case-insensitive multi-token substring match against label, category, and keywords.
    #[must_use]
    pub fn matches_query(self, query: &str) -> bool {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return true;
        }
        let haystack = format!(
            "{} {} {}",
            self.label().to_ascii_lowercase(),
            self.category().to_ascii_lowercase(),
            self.keywords().to_ascii_lowercase(),
        );
        trimmed
            .split_whitespace()
            .all(|token| haystack.contains(&token.to_ascii_lowercase()))
    }
}
