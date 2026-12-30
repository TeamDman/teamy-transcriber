//! Off-UI-thread RAM and GPU VRAM telemetry snapshot for the resident daemon process.

use crate::cli::status::ProcessGpuMemory;
use crate::cli::status::query_process_working_set_bytes;

/// Self-reported OS RAM and GPU memory usage for one daemon process ID.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DaemonProcessMemory {
    /// Operating-system process identifier that was sampled.
    pub pid: u32,
    /// Working-set RAM in bytes when readable from the OS.
    pub working_set_bytes: Option<u64>,
    /// Dedicated GPU VRAM in bytes when OS GPU counters are available.
    pub dedicated_vram_bytes: Option<u64>,
    /// Shared GPU/system memory in bytes when OS GPU counters are available.
    pub shared_vram_bytes: Option<u64>,
}

impl DaemonProcessMemory {
    /// Collect RAM and GPU VRAM telemetry for `pid` synchronously on a background thread.
    ///
    /// Never call this directly from the `egui` paint thread.
    #[must_use]
    pub fn sample_for_pid(pid: u32) -> Self {
        let working_set_bytes = query_process_working_set_bytes(pid);
        let gpu = ProcessGpuMemory::query_all_by_pid()
            .map(|by_pid| by_pid.get(&pid).copied().unwrap_or_default());
        Self {
            pid,
            working_set_bytes,
            dedicated_vram_bytes: gpu.map(|mem| mem.dedicated_bytes),
            shared_vram_bytes: gpu.map(|mem| mem.shared_bytes),
        }
    }
}
