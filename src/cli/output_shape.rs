//! Opt-in `--shape` output-shape resolution and top-level `shape` domain catalogue
//! for `teamy-transcriber`.

use crate::cli::cache::show::CacheShowArgs;
use crate::cli::cache::show::CacheShowReport;
use crate::cli::cloud_terrastodon::install::CloudTerrastodonInstallArgs;
use crate::cli::cloud_terrastodon::install::CloudTerrastodonInstallReport;
use crate::cli::composer::append::ComposerAppendArgs;
use crate::cli::composer::edit::ComposerEditArgs;
use crate::cli::composer::status::ComposerStatusArgs;
use crate::cli::doctor::DoctorArgs;
use crate::cli::doctor::DoctorReport;
#[cfg(feature = "dot")]
use crate::cli::dot_bridge::connect::DotBridgeConnectArgs;
#[cfg(feature = "dot")]
use crate::cli::dot_bridge::send::DotBridgeSendArgs;
use crate::cli::history::list::HistoryListArgs;
use crate::cli::history::reveal::HistoryRevealArgs;
use crate::cli::history::select::HistorySelectArgs;
use crate::cli::home::show::HomeShowArgs;
use crate::cli::home::show::HomeShowReport;
use crate::cli::microphone::MicrophoneListArgs;
use crate::cli::microphone::MicrophoneListReport;
use crate::cli::microphone::MicrophoneRecordArgs;
use crate::cli::microphone::MicrophoneRecordReport;
#[cfg(feature = "tinyasr-cpu")]
use crate::cli::model::compare::ModelCompareArgs;
use crate::cli::model::prepare::ModelPrepareArgs;
use crate::cli::model::prepare::ModelPrepareReport;
use crate::cli::model::prepare_phones::ModelPreparePhonesArgs;
use crate::cli::model::prepare_vad::ModelPrepareVadArgs;
use crate::cli::model::speech::ModelSpeechArgs;
use crate::cli::output::OutputFormat;
use crate::cli::phones::PhonesArgs;
use crate::cli::phones::PhonesReport;
use crate::cli::playback::list::PlaybackListArgs;
use crate::cli::playback::list::PlaybackListReport;
use crate::cli::playback::transcribe::PlaybackTranscribeArgs;
use crate::cli::recording::clean::RecordingCleanArgs;
use crate::cli::recording::clean::RecordingCleanReport;
use crate::cli::recording::clip::ClipAddArgs;
use crate::cli::recording::clip::ClipAddReport;
use crate::cli::recording::create::RecordingCreateArgs;
use crate::cli::recording::create::RecordingCreateReport;
use crate::cli::recording::export::RecordingExportArgs;
use crate::cli::recording::export::RecordingExportReport;
use crate::cli::recording::list::RecordingListArgs;
use crate::cli::recording::list::RecordingListEntry;
use crate::cli::recording::prepare::RecordingPrepareArgs;
use crate::cli::recording::prepare::RecordingPrepareReport;
use crate::cli::recording::prune::RecordingPruneArgs;
use crate::cli::recording::recovery::RecordingRecoveryArgs;
use crate::cli::recording::retry::RecordingRetryArgs;
use crate::cli::recording::transcribe::RecordingTranscribeArgs;
use crate::cli::recording::transcribe::RecordingTranscribeReport;
use crate::cli::studio_preferences::SavedPreferences;
use crate::cli::studio_preferences::StudioPreferencesArgs;
use crate::cli::transcript::live::TranscriptLiveArgs;
use crate::cli::transcript::merge::TranscriptMergeArgs;
use crate::cli::verify::VctkCanaryArgs;
use crate::composition::ComposerStatus;
use crate::composition::SavedMessage;
use crate::daemon::StudioCaptureRegion;
use crate::domain::AppState;
use crate::domain::EventRecord;
use crate::domain::Recording;
use crate::history::Entry as HistoryEntry;
use crate::history::Preview as HistoryPreview;
use crate::live_microphone::StudioTranscriptEvent;
use crate::live_microphone::recovery::RecoveryReport;
use crate::native_whisper::speech::SpeechModelManifest;
use crate::recording_prune::PruneReport;
use crate::speech::Inventory;
use crate::transcript::MergedTranscriptEntry;
use crate::transcription::NativeWhisperReadiness;
use crate::ui_egui::headless::HeadlessReport;
use crate::ui_egui::nav::PageKind;
use crate::ui_egui::theme::StudioThemePreference;
use crate::verify::CanaryReceipt;
use cloud_terrastodon_registry::RegisteredOperation;
use facet::ConstTypeId;
use facet::Def;
use facet::Facet;
use facet::Field;
use facet::PointerType;
use facet::Shape;
use facet::StructKind;
use facet::Type;
use facet::UserType;
use figue::ShapeConfigBuilder;
use figue::ShapeEntry;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::PathBuf;
#[cfg(feature = "dot")]
use teamy_dot_bridge_protocol::ExcerptState;
#[cfg(feature = "dot")]
use teamy_dot_bridge_protocol::RelayStatus;

