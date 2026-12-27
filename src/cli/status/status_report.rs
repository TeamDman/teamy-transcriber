use super::enumerated_process::EnumeratedProcess;
use super::process_gpu_memory::ProcessGpuMemory;
use super::process_role::ProcessRole;
use super::status_process_snapshot::StatusProcessSnapshot;
use crate::cli::daemon::status::query_daemon_status;
use crate::cli::window::WindowSummary;
use crate::cli::window::list_studio_windows;
use crate::daemon::DaemonStatusReport;
use crate::paths::AppHome;
use eyre::Context;
use eyre::Result;
use facet::Facet;
use std::collections::BTreeMap;
use teamy_cancellation::CancellationScope;
use tokio::task::spawn_blocking;

/// Combined status summary of the background daemon, all live `teamy-transcriber` OS processes,
/// open Studio windows, and aggregate RAM/VRAM usage.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct StatusReport {
    /// Background daemon status, model residency, leases, sessions, and backlog depth.
    pub daemon: DaemonStatusReport,
    /// All other live `teamy-transcriber` OS processes, correlated with windows and GPU VRAM.
    pub processes: Vec<StatusProcessSnapshot>,
    /// Total count of other live `teamy-transcriber` OS processes.
    pub total_processes: usize,
    /// Total count of open Teamy Transcriber top-level windows across reported processes.
    pub total_open_windows: usize,
    /// Aggregate working-set RAM in bytes across reported processes.
    pub total_ram_bytes: u64,
    /// Aggregate OS-reported dedicated GPU VRAM bytes across reported processes, or `None` if unavailable.
    pub total_dedicated_vram_bytes: Option<u64>,
    /// Aggregate OS-reported shared GPU memory bytes across reported processes, or `None` if unavailable.
    pub total_shared_vram_bytes: Option<u64>,
    /// Whether any `teamy-transcriber` process currently holds dedicated GPU VRAM (or loaded daemon models when counters are unavailable).
    pub using_vram: bool,
}

impl StatusReport {
    /// Collects live daemon IPC status alongside OS process, window, and GPU VRAM telemetry.
    ///
    /// # Errors
    ///
    /// Returns an error if IPC communication with a running daemon fails, the blocking OS probe
    /// task aborts, or the operation is cancelled.
    pub async fn collect(app_home: &AppHome, cancellation: &CancellationScope) -> Result<Self> {
        let daemon = query_daemon_status(app_home).await?;
        cancellation.bail_if_cancelled()?;
        let (enumerated_processes, windows, gpu_memory_by_pid) = spawn_blocking(|| {
            let processes = EnumeratedProcess::enumerate_other_transcriber_processes();
            let windows = list_studio_windows();
            let gpu_memory = ProcessGpuMemory::query_all_by_pid();
            (processes, windows, gpu_memory)
        })
        .await
        .wrap_err("Failed to collect OS process and GPU memory telemetry")?;
        cancellation.bail_if_cancelled()?;
        Ok(Self::assemble(
            daemon,
            enumerated_processes,
            windows,
            gpu_memory_by_pid.as_ref(),
        ))
    }

