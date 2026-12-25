//! Spawn the resident daemon without inheriting caller stdout/stderr pipe handles.
//!
//! On Windows, `std::process::Command::spawn()` passes `bInheritHandles = TRUE` whenever
//! stdio redirection (including `Stdio::null()`) is configured. When a caller pipes a
//! short-lived CLI invocation (`teamy-transcriber transcribe file.wav | ConvertFrom-Json`),
//! the detached daemon would otherwise inherit the caller's stdout pipe write end and block
//! the pipeline from observing EOF until the daemon exits.

use crate::paths::APP_CACHE_ENV_VAR;
use crate::paths::APP_HOME_ENV_VAR;
use crate::paths::AppHome;
use crate::paths::CacheHome;
use eyre::Result;
#[cfg(windows)]
use std::ffi::OsStr;
#[cfg(windows)]
use std::ffi::OsString;
use std::path::Path;

/// Spawn `executable daemon start --idle-timeout-minutes <N>` detached from the caller's
/// console and without inheriting any caller handles (including stdout/stderr pipes).
///
/// # Errors
///
/// Returns an error if command-line or environment encoding fails or OS process creation fails.
pub(crate) fn spawn_detached_daemon(
    executable: &Path,
    app_home: &AppHome,
    cache_home: &CacheHome,
    idle_timeout_minutes: u32,
) -> Result<()> {
    let idle_str = idle_timeout_minutes.to_string();
    let arguments = [
        "daemon",
        "start",
        "--idle-timeout-minutes",
        idle_str.as_str(),
    ];
    let env_overrides = [
        (APP_HOME_ENV_VAR, app_home.as_os_str()),
        (APP_CACHE_ENV_VAR, cache_home.as_os_str()),
    ];
    spawn_detached_impl(executable, &arguments, &env_overrides)
}

#[cfg(windows)]
fn spawn_detached_impl(
    executable: &Path,
    arguments: &[&str],
    env_overrides: &[(&str, &OsStr)],
) -> Result<()> {
    use eyre::Context;
    use eyre::ensure;
    use std::ffi::c_void;
    use std::mem;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Threading::CREATE_NO_WINDOW;
    use windows::Win32::System::Threading::CREATE_UNICODE_ENVIRONMENT;
    use windows::Win32::System::Threading::CreateProcessW;
    use windows::Win32::System::Threading::DETACHED_PROCESS;
    use windows::Win32::System::Threading::PROCESS_INFORMATION;
    use windows::Win32::System::Threading::STARTUPINFOW;
    use windows::core::Owned;
    use windows::core::PCWSTR;
    use windows::core::PWSTR;

    let mut application: Vec<u16> = executable.as_os_str().encode_wide().collect();
    ensure!(
        !application.is_empty() && !application.contains(&0),
        "invalid daemon executable path"
    );
    application.push(0);

    let mut command = Vec::new();
    append_windows_argument(&mut command, executable.as_os_str())?;
    for arg in arguments {
        command.push(u16::from(b' '));
        append_windows_argument(&mut command, OsStr::new(arg))?;
    }
    ensure!(command.len() < 32_767, "daemon launch command too long");
    command.push(0);

    let env_block = build_unicode_environment_block(std::env::vars_os(), env_overrides)?;

    let startup = STARTUPINFOW {
        cb: u32::try_from(mem::size_of::<STARTUPINFOW>())?,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    let flags = CREATE_NO_WINDOW | DETACHED_PROCESS | CREATE_UNICODE_ENVIRONMENT;

    // SAFETY: `application`, `command`, and `env_block` are live NUL-terminated UTF-16 buffers,
    // `startup` and `process` are properly initialized structs, and `binherithandles = false`
    // prevents the detached daemon from inheriting any caller stdio or pipe handles.
    unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            Some(env_block.as_ptr().cast::<c_void>()),
            PCWSTR::null(),
            &raw const startup,
            &raw mut process,
        )
    }
    .wrap_err("spawning detached teamy-transcriber daemon via CreateProcessW")?;

    // SAFETY: Successful `CreateProcessW` transfers ownership of `hThread` to this process.
    let _thread = unsafe { Owned::new(process.hThread) };
    // SAFETY: Successful `CreateProcessW` transfers ownership of `hProcess` to this process.
    let _process = unsafe { Owned::new(process.hProcess) };
    Ok(())
}