/// Command-argument shapes mapped directly to their declared Facet output shapes
/// for commands not registered through [`RegisteredOperation`].
const EXPLICIT_COMMAND_OUTPUT_SHAPES: &[(&Shape, &Shape)] = &[
    (CacheShowArgs::SHAPE, CacheShowReport::SHAPE),
    (
        CloudTerrastodonInstallArgs::SHAPE,
        CloudTerrastodonInstallReport::SHAPE,
    ),
    (ComposerStatusArgs::SHAPE, ComposerStatus::SHAPE),
    (ComposerAppendArgs::SHAPE, ComposerStatus::SHAPE),
    (ComposerEditArgs::SHAPE, ComposerStatus::SHAPE),
    (DoctorArgs::SHAPE, DoctorReport::SHAPE),
    #[cfg(feature = "dot")]
    (DotBridgeConnectArgs::SHAPE, RelayStatus::SHAPE),
    #[cfg(feature = "dot")]
    (DotBridgeSendArgs::SHAPE, ExcerptState::SHAPE),
    (HistoryListArgs::SHAPE, <Vec<HistoryEntry>>::SHAPE),
    (HistoryRevealArgs::SHAPE, PathBuf::SHAPE),
    (HistorySelectArgs::SHAPE, HistoryEntry::SHAPE),
    (HomeShowArgs::SHAPE, HomeShowReport::SHAPE),
    (MicrophoneListArgs::SHAPE, MicrophoneListReport::SHAPE),
    (MicrophoneRecordArgs::SHAPE, MicrophoneRecordReport::SHAPE),
    (ModelPrepareArgs::SHAPE, ModelPrepareReport::SHAPE),
    (ModelSpeechArgs::SHAPE, Inventory::SHAPE),
    #[cfg(feature = "tinyasr-cpu")]
    (ModelCompareArgs::SHAPE, crate::speech::Comparison::SHAPE),
    (ModelPreparePhonesArgs::SHAPE, String::SHAPE),
    (ModelPrepareVadArgs::SHAPE, SpeechModelManifest::SHAPE),
    (PhonesArgs::SHAPE, PhonesReport::SHAPE),
    (PlaybackListArgs::SHAPE, PlaybackListReport::SHAPE),
    (PlaybackTranscribeArgs::SHAPE, String::SHAPE),
    (RecordingCleanArgs::SHAPE, RecordingCleanReport::SHAPE),
    (RecordingPruneArgs::SHAPE, PruneReport::SHAPE),
    (RecordingRecoveryArgs::SHAPE, RecoveryReport::SHAPE),
    (RecordingRetryArgs::SHAPE, RecoveryReport::SHAPE),
    (ClipAddArgs::SHAPE, ClipAddReport::SHAPE),
    (RecordingCreateArgs::SHAPE, RecordingCreateReport::SHAPE),
    (RecordingExportArgs::SHAPE, RecordingExportReport::SHAPE),
    (RecordingListArgs::SHAPE, <Vec<RecordingListEntry>>::SHAPE),
    (RecordingPrepareArgs::SHAPE, RecordingPrepareReport::SHAPE),
    (
        RecordingTranscribeArgs::SHAPE,
        RecordingTranscribeReport::SHAPE,
    ),
    (StudioPreferencesArgs::SHAPE, SavedPreferences::SHAPE),
    (TranscriptLiveArgs::SHAPE, String::SHAPE),
    (
        TranscriptMergeArgs::SHAPE,
        <Vec<MergedTranscriptEntry>>::SHAPE,
    ),
    (VctkCanaryArgs::SHAPE, CanaryReceipt::SHAPE),
];

