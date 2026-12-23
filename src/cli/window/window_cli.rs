use crate::cli::output::CliOutput;
use crate::cli::window::focus::WindowFocusArgs;
use crate::cli::window::hide::WindowHideArgs;
use crate::cli::window::list::WindowListArgs;
use crate::cli::window::show::WindowShowArgs;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;

/// Inspect or control open Teamy Transcriber Studio windows.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct WindowArgs {
    /// The window subcommand to run.
    #[facet(args::subcommand)]
    pub command: WindowCommand,
}

#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[repr(u8)]
pub enum WindowCommand {
    /// List open Teamy Transcriber windows.
    List(WindowListArgs),
    /// Show or restore a Teamy Transcriber window.
    Show(WindowShowArgs),
    /// Focus and bring a Teamy Transcriber window to the foreground.
    Focus(WindowFocusArgs),
    /// Hide a Teamy Transcriber window.
    Hide(WindowHideArgs),
}

impl WindowArgs {
    /// # Errors
    ///
    /// Returns an error if the window subcommand fails.
    pub async fn invoke(self) -> Result<CliOutput> {
        match self.command {
            WindowCommand::List(args) => args.invoke().await,
            WindowCommand::Show(args) => args.invoke().await,
            WindowCommand::Focus(args) => args.invoke().await,
            WindowCommand::Hide(args) => args.invoke().await,
        }
    }
}

/// Metadata describing one open Teamy Transcriber window.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct WindowSummary {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub visible: bool,
    pub minimized: bool,
}

/// Result of a window control action (`show`, `focus`, or `hide`).
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct WindowActionReport {
    pub action: String,
    pub matched: bool,
    pub hwnd: Option<isize>,
    pub title: Option<String>,
}

#[cfg(windows)]
pub(crate) fn list_studio_windows() -> Vec<WindowSummary> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    use windows::core::BOOL;

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to the live `Vec<WindowSummary>` on our stack for the duration of `EnumWindows`.
        let list = unsafe { &mut *(lparam.0 as *mut Vec<WindowSummary>) };
        // SAFETY: Querying title length of a window handle yielded by `EnumWindows`.
        let len = unsafe { GetWindowTextLengthW(hwnd) };
        if len <= 0 {
            return BOOL(1);
        }
        let Ok(buf_len) = usize::try_from(len) else {
            return BOOL(1);
        };
        let mut buffer = vec![0_u16; buf_len + 1];
        // SAFETY: Reading the window title into a buffer sized for `len + 1` UTF-16 code units.
        let copied = unsafe { GetWindowTextW(hwnd, &mut buffer) };
        if copied <= 0 {
            return BOOL(1);
        }
        let Ok(copied) = usize::try_from(copied) else {
            return BOOL(1);
        };
        let title = String::from_utf16_lossy(&buffer[..copied]);
        if !title.starts_with("Teamy Transcriber") {
            return BOOL(1);
        }
        let mut pid = 0_u32;
        // SAFETY: Querying the owning process ID for `hwnd`.
        let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        // SAFETY: Querying visibility of `hwnd`.
        let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        // SAFETY: Querying minimized state of `hwnd`.
        let minimized = unsafe { IsIconic(hwnd) }.as_bool();
        list.push(WindowSummary {
            hwnd: hwnd.0 as isize,
            pid,
            title,
            visible,
            minimized,
        });
        BOOL(1)
    }

    let mut windows = Vec::new();
    let ptr = (&raw mut windows) as isize;
    // SAFETY: `collect` only mutates `windows` synchronously during `EnumWindows`.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(ptr)) };
    windows
}

#[cfg(not(windows))]
pub(crate) fn list_studio_windows() -> Vec<WindowSummary> {
    Vec::new()
}

pub(crate) fn control_studio_window(
    action: &str,
    hwnd_filter: Option<isize>,
) -> WindowActionReport {
    let windows = list_studio_windows();
    let target = match hwnd_filter {
        Some(hwnd) => windows.into_iter().find(|window| window.hwnd == hwnd),
        None => windows.into_iter().next(),
    };
    let Some(window) = target else {
        return WindowActionReport {
            action: action.to_owned(),
            matched: false,
            hwnd: hwnd_filter,
            title: None,
        };
    };
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        use windows::Win32::UI::WindowsAndMessaging::SW_RESTORE;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
        use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
        use windows::Win32::UI::WindowsAndMessaging::ShowWindow;

        let hwnd = HWND(window.hwnd as *mut c_void);
        match action {
            "show" => {
                // SAFETY: Calling Win32 `ShowWindow` on an enumerated Teamy Transcriber HWND.
                let _ = unsafe {
                    ShowWindow(
                        hwnd,
                        if window.minimized {
                            SW_RESTORE
                        } else {
                            SW_SHOW
                        },
                    )
                };
            }
            "focus" => {
                // SAFETY: Calling Win32 `ShowWindow` on an enumerated Teamy Transcriber HWND.
                let _ = unsafe {
                    ShowWindow(
                        hwnd,
                        if window.minimized {
                            SW_RESTORE
                        } else {
                            SW_SHOW
                        },
                    )
                };
                // SAFETY: Calling Win32 `SetForegroundWindow` on an enumerated Teamy Transcriber HWND.
                let _ = unsafe { SetForegroundWindow(hwnd) };
            }
            "hide" => {
                // SAFETY: Calling Win32 `ShowWindow(SW_HIDE)` on an enumerated Teamy Transcriber HWND.
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
            _ => {}
        }
    }
    WindowActionReport {
        action: action.to_owned(),
        matched: true,
        hwnd: Some(window.hwnd),
        title: Some(window.title),
    }
}
