use super::process_gpu_memory::ProcessGpuMemory;
use super::process_role::ProcessRole;
use crate::cli::window::WindowSummary;
use facet::Facet;

/// Live OS process snapshot for one running `teamy-transcriber` process.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct StatusProcessSnapshot {
    /// Operating-system process identifier.
    pub pid: u32,
    /// Role inferred from the active daemon PID and open Studio windows.
    pub role: ProcessRole,
    /// Full executable image path when readable from the OS.
    pub executable_path: Option<String>,
    /// Working set RAM usage in bytes when readable from the OS.
    pub working_set_bytes: Option<u64>,
    /// OS-reported GPU VRAM usage for this PID, or `None` when GPU counters are unavailable.
    pub gpu_memory: Option<ProcessGpuMemory>,
    /// Open top-level Studio windows (visible or hidden) belonging to this process.
    pub windows: Vec<WindowSummary>,
}
