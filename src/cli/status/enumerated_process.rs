#[cfg(windows)]
use windows::Win32::Foundation::HANDLE;

/// Raw OS process metadata for a running `teamy-transcriber` process prior to status correlation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EnumeratedProcess {
    pub pid: u32,
    pub executable_path: Option<String>,
    pub working_set_bytes: Option<u64>,
}

impl EnumeratedProcess {
    /// Returns whether an OS process filename matches `teamy-transcriber.exe`.
    #[must_use]
    pub fn is_transcriber_executable_name(name: &str) -> bool {
        name.eq_ignore_ascii_case("teamy-transcriber.exe")
    }

    /// Decodes a NUL-terminated UTF-16 fixed buffer from a Win32 process entry.
    #[must_use]
    pub fn decode_nul_terminated_utf16(buffer: &[u16]) -> String {
        let len = buffer
            .iter()
            .position(|&code_unit| code_unit == 0)
            .unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..len])
    }

    /// Enumerates all live `teamy-transcriber.exe` OS processes other than the current process.
    #[cfg(windows)]
    #[must_use]
    pub fn enumerate_other_transcriber_processes() -> Vec<Self> {
        use windows::Win32::System::Diagnostics::ToolHelp::CreateToolhelp32Snapshot;
        use windows::Win32::System::Diagnostics::ToolHelp::PROCESSENTRY32W;
        use windows::Win32::System::Diagnostics::ToolHelp::Process32FirstW;
        use windows::Win32::System::Diagnostics::ToolHelp::Process32NextW;
        use windows::Win32::System::Diagnostics::ToolHelp::TH32CS_SNAPPROCESS;
        use windows::core::Owned;

        let current_pid = std::process::id();
        // SAFETY: `TH32CS_SNAPPROCESS` with PID `0` takes a system-wide process snapshot with no pointer preconditions.
        let raw_snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
            Ok(handle) => handle,
            Err(error) => {
                tracing::warn!(%error, "Unable to enumerate running teamy-transcriber processes");
                return Vec::new();
            }
        };
        // SAFETY: `CreateToolhelp32Snapshot` succeeded and returned a valid handle owned by this scope.
        let snapshot = unsafe { Owned::new(raw_snapshot) };

        let Ok(entry_size) = u32::try_from(size_of::<PROCESSENTRY32W>()) else {
            return Vec::new();
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: entry_size,
            ..Default::default()
        };

        // SAFETY: `*snapshot` is a valid Toolhelp32 process snapshot and `entry.dwSize` is initialized.
        if unsafe { Process32FirstW(*snapshot, &raw mut entry) }.is_err() {
            return Vec::new();
        }

        let mut processes = Vec::new();
        loop {
            let pid = entry.th32ProcessID;
            if pid != current_pid {
                let exe_name = Self::decode_nul_terminated_utf16(&entry.szExeFile);
                if Self::is_transcriber_executable_name(&exe_name) {
                    let (executable_path, working_set_bytes) = inspect_process_details(pid);
                    processes.push(Self {
                        pid,
                        executable_path,
                        working_set_bytes,
                    });
                }
            }
            // SAFETY: `*snapshot` is valid and `entry.dwSize` remains initialized from `Process32FirstW`.
            if unsafe { Process32NextW(*snapshot, &raw mut entry) }.is_err() {
                break;
            }
        }
        processes
    }

    /// Process enumeration is implemented with Win32 Toolhelp32 on Windows.
    #[cfg(not(windows))]
    #[must_use]
    pub const fn enumerate_other_transcriber_processes() -> Vec<Self> {
        Vec::new()
    }
}

/// Queries the working-set RAM usage (in bytes) for a single OS process ID.
///
/// Safe to call for the current process or another resident daemon PID. Returns `None`
/// on non-Windows platforms or when the OS denies inspection.
#[cfg(windows)]
#[must_use]
pub(crate) fn query_process_working_set_bytes(pid: u32) -> Option<u64> {
    if pid == std::process::id() {
        use windows::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for the current process
        // with no allocation or closing requirement.
        let current = unsafe { GetCurrentProcess() };
        return query_working_set_bytes(current);
    }
    inspect_process_details(pid).1
}

