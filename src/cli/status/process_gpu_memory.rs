use facet::Facet;
use std::collections::BTreeMap;
#[cfg(windows)]
use windows::Win32::System::Performance::PDH_HCOUNTER;

/// OS-reported GPU memory usage for a process, aggregated across GPU adapters.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Facet)]
pub struct ProcessGpuMemory {
    /// Dedicated GPU VRAM bytes allocated by the process.
    pub dedicated_bytes: u64,
    /// Shared system/GPU memory bytes allocated by the process.
    pub shared_bytes: u64,
}

impl ProcessGpuMemory {
    /// Parses the process ID from a Windows PDH `GPU Process Memory` instance name
    /// such as `pid_12345_luid_0x00000000_0x00010A42_phys_0`.
    #[must_use]
    pub fn parse_pdh_instance_pid(instance_name: &str) -> Option<u32> {
        let prefix = instance_name.get(..4)?;
        if !prefix.eq_ignore_ascii_case("pid_") {
            return None;
        }
        let (pid_text, _) = instance_name.get(4..)?.split_once('_')?;
        pid_text.parse::<u32>().ok()
    }

    /// Aggregates raw PDH `Dedicated Usage` and `Shared Usage` counter samples into per-PID totals.
    ///
    /// Multiple GPU adapter/LUID instances belonging to the same PID are summed with saturating
    /// arithmetic; non-PID instances such as `_Total` are ignored.
    #[must_use]
    pub fn aggregate_samples<S1, S2>(
        dedicated_samples: impl IntoIterator<Item = (S1, u64)>,
        shared_samples: impl IntoIterator<Item = (S2, u64)>,
    ) -> BTreeMap<u32, Self>
    where
        S1: AsRef<str>,
        S2: AsRef<str>,
    {
        let mut by_pid: BTreeMap<u32, Self> = BTreeMap::new();
        for (instance_name, bytes) in dedicated_samples {
            if let Some(pid) = Self::parse_pdh_instance_pid(instance_name.as_ref()) {
                let entry = by_pid.entry(pid).or_default();
                entry.dedicated_bytes = entry.dedicated_bytes.saturating_add(bytes);
            }
        }
        for (instance_name, bytes) in shared_samples {
            if let Some(pid) = Self::parse_pdh_instance_pid(instance_name.as_ref()) {
                let entry = by_pid.entry(pid).or_default();
                entry.shared_bytes = entry.shared_bytes.saturating_add(bytes);
            }
        }
        by_pid
    }

    /// Queries per-PID dedicated and shared GPU memory usage from Windows PDH
    /// (`\GPU Process Memory(*)\Dedicated Usage` and `Shared Usage`).
    ///
    /// Returns `None` if GPU performance counters are unavailable on this host.
    #[cfg(windows)]
    #[must_use]
    pub fn query_all_by_pid() -> Option<BTreeMap<u32, Self>> {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Performance::PDH_HQUERY;
        use windows::Win32::System::Performance::PdhAddEnglishCounterW;
        use windows::Win32::System::Performance::PdhCollectQueryData;
        use windows::Win32::System::Performance::PdhOpenQueryW;
        use windows::core::Owned;
        use windows::core::PCWSTR;
        use windows::core::w;

        let mut raw_query = PDH_HQUERY::default();
        // SAFETY: Opening a real-time PDH query with a null data source writes its handle into `raw_query`.
        let open_status = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &raw mut raw_query) };
        if open_status != ERROR_SUCCESS.0 || raw_query.is_invalid() {
            tracing::debug!(status = open_status, "PDH GPU memory query open failed");
            return None;
        }
        // SAFETY: `PdhOpenQueryW` succeeded and initialized `raw_query`, owned exclusively by this scope.
        let query = unsafe { Owned::new(raw_query) };

        let mut dedicated_counter = PDH_HCOUNTER::default();
        // SAFETY: `*query` is a live PDH query handle and `dedicated_counter` is a valid out-pointer.
        let add_dedicated_status = unsafe {
            PdhAddEnglishCounterW(
                *query,
                w!(r"\GPU Process Memory(*)\Dedicated Usage"),
                0,
                &raw mut dedicated_counter,
            )
        };
        if add_dedicated_status != ERROR_SUCCESS.0 {
            tracing::debug!(
                status = add_dedicated_status,
                "PDH GPU Dedicated Usage counter unavailable"
            );
            return None;
        }

        let mut shared_counter = PDH_HCOUNTER::default();
        // SAFETY: `*query` is a live PDH query handle and `shared_counter` is a valid out-pointer.
        let add_shared_status = unsafe {
            PdhAddEnglishCounterW(
                *query,
                w!(r"\GPU Process Memory(*)\Shared Usage"),
                0,
                &raw mut shared_counter,
            )
        };
        if add_shared_status != ERROR_SUCCESS.0 {
            tracing::debug!(
                status = add_shared_status,
                "PDH GPU Shared Usage counter unavailable"
            );
            return None;
        }

        // SAFETY: `*query` is a live PDH query containing valid counters.
        let collect_status = unsafe { PdhCollectQueryData(*query) };
        if collect_status != ERROR_SUCCESS.0 {
            tracing::debug!(status = collect_status, "PDH GPU memory collect failed");
            return None;
        }

        let dedicated_samples = read_pdh_large_counter_array(dedicated_counter)?;
        let shared_samples = read_pdh_large_counter_array(shared_counter)?;
        Some(Self::aggregate_samples(dedicated_samples, shared_samples))
    }

    /// GPU performance counter inspection is Windows-specific; returns `None` on other platforms.
    #[cfg(not(windows))]
    #[must_use]
    pub const fn query_all_by_pid() -> Option<BTreeMap<u32, Self>> {
        None
    }
}