    /// Correlates daemon status, OS processes, open Studio windows, and optional GPU memory samples
    /// into a deterministic [`StatusReport`].
    #[must_use]
    pub(crate) fn assemble(
        daemon: DaemonStatusReport,
        enumerated_processes: Vec<EnumeratedProcess>,
        windows: Vec<WindowSummary>,
        gpu_memory_by_pid: Option<&BTreeMap<u32, ProcessGpuMemory>>,
    ) -> Self {
        let daemon_pid = daemon.running.then_some(daemon.pid).flatten();

        let mut windows_by_pid: BTreeMap<u32, Vec<WindowSummary>> = BTreeMap::new();
        for window in windows {
            windows_by_pid.entry(window.pid).or_default().push(window);
        }

        let mut processes: Vec<StatusProcessSnapshot> = enumerated_processes
            .into_iter()
            .map(|process| {
                let proc_windows = windows_by_pid.remove(&process.pid).unwrap_or_default();
                let role = ProcessRole::classify(process.pid, daemon_pid, proc_windows.len());
                let gpu_memory = gpu_memory_by_pid
                    .map(|by_pid| by_pid.get(&process.pid).copied().unwrap_or_default());
                StatusProcessSnapshot {
                    pid: process.pid,
                    role,
                    executable_path: process.executable_path,
                    working_set_bytes: process.working_set_bytes,
                    gpu_memory,
                    windows: proc_windows,
                }
            })
            .collect();

        processes.sort_by_key(|process| (process.role, process.pid));

        let total_processes = processes.len();
        let total_open_windows = processes.iter().map(|process| process.windows.len()).sum();
        let total_ram_bytes = processes
            .iter()
            .filter_map(|process| process.working_set_bytes)
            .fold(0_u64, u64::saturating_add);
        let total_dedicated_vram_bytes = gpu_memory_by_pid.map(|_| {
            processes
                .iter()
                .filter_map(|process| process.gpu_memory.map(|gpu| gpu.dedicated_bytes))
                .fold(0_u64, u64::saturating_add)
        });
        let total_shared_vram_bytes = gpu_memory_by_pid.map(|_| {
            processes
                .iter()
                .filter_map(|process| process.gpu_memory.map(|gpu| gpu.shared_bytes))
                .fold(0_u64, u64::saturating_add)
        });
        let using_vram = total_dedicated_vram_bytes.map_or(
            daemon.models.whisper_loaded || daemon.models.phone_loaded,
            |bytes| bytes > 0,
        );

        Self {
            daemon,
            processes,
            total_processes,
            total_open_windows,
            total_ram_bytes,
            total_dedicated_vram_bytes,
            total_shared_vram_bytes,
            using_vram,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::StatusReport;
    use crate::cli::status::enumerated_process::EnumeratedProcess;
    use crate::cli::status::process_gpu_memory::ProcessGpuMemory;
    use crate::cli::status::process_role::ProcessRole;
    use crate::cli::window::WindowSummary;
    use crate::daemon::DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES;
    use crate::daemon::DaemonStatusReport;
    use std::collections::BTreeMap;

    fn sample_window(pid: u32, hwnd: isize, visible: bool) -> WindowSummary {
        WindowSummary {
            hwnd,
            pid,
            title: "Teamy Transcriber Studio".into(),
            visible,
            minimized: false,
            maximized: false,
            bounds: None,
            on_screen: None,
            restored_bounds: None,
        }
    }

    #[test]
    fn correlates_daemon_studio_and_standalone_processes_with_vram_totals() {
        let mut daemon = DaemonStatusReport::not_running(DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES);
        daemon.running = true;
        daemon.pid = Some(100);

        let processes = vec![
            EnumeratedProcess {
                pid: 300,
                executable_path: Some("teamy-transcriber.exe".into()),
                working_set_bytes: Some(50_000_000),
            },
            EnumeratedProcess {
                pid: 200,
                executable_path: Some("teamy-transcriber.exe".into()),
                working_set_bytes: Some(400_000_000),
            },
            EnumeratedProcess {
                pid: 100,
                executable_path: Some("teamy-transcriber.exe".into()),
                working_set_bytes: Some(120_000_000),
            },
        ];

        // Includes a Studio window for pid 200 and an unrelated browser window with pid 999.
        let windows = vec![
            sample_window(200, 11, true),
            sample_window(200, 12, false),
            sample_window(999, 99, true),
        ];

        let mut gpu = BTreeMap::new();
        gpu.insert(
            200,
            ProcessGpuMemory {
                dedicated_bytes: 10_300_000_000,
                shared_bytes: 256_000_000,
            },
        );
        // Unrelated game process PID 888 must not pollute teamy-transcriber totals.
        gpu.insert(
            888,
            ProcessGpuMemory {
                dedicated_bytes: 16_000_000_000,
                shared_bytes: 1_000_000_000,
            },
        );

        let report = StatusReport::assemble(daemon, processes, windows, Some(&gpu));

        assert_eq!(report.total_processes, 3);
        assert_eq!(report.total_open_windows, 2);
        assert_eq!(report.total_ram_bytes, 570_000_000);
        assert_eq!(report.total_dedicated_vram_bytes, Some(10_300_000_000));
        assert_eq!(report.total_shared_vram_bytes, Some(256_000_000));
        assert!(report.using_vram);

        // Ordered deterministically: Daemon first, StudioWindow second, Standalone third.
        assert_eq!(report.processes[0].pid, 100);
        assert_eq!(report.processes[0].role, ProcessRole::Daemon);
        assert_eq!(
            report.processes[0].gpu_memory,
            Some(ProcessGpuMemory::default())
        );
        assert_eq!(report.processes[0].windows, Vec::new());

        assert_eq!(report.processes[1].pid, 200);
        assert_eq!(report.processes[1].role, ProcessRole::StudioWindow);
        assert_eq!(report.processes[1].windows.len(), 2);
        assert_eq!(
            report.processes[1].gpu_memory,
            Some(ProcessGpuMemory {
                dedicated_bytes: 10_300_000_000,
                shared_bytes: 256_000_000,
            })
        );

        assert_eq!(report.processes[2].pid, 300);
        assert_eq!(report.processes[2].role, ProcessRole::Standalone);
    }

    #[test]
    fn degrades_gracefully_when_gpu_counters_are_unavailable() {
        let mut daemon = DaemonStatusReport::not_running(DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES);
        daemon.models.whisper_loaded = true;

        let processes = vec![EnumeratedProcess {
            pid: 400,
            executable_path: None,
            working_set_bytes: Some(250_000_000),
        }];

        let report = StatusReport::assemble(daemon, processes, Vec::new(), None);
        assert_eq!(report.total_processes, 1);
        assert_eq!(report.total_open_windows, 0);
        assert_eq!(report.total_ram_bytes, 250_000_000);
        assert_eq!(report.total_dedicated_vram_bytes, None);
        assert_eq!(report.total_shared_vram_bytes, None);
        assert_eq!(report.processes[0].gpu_memory, None);
        assert!(report.using_vram);
    }

    #[test]
    fn reports_not_using_vram_when_counters_are_zero_and_no_models_loaded() {
        let daemon = DaemonStatusReport::not_running(DEFAULT_DAEMON_IDLE_TIMEOUT_MINUTES);
        let gpu = BTreeMap::new();
        let report = StatusReport::assemble(daemon, Vec::new(), Vec::new(), Some(&gpu));
        assert_eq!(report.total_processes, 0);
        assert_eq!(report.total_open_windows, 0);
        assert_eq!(report.total_ram_bytes, 0);
        assert_eq!(report.total_dedicated_vram_bytes, Some(0));
        assert_eq!(report.total_shared_vram_bytes, Some(0));
        assert!(!report.using_vram);
    }
}