/// Working-set inspection is implemented with Win32 PSAPI on Windows.
#[cfg(not(windows))]
#[must_use]
pub(crate) const fn query_process_working_set_bytes(_pid: u32) -> Option<u64> {
    None
}

#[cfg(windows)]
fn inspect_process_details(pid: u32) -> (Option<String>, Option<u64>) {
    use windows::Win32::System::Threading::OpenProcess;
    use windows::Win32::System::Threading::PROCESS_QUERY_INFORMATION;
    use windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
    use windows::Win32::System::Threading::PROCESS_VM_READ;
    use windows::core::Owned;

    // SAFETY: Opening a process with `PROCESS_QUERY_LIMITED_INFORMATION` has no pointer preconditions.
    let raw_handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => handle,
        Err(error) => {
            tracing::debug!(pid, %error, "Unable to open process for status inspection");
            return (None, None);
        }
    };
    // SAFETY: `OpenProcess` succeeded and returned a handle owned exclusively by this scope.
    let handle = unsafe { Owned::new(raw_handle) };

    let executable_path = query_executable_path(*handle);
    let working_set_bytes = query_working_set_bytes(*handle).or_else(|| {
        // SAFETY: Fallback open for environments requiring `PROCESS_VM_READ` alongside `GetProcessMemoryInfo`.
        let raw_fallback =
            unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) }.ok()?;
        // SAFETY: `OpenProcess` succeeded and returned a handle owned exclusively by this scope.
        let fallback_handle = unsafe { Owned::new(raw_fallback) };
        query_working_set_bytes(*fallback_handle)
    });

    (executable_path, working_set_bytes)
}

#[cfg(windows)]
fn query_executable_path(handle: HANDLE) -> Option<String> {
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows::Win32::System::Threading::PROCESS_NAME_WIN32;
    use windows::Win32::System::Threading::QueryFullProcessImageNameW;
    use windows::core::PWSTR;

    let mut capacity = 512_usize;
    while capacity <= 32_768 {
        let mut buffer = vec![0_u16; capacity];
        let mut len = u32::try_from(buffer.len()).ok()?;
        // SAFETY: `handle` is an open process handle, `buffer` has `len` writable UTF-16 code units,
        // and `len` is initialized to the buffer capacity.
        match unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &raw mut len,
            )
        } {
            Ok(()) => {
                let written = usize::try_from(len).ok()?.min(buffer.len());
                return Some(String::from_utf16_lossy(&buffer[..written]));
            }
            Err(error) if error.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {
                capacity = capacity.saturating_mul(2);
            }
            Err(error) => {
                tracing::debug!(%error, "Unable to read process image path");
                return None;
            }
        }
    }
    None
}

#[cfg(windows)]
fn query_working_set_bytes(handle: HANDLE) -> Option<u64> {
    use windows::Win32::System::ProcessStatus::GetProcessMemoryInfo;
    use windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS;

    let cb = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).ok()?;
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb,
        ..Default::default()
    };
    // SAFETY: `handle` is an open process handle and `counters` is writable with `cb` set to its byte size.
    unsafe { GetProcessMemoryInfo(handle, &raw mut counters, cb) }.ok()?;
    u64::try_from(counters.WorkingSetSize).ok()
}

#[cfg(test)]
mod tests {
    use super::EnumeratedProcess;

    #[test]
    fn matches_transcriber_executable_name_case_insensitively() {
        assert!(EnumeratedProcess::is_transcriber_executable_name(
            "teamy-transcriber.exe"
        ));
        assert!(EnumeratedProcess::is_transcriber_executable_name(
            "TEAMY-TRANSCRIBER.EXE"
        ));
        assert!(!EnumeratedProcess::is_transcriber_executable_name(
            "teamy-transcriber"
        ));
        assert!(!EnumeratedProcess::is_transcriber_executable_name(
            "notepad.exe"
        ));
    }

    #[test]
    fn decodes_nul_terminated_utf16_slice() {
        let mut buffer = [0_u16; 16];
        for (slot, ch) in buffer.iter_mut().zip("abc.exe".encode_utf16()) {
            *slot = ch;
        }
        buffer[10] = u16::from(b'Z');
        assert_eq!(
            EnumeratedProcess::decode_nul_terminated_utf16(&buffer),
            "abc.exe"
        );
    }
}
