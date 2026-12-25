use crate::cli::output::CliOutput;
use crate::cli::window::capture::WindowCaptureArgs;
use crate::cli::window::focus::WindowFocusArgs;
use crate::cli::window::hide::WindowHideArgs;
use crate::cli::window::list::WindowListArgs;
use crate::cli::window::page::WindowPageArgs;
use crate::cli::window::show::WindowShowArgs;
use crate::paths::AppHome;
use arbitrary::Arbitrary;
use eyre::Result;
use facet::Facet;
use figue as args;
use teamy_cancellation::CancellationScope;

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
    /// Navigate an open Teamy Transcriber Studio window to a specific page.
    Page(WindowPageArgs),
    /// Capture an open Teamy Transcriber Studio window frame as a PNG file.
    Capture(WindowCaptureArgs),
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
    pub async fn invoke(
        self,
        app_home: &AppHome,
        cancellation: &CancellationScope,
    ) -> Result<CliOutput> {
        match self.command {
            WindowCommand::List(args) => args.invoke().await,
            WindowCommand::Page(args) => args.invoke(app_home, cancellation).await,
            WindowCommand::Capture(args) => args.invoke(app_home, cancellation).await,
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
    pub maximized: bool,
    /// Window rectangle in Win32 screen coordinates (may represent an iconic window).
    pub bounds: Option<WindowBounds>,
    /// Whether the actual non-minimized rectangle intersects an attached display.
    pub on_screen: Option<bool>,
    /// Normal placement rectangle in Win32 workspace coordinates.
    pub restored_bounds: Option<WindowBounds>,
}

#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct WindowBounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Result of a window control action (`show`, `focus`, or `hide`).
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct WindowActionReport {
    pub action: String,
    pub matched: bool,
    pub hwnd: Option<isize>,
    pub title: Option<String>,
    /// State observed before the requested action.
    pub before: Option<WindowSummary>,
    /// Immediate observation after the requested action, not a render receipt.
    pub after: Option<WindowSummary>,
}

#[cfg(windows)]
pub(crate) fn list_studio_windows() -> Vec<WindowSummary> {
    use crate::ui_egui::screen_rect::ScreenRect;
    use crate::ui_egui::win32_window::is_rect_reachable_on_current_monitors;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowPlacement;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    use windows::Win32::UI::WindowsAndMessaging::IsZoomed;
    use windows::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT;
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
        // SAFETY: All queries use the enumerated HWND and initialized output buffers.
        let maximized = unsafe { IsZoomed(hwnd) }.as_bool();
        let to_bounds = |rect: RECT| WindowBounds {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        let mut rect = RECT::default();
        // SAFETY: `hwnd` is enumerated and `rect` is an initialized writable output buffer.
        let bounds = match unsafe { GetWindowRect(hwnd, &raw mut rect) } {
            Ok(()) => Some(to_bounds(rect)),
            Err(error) => {
                tracing::warn!(%error, "Unable to read Studio window rectangle");
                None
            }
        };
        let on_screen = bounds.as_ref().map(|_| {
            !minimized
                && ScreenRect::new(rect.left, rect.top, rect.right, rect.bottom)
                    .is_some_and(is_rect_reachable_on_current_monitors)
        });
        let mut placement = WINDOWPLACEMENT {
            length: u32::try_from(std::mem::size_of::<WINDOWPLACEMENT>()).unwrap_or(0),
            ..Default::default()
        };
        // SAFETY: `hwnd` is enumerated and `placement` has `length` initialized to its struct size.
        let restored_bounds = match unsafe { GetWindowPlacement(hwnd, &raw mut placement) } {
            Ok(()) => Some(to_bounds(placement.rcNormalPosition)),
            Err(error) => {
                tracing::warn!(%error, "Unable to read Studio normal window placement");
                None
            }
        };
        list.push(WindowSummary {
            hwnd: hwnd.0 as isize,
            pid,
            title,
            visible,
            minimized,
            maximized,
            bounds,
            on_screen,
            restored_bounds,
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
            before: None,
            after: None,
        };
    };
    #[cfg(windows)]
    {
        use crate::ui_egui::win32_window::ensure_window_on_screen;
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
        if matches!(action, "show" | "focus")
            && let Err(error) = ensure_window_on_screen(window.hwnd)
        {
            tracing::warn!(%error, "Could not recover Studio window placement");
        }
    }
    WindowActionReport {
        action: action.to_owned(),
        matched: true,
        hwnd: Some(window.hwnd),
        title: Some(window.title.clone()),
        after: list_studio_windows()
            .into_iter()
            .find(|candidate| candidate.hwnd == window.hwnd && candidate.pid == window.pid),
        before: Some(window),
    }
}