#[cfg(not(windows))]
fn spawn_detached_impl(
    executable: &Path,
    arguments: &[&str],
    env_overrides: &[(&str, &std::ffi::OsStr)],
) -> Result<()> {
    use std::process::Command;
    use std::process::Stdio;

    let mut cmd = Command::new(executable);
    cmd.args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in env_overrides {
        cmd.env(key, value);
    }
    let _child = cmd.spawn()?;
    Ok(())
}

#[cfg(windows)]
fn append_windows_argument(output: &mut Vec<u16>, value: &OsStr) -> Result<()> {
    use eyre::ensure;
    use std::iter::repeat_n;
    use std::os::windows::ffi::OsStrExt;

    const QUOTE: u16 = 0x0022;
    const BACKSLASH: u16 = 0x005C;

    output.push(QUOTE);
    let mut slashes = 0_usize;
    for unit in value.encode_wide() {
        ensure!(unit != 0, "daemon launch argument contains NUL");
        if unit == BACKSLASH {
            slashes += 1;
            continue;
        }
        let count = if unit == QUOTE {
            slashes * 2 + 1
        } else {
            slashes
        };
        output.extend(repeat_n(BACKSLASH, count));
        output.push(unit);
        slashes = 0;
    }
    output.extend(repeat_n(BACKSLASH, slashes * 2));
    output.push(QUOTE);
    Ok(())
}

#[cfg(windows)]
fn build_unicode_environment_block(
    base: impl IntoIterator<Item = (OsString, OsString)>,
    overrides: &[(&str, &OsStr)],
) -> Result<Vec<u16>> {
    use eyre::ensure;
    use std::os::windows::ffi::OsStrExt;

    let mut entries: Vec<(OsString, OsString)> = base
        .into_iter()
        .filter(|(key, _)| {
            !overrides
                .iter()
                .any(|(over_key, _)| key.eq_ignore_ascii_case(over_key))
        })
        .collect();
    for (key, value) in overrides {
        entries.push((OsString::from(key), (*value).to_os_string()));
    }
    entries.sort_by(|(left, _), (right, _)| {
        let left_upper: Vec<u16> = left.encode_wide().map(ascii_uppercase_u16).collect();
        let right_upper: Vec<u16> = right.encode_wide().map(ascii_uppercase_u16).collect();
        left_upper.cmp(&right_upper)
    });

    let mut block = Vec::new();
    for (key, value) in entries {
        let key_units: Vec<u16> = key.encode_wide().collect();
        let val_units: Vec<u16> = value.encode_wide().collect();
        ensure!(
            !key_units.contains(&0) && !val_units.contains(&0),
            "daemon environment variable contains NUL"
        );
        block.extend_from_slice(&key_units);
        block.push(u16::from(b'='));
        block.extend_from_slice(&val_units);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

#[cfg(windows)]
const fn ascii_uppercase_u16(unit: u16) -> u16 {
    const LOWER_A: u16 = 0x0061;
    const LOWER_Z: u16 = 0x007A;
    const CASE_OFFSET: u16 = 0x0020;
    match unit {
        LOWER_A..=LOWER_Z => unit - CASE_OFFSET,
        _ => unit,
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn windows_argument_quoting_handles_spaces_quotes_trailing_slashes_and_rejects_nul() {
        for (input, expected) in [
            ("", "\"\""),
            ("with space", "\"with space\""),
            ("a\"b", "\"a\\\"b\""),
            ("tail\\", "\"tail\\\\\""),
        ] {
            let mut output = Vec::new();
            append_windows_argument(&mut output, OsStr::new(input)).unwrap();
            assert_eq!(String::from_utf16(&output).unwrap(), expected);
        }
        let _ = append_windows_argument(&mut Vec::new(), OsStr::new("bad\0arg")).unwrap_err();
    }

    #[test]
    fn unicode_environment_block_deduplicates_case_insensitively_and_sorts() {
        let base = vec![
            (OsString::from("Z_VAR"), OsString::from("1")),
            (
                OsString::from("teamy_transcriber_home_dir"),
                OsString::from("old-home"),
            ),
            (OsString::from("a_var"), OsString::from("2")),
        ];
        let block =
            build_unicode_environment_block(base, &[(APP_HOME_ENV_VAR, OsStr::new("new-home"))])
                .unwrap();
        assert!(block.ends_with(&[0, 0]));
        let decoded: Vec<String> = block[..block.len() - 1]
            .split(|&unit| unit == 0)
            .filter(|slice| !slice.is_empty())
            .map(|slice| String::from_utf16(slice).unwrap())
            .collect();
        assert_eq!(
            decoded,
            vec!["a_var=2", "TEAMY_TRANSCRIBER_HOME_DIR=new-home", "Z_VAR=1",]
        );
    }
}