#[cfg(windows)]
fn read_pdh_large_counter_array(counter: PDH_HCOUNTER) -> Option<Vec<(String, u64)>> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Performance::PDH_CSTATUS_NEW_DATA;
    use windows::Win32::System::Performance::PDH_CSTATUS_NO_INSTANCE;
    use windows::Win32::System::Performance::PDH_CSTATUS_VALID_DATA;
    use windows::Win32::System::Performance::PDH_FMT_COUNTERVALUE_ITEM_W;
    use windows::Win32::System::Performance::PDH_FMT_LARGE;
    use windows::Win32::System::Performance::PDH_MORE_DATA;
    use windows::Win32::System::Performance::PDH_NO_DATA;
    use windows::Win32::System::Performance::PdhGetFormattedCounterArrayW;

    const MAX_RESIZE_ATTEMPTS: usize = 4;

    let mut buffer_size = 0_u32;
    let mut item_count = 0_u32;
    // SAFETY: Passing `None` as the item buffer queries only the required byte size for `counter`.
    let initial_status = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_LARGE,
            &raw mut buffer_size,
            &raw mut item_count,
            None,
        )
    };
    if initial_status == PDH_NO_DATA || initial_status == PDH_CSTATUS_NO_INSTANCE {
        return Some(Vec::new());
    }
    if initial_status == ERROR_SUCCESS.0 && item_count == 0 {
        return Some(Vec::new());
    }
    if initial_status != PDH_MORE_DATA {
        tracing::debug!(
            status = initial_status,
            "PDH counter array size query failed"
        );
        return None;
    }

    let item_size = size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
    for _ in 0..MAX_RESIZE_ATTEMPTS {
        let required_bytes = usize::try_from(buffer_size).ok()?;
        if required_bytes == 0 {
            return Some(Vec::new());
        }
        let elem_count = required_bytes.div_ceil(item_size);
        let mut buffer = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); elem_count];
        let allocated_bytes = elem_count.checked_mul(item_size)?;
        let mut actual_buffer_size = u32::try_from(allocated_bytes).ok()?;
        let mut actual_item_count = 0_u32;
        // SAFETY: `buffer` is properly aligned for `PDH_FMT_COUNTERVALUE_ITEM_W` and exposes
        // `actual_buffer_size` writable bytes for both item headers and trailing UTF-16 names.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_LARGE,
                &raw mut actual_buffer_size,
                &raw mut actual_item_count,
                Some(buffer.as_mut_ptr()),
            )
        };
        if status == PDH_MORE_DATA {
            buffer_size = actual_buffer_size;
            continue;
        }
        if status == PDH_NO_DATA || status == PDH_CSTATUS_NO_INSTANCE {
            return Some(Vec::new());
        }
        if status != ERROR_SUCCESS.0 {
            tracing::debug!(status, "PDH counter array read failed");
            return None;
        }

        let count = usize::try_from(actual_item_count).ok()?.min(buffer.len());
        let mut samples = Vec::with_capacity(count);
        for item in &buffer[..count] {
            let cstatus = item.FmtValue.CStatus;
            if cstatus != PDH_CSTATUS_VALID_DATA && cstatus != PDH_CSTATUS_NEW_DATA {
                continue;
            }
            if item.szName.is_null() {
                continue;
            }
            // SAFETY: `PdhGetFormattedCounterArrayW` populated `item.szName` with a NUL-terminated
            // UTF-16 instance name stored inside `buffer`, which stays alive for this read.
            let Ok(instance_name) = (unsafe { item.szName.to_string() }) else {
                continue;
            };
            // SAFETY: `PdhGetFormattedCounterArrayW` formatted `FmtValue` with `PDH_FMT_LARGE` and
            // reported valid/new data in `CStatus`, so `Anonymous.largeValue` is active.
            let raw_bytes = unsafe { item.FmtValue.Anonymous.largeValue };
            let Ok(bytes) = u64::try_from(raw_bytes) else {
                continue;
            };
            samples.push((instance_name, bytes));
        }
        return Some(samples);
    }

    tracing::debug!("PDH counter array required resizing beyond retry budget");
    None
}