/// Additional domain shapes exposed in `shape list` / `shape show` beyond direct
/// command return types (persisted schemas, headless diagnostics, and shared enums).
const EXTRA_DOMAIN_SEED_SHAPES: &[&Shape] = &[
    AppState::SHAPE,
    Recording::SHAPE,
    EventRecord::SHAPE,
    HistoryEntry::SHAPE,
    HistoryPreview::SHAPE,
    SavedMessage::SHAPE,
    StudioTranscriptEvent::SHAPE,
    HeadlessReport::SHAPE,
    PageKind::SHAPE,
    StudioThemePreference::SHAPE,
    StudioCaptureRegion::SHAPE,
    OutputFormat::SHAPE,
    NativeWhisperReadiness::SHAPE,
];

/// Configure Figue's opt-in `--shape` output-shape inspection and top-level
/// `shape list` / `shape show <NAME>` commands for `teamy-transcriber`.
#[must_use]
pub fn configure_shape(shape: ShapeConfigBuilder) -> ShapeConfigBuilder {
    shape
        .resolver(resolve_command_output_shape)
        .catalogue(domain_shape_catalogue)
        .include_command_output_shapes(false)
        .enable_command(true)
}

/// Map a CLI command's argument/payload [`Shape`] to its declared output [`Shape`].
///
/// Checks [`RegisteredOperation`] metadata first (covering every provider-registered
/// command) and then falls back to [`EXPLICIT_COMMAND_OUTPUT_SHAPES`] for the
/// remaining typed CLI commands. Command groups and side-effect-only or interactive
/// commands return `None`.
#[must_use]
pub fn resolve_command_output_shape(command_shape: &'static Shape) -> Option<&'static Shape> {
    if let Ok(Some(operation)) = RegisteredOperation::for_shape(command_shape) {
        return Some(operation.output_shape());
    }

    EXPLICIT_COMMAND_OUTPUT_SHAPES
        .iter()
        .find_map(|&(args_shape, output_shape)| {
            command_shape.is_shape(args_shape).then_some(output_shape)
        })
}

/// Enumerate `teamy-transcriber`'s domain and command-output shapes for the
/// top-level `shape list` and `shape show <NAME>` commands.
///
/// Seeds from every registered command output, every explicit CLI output shape,
/// and core persisted domain models, then transitively discovers nested domain
/// types belonging to `teamy_transcriber` (and `teamy_dot_bridge_protocol` when
/// the `dot` feature is enabled).
#[must_use]
pub fn domain_shape_catalogue() -> Vec<ShapeEntry> {
    let mut visited: HashSet<ConstTypeId> = HashSet::new();
    let mut queue: VecDeque<&'static Shape> = VecDeque::new();
    let mut entries = Vec::new();

    if let Ok(operations) = RegisteredOperation::catalogue() {
        for &(_, operation) in operations {
            enqueue_shape(operation.output_shape(), &mut visited, &mut queue);
        }
    }
    for &(_, output_shape) in EXPLICIT_COMMAND_OUTPUT_SHAPES {
        enqueue_shape(output_shape, &mut visited, &mut queue);
    }
    for &seed in EXTRA_DOMAIN_SEED_SHAPES {
        enqueue_shape(seed, &mut visited, &mut queue);
    }

    while let Some(shape) = queue.pop_front() {
        let shape = unwrap_transparent_pointers(shape);
        if is_expandable_domain_shape(shape) {
            entries.push(ShapeEntry::new(shape));
        }
        enqueue_child_shapes(shape, &mut visited, &mut queue);
    }

    entries
}

fn enqueue_shape(
    shape: &'static Shape,
    visited: &mut HashSet<ConstTypeId>,
    queue: &mut VecDeque<&'static Shape>,
) {
    let unwrapped = unwrap_transparent_pointers(shape);
    if visited.insert(unwrapped.id) {
        queue.push_back(unwrapped);
    }
}

fn unwrap_transparent_pointers(mut shape: &'static Shape) -> &'static Shape {
    let mut seen = HashSet::new();
    while seen.insert(shape.id) {
        if let Def::Pointer(pointer) = shape.def {
            if pointer.vtable.borrow_fn.is_none() {
                break;
            }
            let Some(pointee) = pointer.pointee() else {
                break;
            };
            shape = pointee;
            continue;
        }
        if matches!(shape.def, Def::Undefined)
            && let Type::Pointer(PointerType::Reference(reference)) = shape.ty
        {
            shape = reference.target();
            continue;
        }
        break;
    }
    shape
}

fn is_expandable_domain_shape(shape: &'static Shape) -> bool {
    let is_expandable = shape.proxy.is_some()
        || (shape.is_transparent() && shape.inner.is_some_and(|inner| !std::ptr::eq(inner, shape)))
        || (matches!(shape.def, Def::Undefined)
            && matches!(
                shape.ty,
                Type::User(UserType::Struct(_) | UserType::Enum(_))
            ));
    if !is_expandable {
        return false;
    }

    let Some(module_path) = shape.module_path else {
        return false;
    };
    is_owned_domain_module(module_path)
}

fn is_owned_domain_module(module_path: &str) -> bool {
    if module_path == "teamy_transcriber" || module_path.starts_with("teamy_transcriber::") {
        return true;
    }
    #[cfg(feature = "dot")]
    if module_path == "teamy_dot_bridge_protocol"
        || module_path.starts_with("teamy_dot_bridge_protocol::")
    {
        return true;
    }
    false
}

fn enqueue_child_shapes(
    shape: &'static Shape,
    visited: &mut HashSet<ConstTypeId>,
    queue: &mut VecDeque<&'static Shape>,
) {
    if let Some(proxy) = shape.proxy {
        enqueue_shape(proxy.shape, visited, queue);
    }
    if shape.is_transparent()
        && let Some(inner) = shape.inner
        && !std::ptr::eq(inner, shape)
    {
        enqueue_shape(inner, visited, queue);
    }

    match shape.def {
        Def::Option(option) => enqueue_shape(option.t(), visited, queue),
        Def::List(list) => enqueue_shape(list.t(), visited, queue),
        Def::Array(array) => enqueue_shape(array.t(), visited, queue),
        Def::Slice(slice) => enqueue_shape(slice.t(), visited, queue),
        Def::NdArray(array) => enqueue_shape(array.t(), visited, queue),
        Def::Set(set) => enqueue_shape(set.t(), visited, queue),
        Def::Map(map) => {
            enqueue_shape(map.k(), visited, queue);
            enqueue_shape(map.v(), visited, queue);
        }
        Def::Result(result) => {
            enqueue_shape(result.t(), visited, queue);
            enqueue_shape(result.e(), visited, queue);
        }
        Def::Pointer(pointer) => {
            if let Some(pointee) = pointer.pointee() {
                enqueue_shape(pointee, visited, queue);
            }
        }
        Def::Scalar | Def::DynamicValue(_) => {}
        _ => match shape.ty {
            Type::User(UserType::Struct(record)) => {
                if record.kind == StructKind::Tuple {
                    for field in record.fields {
                        enqueue_shape(field.shape(), visited, queue);
                    }
                } else {
                    for field in record.fields {
                        if is_visible_field(field) {
                            let target = field
                                .proxy
                                .map_or_else(|| field.shape(), |proxy| proxy.shape);
                            enqueue_shape(target, visited, queue);
                        }
                    }
                }
            }
            Type::User(UserType::Enum(enumeration)) => {
                for variant in enumeration.variants {
                    for field in variant.data.fields {
                        if is_visible_field(field) {
                            let target = field
                                .proxy
                                .map_or_else(|| field.shape(), |proxy| proxy.shape);
                            enqueue_shape(target, visited, queue);
                        }
                    }
                }
            }
            _ => {}
        },
    }
}

fn is_visible_field(field: &Field) -> bool {
    !field.is_sensitive() && !field.should_skip_serializing_unconditional() && !field.is_metadata()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use crate::cli::cache::clean::CacheCleanArgs;
    use crate::cli::cache::open::CacheOpenArgs;
    use crate::cli::daemon::attune::DaemonAttuneArgs;
    use crate::cli::daemon::start::DaemonStartArgs;
    use crate::cli::gui::GuiArgs;
    use crate::cli::home::open::HomeOpenArgs;
    use figue::Driver;
    use figue::DriverError;
    use std::collections::HashMap;
    use std::ffi::OsString;

    /// Leaf commands that intentionally emit no structured CLI output (interactive
    /// window, side-effect-only desktop launches, or long-running daemon hosts).
    const LEAF_COMMANDS_WITHOUT_OUTPUT_SHAPE: &[&Shape] = &[
        CacheCleanArgs::SHAPE,
        CacheOpenArgs::SHAPE,
        DaemonAttuneArgs::SHAPE,
        DaemonStartArgs::SHAPE,
        GuiArgs::SHAPE,
        HomeOpenArgs::SHAPE,
    ];

    fn strip_ansi(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\u{1b}' && chars.peek() == Some(&'[') {
                chars.next();
                for esc in chars.by_ref() {
                    if esc.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    fn run_driver(args: &[&str]) -> DriverError {
        let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let config = Cli::driver_config(os_args, "0.0.0-test".to_owned());
        Driver::new(config).run().unwrap_err()
    }

    #[test]
    fn every_cli_leaf_command_is_resolved_or_explicitly_without_output_shape() {
        let config = Cli::driver_config(Vec::new(), "0.0.0-test".to_owned());
        let mut leaves = Vec::new();
        let mut stack = vec![(Vec::<String>::new(), config.schema.args())];
        while let Some((prefix, level)) = stack.pop() {
            for sub in level.subcommands().values() {
                let mut path = prefix.clone();
                path.push(sub.cli_name().to_owned());
                if sub.args().has_subcommands() {
                    stack.push((path, sub.args()));
                } else {
                    leaves.push((path.join(" "), sub.payload_shape()));
                }
            }
        }
        assert_ne!(leaves.len(), 0);

        for (command_path, payload_shape) in leaves {
            let resolved = resolve_command_output_shape(payload_shape);
            let allowed_none = LEAF_COMMANDS_WITHOUT_OUTPUT_SHAPE
                .iter()
                .any(|&shape| payload_shape.is_shape(shape));

            assert!(
                resolved.is_some() != allowed_none,
                "CLI leaf `{command_path}` ({payload_shape}) must either resolve an output shape or be listed in LEAF_COMMANDS_WITHOUT_OUTPUT_SHAPE (resolved={resolved:?}, allowed_none={allowed_none})"
            );
        }
    }

    #[test]
    fn domain_catalogue_contains_no_ambiguous_short_names() {
        let entries = domain_shape_catalogue();
        assert_ne!(entries.len(), 0);

        let mut seen_by_name: HashMap<String, Vec<Option<String>>> = HashMap::new();
        for entry in entries {
            seen_by_name
                .entry(entry.name.to_ascii_lowercase())
                .or_default()
                .push(entry.qualified_name);
        }

        let duplicates: Vec<_> = seen_by_name
            .into_iter()
            .filter(|(_, paths)| paths.len() > 1)
            .collect();
        assert_eq!(
            duplicates,
            Vec::new(),
            "domain shape catalogue contains ambiguous short names"
        );
    }

    #[test]
    fn command_shape_flag_resolves_registered_and_explicit_commands() {
        for (args, expected_type, expected_member) in [
            (
                &["status", "--shape"][..],
                "StatusReport (struct)",
                "daemon: DaemonStatusReport",
            ),
            (
                &["transcribe", "--shape"][..],
                "TranscribeOutput (struct)",
                "files: Vec<TranscribeFileOutput>",
            ),
            (
                &["daemon", "backlog", "--shape"][..],
                "Vec<BacklogEntry> (list)",
                "BacklogEntry (struct)",
            ),
            (
                &["doctor", "--shape"][..],
                "DoctorReport (struct)",
                "native_backend: String",
            ),
            (
                &["composer", "status", "--shape"][..],
                "ComposerStatus (struct)",
                "revision: u64",
            ),
            (
                &["phones", "--shape"][..],
                "PhonesReport (struct)",
                "chunks: Vec<PhoneChunk>",
            ),
            (
                &["recording", "clip", "add", "--shape"][..],
                "ClipAddReport (struct)",
                "start_us: u64",
            ),
            (
                &["verify", "speech", "vctk-p230-385", "--shape"][..],
                "CanaryReceipt (struct)",
                "status: VerificationStatus",
            ),
        ] {
            let err = run_driver(args);
            assert!(
                err.is_shape(),
                "{args:?} expected DriverError::Shape, got {err:?}"
            );
            assert_eq!(err.exit_code(), 0, "{args:?} must exit 0");
            let text = strip_ansi(err.shape_text().expect("shape text"));
            assert!(text.contains(expected_type), "{args:?}:\n{text}");
            assert!(text.contains(expected_member), "{args:?}:\n{text}");
        }
    }

    #[test]
    fn command_group_and_no_output_commands_report_clean_shape_messages() {
        let root_err = run_driver(&["--shape"]);
        assert!(root_err.is_shape());
        assert_eq!(root_err.exit_code(), 0);
        let root_text = strip_ansi(root_err.shape_text().expect("root shape text"));
        assert!(root_text.contains("is a command group"), "{root_text}");
        assert!(root_text.contains("status"), "{root_text}");

        let group_err = run_driver(&["recording", "--shape"]);
        assert!(group_err.is_shape());
        assert_eq!(group_err.exit_code(), 0);
        let group_text = strip_ansi(group_err.shape_text().expect("group shape text"));
        assert!(group_text.contains("is a command group"), "{group_text}");
        assert!(group_text.contains("list"), "{group_text}");

        let leaf_err = run_driver(&["gui", "--shape"]);
        assert!(leaf_err.is_shape());
        assert_eq!(leaf_err.exit_code(), 0);
        let leaf_text = strip_ansi(leaf_err.shape_text().expect("gui shape text"));
        assert!(
            leaf_text.contains("does not declare an output shape"),
            "{leaf_text}"
        );
    }

    #[test]
    fn shape_list_and_show_enumerate_and_inspect_domain_types() {
        let list_err = run_driver(&["shape", "list"]);
        assert!(list_err.is_shape());
        assert_eq!(list_err.exit_code(), 0);
        let list_text = strip_ansi(list_err.shape_text().expect("shape list text"));
        for expected in [
            "StatusReport (struct)",
            "TranscribeOutput (struct)",
            "TranscribeFileOutput (struct)",
            "Recording (struct)",
            "RecordingId (transparent -> Uuid)",
            "PhonesReport (struct)",
            "DoctorReport (struct)",
            "CanaryReceipt (struct)",
            "StudioTranscriptEvent (enum)",
        ] {
            assert!(
                list_text.contains(expected),
                "missing {expected} in:\n{list_text}"
            );
        }

        let filtered_err = run_driver(&["shape", "list", "backlog"]);
        assert!(filtered_err.is_shape());
        let filtered_text = strip_ansi(filtered_err.shape_text().expect("filtered list"));
        assert!(filtered_text.contains("BacklogEntry"), "{filtered_text}");
        assert!(filtered_text.contains("BacklogJobState"), "{filtered_text}");
        assert!(!filtered_text.contains("DoctorReport"), "{filtered_text}");

        let show_err = run_driver(&["shape", "show", "StatusReport", "--depth", "1"]);
        assert!(show_err.is_shape());
        assert_eq!(show_err.exit_code(), 0);
        let show_text = strip_ansi(show_err.shape_text().expect("shape show text"));
        assert!(show_text.contains("StatusReport (struct)"), "{show_text}");
        assert!(show_text.contains("using_vram: bool"), "{show_text}");
        assert!(
            !show_text.contains("DaemonStatusReport (struct)"),
            "{show_text}"
        );

        let deep_err = run_driver(&["shape", "show", "StatusReport", "--depth", "3"]);
        assert!(deep_err.is_shape());
        let deep_text = strip_ansi(deep_err.shape_text().expect("deep shape show text"));
        assert!(
            deep_text.contains("DaemonStatusReport (struct)"),
            "{deep_text}"
        );
        assert!(deep_text.contains("ProcessRole (enum)"), "{deep_text}");
    }

    #[test]
    fn help_and_completions_advertise_shape_flag_and_top_level_command() {
        let root_help = run_driver(&["--help"]);
        let DriverError::Help { text, .. } = root_help else {
            panic!("expected root help, got {root_help:?}");
        };
        let plain = strip_ansi(&text);
        assert!(plain.contains("--shape[=<DEPTH>]"), "{plain}");
        assert!(plain.contains("Inspect domain data shapes."), "{plain}");

        let completions = run_driver(&["--completions", "bash"]);
        let DriverError::Completions { script } = completions else {
            panic!("expected bash completions, got {completions:?}");
        };
        assert!(script.contains("--shape"), "{script}");
        assert!(script.contains("shape"), "{script}");
    }

    #[cfg(feature = "dot")]
    #[test]
    fn dot_bridge_commands_resolve_output_shapes() {
        for (args, expected) in [
            (&["dot-bridge", "status", "--shape"][..], "RelayState"),
            (
                &["dot-bridge", "request-share", "--shape"][..],
                "ShareRequest",
            ),
            (&["dot-bridge", "connect", "--shape"][..], "RelayStatus"),
            (&["dot-bridge", "send", "--shape"][..], "ExcerptState"),
        ] {
            let err = run_driver(args);
            assert!(
                err.is_shape(),
                "{args:?} expected DriverError::Shape, got {err:?}"
            );
            assert_eq!(err.exit_code(), 0);
            let text = strip_ansi(err.shape_text().expect("shape text"));
            assert!(text.contains(expected), "{args:?}:\n{text}");
        }
    }
}