#[cfg(test)]
mod tests {
    use super::ProcessGpuMemory;

    #[test]
    fn parses_standard_and_case_insensitive_pdh_pid_instances() {
        assert_eq!(
            ProcessGpuMemory::parse_pdh_instance_pid("pid_12345_luid_0x00000000_0x00010A42_phys_0"),
            Some(12345)
        );
        assert_eq!(
            ProcessGpuMemory::parse_pdh_instance_pid("PID_42_luid_0x00000000_0x0000BEEF_phys_1"),
            Some(42)
        );
        assert_eq!(
            ProcessGpuMemory::parse_pdh_instance_pid("Pid_0_phys_0"),
            Some(0)
        );
    }

    #[test]
    fn rejects_non_pid_and_malformed_pdh_instances() {
        for invalid in [
            "",
            "_Total",
            "pid_12345",
            "pid__luid_0x0_phys_0",
            "pid_notanumber_luid_0x0_phys_0",
            "pid_999999999999999_luid_0x0_phys_0",
            "process_1234_luid_0x0_phys_0",
            "épid_1234_luid_0x0",
        ] {
            assert_eq!(
                ProcessGpuMemory::parse_pdh_instance_pid(invalid),
                None,
                "expected None for instance {invalid:?}"
            );
        }
    }

    #[test]
    fn aggregates_multiple_gpu_adapters_per_pid_and_ignores_totals() {
        let dedicated = [
            ("pid_100_luid_0x00000000_0x00000001_phys_0", 4_000_000_000),
            ("pid_100_luid_0x00000000_0x00000002_phys_0", 500_000_000),
            ("pid_200_luid_0x00000000_0x00000001_phys_0", 0),
            ("_Total", 9_999_999_999),
        ];
        let shared = [
            ("pid_100_luid_0x00000000_0x00000001_phys_0", 128_000_000),
            ("pid_200_luid_0x00000000_0x00000001_phys_0", 64_000_000),
            ("pid_300_luid_0x00000000_0x00000001_phys_0", 32_000_000),
        ];

        let aggregated = ProcessGpuMemory::aggregate_samples(dedicated, shared);
        assert_eq!(
            aggregated.get(&100),
            Some(&ProcessGpuMemory {
                dedicated_bytes: 4_500_000_000,
                shared_bytes: 128_000_000,
            })
        );
        assert_eq!(
            aggregated.get(&200),
            Some(&ProcessGpuMemory {
                dedicated_bytes: 0,
                shared_bytes: 64_000_000,
            })
        );
        assert_eq!(
            aggregated.get(&300),
            Some(&ProcessGpuMemory {
                dedicated_bytes: 0,
                shared_bytes: 32_000_000,
            })
        );
        assert_eq!(aggregated.len(), 3);
    }

    #[test]
    fn saturates_instead_of_overflowing_on_extreme_samples() {
        let aggregated = ProcessGpuMemory::aggregate_samples(
            [("pid_7_phys_0", u64::MAX), ("pid_7_phys_1", 10)],
            [("pid_7_phys_0", u64::MAX), ("pid_7_phys_1", 20)],
        );
        assert_eq!(
            aggregated.get(&7),
            Some(&ProcessGpuMemory {
                dedicated_bytes: u64::MAX,
                shared_bytes: u64::MAX,
            })
        );
    }
}
