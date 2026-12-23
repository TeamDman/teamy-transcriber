//! Windows multi-monitor DPI and minimum track-size corrections for `eframe`/`winit`.
//!
//! Works around two upstream Windows 11 mixed-DPI bugs in `eframe 0.36` / `winit 0.30.13`:
//! 1. `egui-winit` freezes `min_inner_size` as `PhysicalSize` using the startup monitor's DPI
//!    and never updates it on `ScaleFactorChanged`, so moving across monitors with different
//!    DPI scales snaps to a different logical minimum size and can block Win+Arrow snapping.
//! 2. `winit 0.30.13`'s `WM_DPICHANGED` handler overrides Windows 11's `suggested_rect` with
//!    manual re-scaling, title-bar cursor bias during edge resizes, and pixel nudging across
//!    monitor boundaries (`rust-windowing/winit#4041`, fixed upstream on `master` in PR `#4341`
//!    but not yet published in `0.30.x`).
//!
//! Subclassing the root `HWND` lets `winit` update its internal scale factor and notify `egui`
//! while enforcing exact per-monitor DPI minimum track sizes in `WM_GETMINMAXINFO` and applying
//! Windows's canonical `suggested_rect` in `WM_DPICHANGED` without recursive DPI ping-pong.

use raw_window_handle::HasWindowHandle;

/// Standard Windows baseline DPI (100% scale).
const BASE_DPI: u32 = 96;

/// Compute the physical minimum inner size in pixels for a given DPI and `egui` zoom factor.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    reason = "bounded logical window dimensions scaled by monitor DPI fit in i32"
)]
pub(crate) fn scaled_min_inner_pixels(
    min_logical: [f32; 2],
    dpi: u32,
    zoom_factor: f32,
) -> (i32, i32) {
    let effective_dpi = if dpi == 0 { BASE_DPI } else { dpi };
    let zoom = if zoom_factor.is_finite() && zoom_factor > 0.0 {
        f64::from(zoom_factor)
    } else {
        1.0
    };
    let scale = (f64::from(effective_dpi) / f64::from(BASE_DPI)) * zoom;
    let width = (f64::from(min_logical[0].max(1.0)) * scale)
        .round()
        .clamp(1.0, 16_384.0) as i32;
    let height = (f64::from(min_logical[1].max(1.0)) * scale)
        .round()
        .clamp(1.0, 16_384.0) as i32;
    (width, height)
}

/// Whether a Win32 `RECT` suggested by `WM_DPICHANGED` has positive dimensions.
#[must_use]
pub(crate) const fn is_valid_suggested_rect(left: i32, top: i32, right: i32, bottom: i32) -> bool {
    right > left && bottom > top
}

#[cfg(windows)]
mod platform {
    use super::BASE_DPI;
    use super::is_valid_suggested_rect;
    use super::scaled_min_inner_pixels;
    use raw_window_handle::HasWindowHandle;
    use raw_window_handle::RawWindowHandle;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::CallWindowProcW;
    use windows::Win32::UI::WindowsAndMessaging::DefWindowProcW;
    use windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE;
    use windows::Win32::UI::WindowsAndMessaging::GWL_STYLE;
    use windows::Win32::UI::WindowsAndMessaging::GWLP_WNDPROC;
    use windows::Win32::UI::WindowsAndMessaging::GetMenu;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowLongW;
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    use windows::Win32::UI::WindowsAndMessaging::MINMAXINFO;
    use windows::Win32::UI::WindowsAndMessaging::SIZE_MINIMIZED;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE;
    use windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER;
    use windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW;
    use windows::Win32::UI::WindowsAndMessaging::SetWindowPos;
    use windows::Win32::UI::WindowsAndMessaging::ShowWindow;
    use windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE;
    use windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE;
    use windows::Win32::UI::WindowsAndMessaging::WM_DPICHANGED;
    use windows::Win32::UI::WindowsAndMessaging::WM_GETMINMAXINFO;
    use windows::Win32::UI::WindowsAndMessaging::WM_NCDESTROY;
    use windows::Win32::UI::WindowsAndMessaging::WM_SIZE;
    use windows::Win32::UI::WindowsAndMessaging::WNDPROC;

    // A completed minimize covers the caption button, keyboard and taskbar.
    // Restoration, Close and Exit follow their usual Win32 paths.
    fn hide_on_minimize(enabled: bool, msg: u32, reason: WPARAM) -> bool {
        enabled && msg == WM_SIZE && reason.0 == SIZE_MINIMIZED as usize
    }

    #[test]
    fn only_native_minimize_with_tray_enabled_hides() {
        use windows::Win32::UI::WindowsAndMessaging::SC_CLOSE;
        use windows::Win32::UI::WindowsAndMessaging::SC_RESTORE;
        use windows::Win32::UI::WindowsAndMessaging::SIZE_MAXIMIZED;
        use windows::Win32::UI::WindowsAndMessaging::SIZE_RESTORED;
        use windows::Win32::UI::WindowsAndMessaging::WM_CLOSE;
        use windows::Win32::UI::WindowsAndMessaging::WM_DESTROY;
        use windows::Win32::UI::WindowsAndMessaging::WM_SYSCOMMAND;
        assert!(hide_on_minimize(
            true,
            WM_SIZE,
            WPARAM(SIZE_MINIMIZED as usize)
        ));
        assert!(!hide_on_minimize(
            false,
            WM_SIZE,
            WPARAM(SIZE_MINIMIZED as usize)
        ));
        for (msg, code) in [
            (WM_SIZE, SIZE_RESTORED),
            (WM_SIZE, SIZE_MAXIMIZED),
            (WM_CLOSE, 0),
            (WM_DESTROY, 0),
            (WM_SYSCOMMAND, SC_CLOSE),
            (WM_SYSCOMMAND, SC_RESTORE),
        ] {
            assert!(!hide_on_minimize(true, msg, WPARAM(code as usize)));
        }
    }

    #[derive(Clone, Copy)]
    struct SubclassState {
        orig_proc: WNDPROC,
        min_logical: [f32; 2],
        zoom_factor: f32,
        minimize_to_tray: bool,
        in_dpi_change: bool,
        pending_dpi: Option<u32>,
    }

    thread_local! {
        static SUBCLASSES: RefCell<HashMap<isize, SubclassState>> = RefCell::new(HashMap::new());
    }

    /// Lightweight handle for updating `egui` zoom factor on the subclassed root window.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct WindowDpiGuard {
        hwnd_key: Option<isize>,
    }

    impl WindowDpiGuard {
        pub(crate) fn install(
            handle_owner: &impl HasWindowHandle,
            min_logical: [f32; 2],
            zoom_factor: f32,
        ) -> Self {
            let Ok(window_handle) = handle_owner.window_handle() else {
                return Self { hwnd_key: None };
            };
            let RawWindowHandle::Win32(win32) = window_handle.as_raw() else {
                return Self { hwnd_key: None };
            };
            let hwnd_key = win32.hwnd.get();
            let hwnd = HWND(hwnd_key as *mut c_void);
            let proc_addr = (studio_wndproc as *const ()).addr().cast_signed();
            // SAFETY: `hwnd` is a valid Win32 window handle owned by this GUI thread, and
            // `studio_wndproc` matches Win32's `WNDPROC` ABI.
            let prev = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc_addr) };
            if prev == 0 {
                return Self { hwnd_key: None };
            }
            // SAFETY: Non-zero `GWLP_WNDPROC` returned by `SetWindowLongPtrW` is a valid
            // Win32 `WNDPROC` function pointer for `CallWindowProcW`.
            let orig_proc: WNDPROC = unsafe { std::mem::transmute(prev) };
            SUBCLASSES.with(|cell| {
                if let Ok(mut map) = cell.try_borrow_mut() {
                    map.insert(
                        hwnd_key,
                        SubclassState {
                            orig_proc,
                            min_logical,
                            zoom_factor,
                            minimize_to_tray: false,
                            in_dpi_change: false,
                            pending_dpi: None,
                        },
                    );
                }
            });
            Self {
                hwnd_key: Some(hwnd_key),
            }
        }

        pub(crate) const fn hwnd_bits(&self) -> Option<isize> {
            self.hwnd_key
        }

        pub(crate) fn set_minimize_to_tray(&self, enabled: bool) {
            if let Some(key) = self.hwnd_key {
                SUBCLASSES.with(|cell| {
                    if let Some(state) = cell.borrow_mut().get_mut(&key) {
                        state.minimize_to_tray = enabled;
                    }
                });
            }
        }

        pub(crate) fn hidden_to_tray(&self) -> bool {
            self.hwnd_key.is_some_and(|key| {
                let hwnd = HWND(key as *mut c_void);
                // SAFETY: Querying iconic state for our root window on its owning thread.
                let iconic = unsafe { IsIconic(hwnd) }.as_bool();
                // SAFETY: Querying visibility for our root window on its owning thread.
                let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
                iconic && !visible
            })
        }

        pub(crate) fn update_zoom_factor(&self, zoom_factor: f32) {
            let Some(hwnd_key) = self.hwnd_key else {
                return;
            };
            SUBCLASSES.with(|cell| {
                if let Ok(mut map) = cell.try_borrow_mut()
                    && let Some(state) = map.get_mut(&hwnd_key)
                {
                    state.zoom_factor = zoom_factor;
                }
            });
        }
    }

    struct DpiChangeGuard {
        hwnd_key: isize,
    }

    impl Drop for DpiChangeGuard {
        fn drop(&mut self) {
            SUBCLASSES.with(|cell| {
                if let Ok(mut map) = cell.try_borrow_mut()
                    && let Some(state) = map.get_mut(&self.hwnd_key)
                {
                    state.in_dpi_change = false;
                    state.pending_dpi = None;
                }
            });
        }
    }

    unsafe extern "system" fn studio_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let hwnd_key = hwnd.0 as isize;
        let state_snapshot = SUBCLASSES.with(|cell| {
            cell.try_borrow()
                .ok()
                .and_then(|map| map.get(&hwnd_key).copied())
        });
        let Some(state) = state_snapshot else {
            // SAFETY: Fallback to default Win32 procedure when subclass state is absent.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        };

        match msg {
            WM_NCDESTROY => {
                SUBCLASSES.with(|cell| {
                    if let Ok(mut map) = cell.try_borrow_mut() {
                        map.remove(&hwnd_key);
                    }
                });
                let orig_addr = state
                    .orig_proc
                    .map_or(0, |proc_fn| (proc_fn as *const ()).addr().cast_signed());
                if orig_addr != 0 {
                    // SAFETY: Restores the original `winit` window procedure on destruction.
                    let _ = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, orig_addr) };
                }
                call_prev(state.orig_proc, hwnd, msg, wparam, lparam)
            }
            _ if hide_on_minimize(state.minimize_to_tray, msg, wparam) => {
                // Winit must observe the normal transition first. A minimized
                // viewport can stop painting before the next egui frame.
                let result = call_prev(state.orig_proc, hwnd, msg, wparam, lparam);
                // SAFETY: Querying iconic state for our root window on its owning thread.
                let iconic = unsafe { IsIconic(hwnd) }.as_bool();
                // SAFETY: Querying visibility for our root window on its owning thread.
                let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
                if iconic && visible {
                    // SAFETY: Hiding our minimized root HWND to the system tray.
                    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
                }
                result
            }
            WM_GETMINMAXINFO => {
                let result = call_prev(state.orig_proc, hwnd, msg, wparam, lparam);
                apply_dpi_min_track_size(hwnd, state, lparam);
                result
            }
            WM_DPICHANGED => handle_dpi_changed(hwnd, hwnd_key, state, wparam, lparam),
            _ => call_prev(state.orig_proc, hwnd, msg, wparam, lparam),
        }
    }

    fn call_prev(
        orig_proc: WNDPROC,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: `orig_proc` was returned by `SetWindowLongPtrW(GWLP_WNDPROC)` for `hwnd`.
        unsafe { CallWindowProcW(orig_proc, hwnd, msg, wparam, lparam) }
    }

    fn apply_dpi_min_track_size(hwnd: HWND, state: SubclassState, lparam: LPARAM) {
        if lparam.0 == 0 {
            return;
        }
        let dpi = state.pending_dpi.unwrap_or_else(|| {
            // SAFETY: `hwnd` is the live window receiving `WM_GETMINMAXINFO`.
            let reported = unsafe { GetDpiForWindow(hwnd) };
            if reported == 0 { BASE_DPI } else { reported }
        });
        let (min_w, min_h) = scaled_min_inner_pixels(state.min_logical, dpi, state.zoom_factor);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: min_w,
            bottom: min_h,
        };
        // SAFETY: Querying standard style flags on the live window handle.
        let style = WINDOW_STYLE(unsafe { GetWindowLongW(hwnd, GWL_STYLE) }.cast_unsigned());
        // SAFETY: Querying extended style flags on the live window handle.
        let ex_style =
            WINDOW_EX_STYLE(unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) }.cast_unsigned());
        // SAFETY: Checking whether the window has a Win32 menu bar.
        let has_menu = !unsafe { GetMenu(hwnd) }.is_invalid();
        // SAFETY: `rect` is a valid stack `RECT` adjusted in place for the live DPI frame.
        let adjusted =
            unsafe { AdjustWindowRectExForDpi(&raw mut rect, style, has_menu, ex_style, dpi) };
        if adjusted.is_ok() {
            let mmi_ptr = lparam.0 as *mut MINMAXINFO;
            // SAFETY: Windows guarantees `lparam` in `WM_GETMINMAXINFO` points to a valid
            // writable `MINMAXINFO` structure for the duration of the message.
            unsafe {
                (*mmi_ptr).ptMinTrackSize = POINT {
                    x: rect.right - rect.left,
                    y: rect.bottom - rect.top,
                };
            }
        }
    }

    fn handle_dpi_changed(
        hwnd: HWND,
        hwnd_key: isize,
        state: SubclassState,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if state.in_dpi_change {
            // Absorb recursive `WM_DPICHANGED` bounce-backs triggered by `winit`'s internal
            // `SetWindowPos` before we apply Windows's canonical `suggested_rect`.
            return LRESULT(0);
        }
        let new_dpi = u32::try_from(wparam.0 & 0xFFFF).unwrap_or(BASE_DPI);
        let suggested = if lparam.0 == 0 {
            None
        } else {
            let rect_ptr = lparam.0 as *const RECT;
            // SAFETY: Windows guarantees `lparam` in `WM_DPICHANGED` points to a valid `RECT`.
            let rect = unsafe { *rect_ptr };
            is_valid_suggested_rect(rect.left, rect.top, rect.right, rect.bottom).then_some(rect)
        };

        SUBCLASSES.with(|cell| {
            if let Ok(mut map) = cell.try_borrow_mut()
                && let Some(entry) = map.get_mut(&hwnd_key)
            {
                entry.in_dpi_change = true;
                entry.pending_dpi = (new_dpi > 0).then_some(new_dpi);
            }
        });
        let _guard = DpiChangeGuard { hwnd_key };

        // Let `winit` update its internal `scale_factor` and dispatch `ScaleFactorChanged` to `egui`.
        let _ = call_prev(state.orig_proc, hwnd, WM_DPICHANGED, wparam, lparam);

        // SAFETY: Querying whether the live window is minimized before applying `suggested_rect`.
        let minimized = unsafe { IsIconic(hwnd) }.as_bool();
        if !minimized && let Some(rect) = suggested {
            // SAFETY: Applies the exact outer rectangle Windows 11 supplied in `WM_DPICHANGED`.
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        }
        LRESULT(0)
    }
}

#[cfg(not(windows))]
mod platform {
    use raw_window_handle::HasWindowHandle;

    #[derive(Clone, Copy, Debug)]
    pub(crate) struct WindowDpiGuard;

    impl WindowDpiGuard {
        pub(crate) const fn hwnd_bits(&self) -> Option<isize> {
            None
        }

        pub(crate) fn install(
            _handle_owner: &impl HasWindowHandle,
            _min_logical: [f32; 2],
            _zoom_factor: f32,
        ) -> Self {
            Self
        }

        pub(crate) fn update_zoom_factor(&self, _zoom_factor: f32) {}
    }
}

pub(crate) use platform::WindowDpiGuard;

/// Detach an Explorer-created standalone console window while preserving any shared terminal.
pub(crate) fn detach_standalone_studio_console() {
    #[cfg(windows)]
    {
        use crate::tray_console::detach_standalone_console;
        detach_standalone_console();
    }
}

/// Recover a fully offscreen normal Studio window onto the nearest monitor work area.
/// Do not move a window that still intersects a display, or a minimized window.
#[cfg(windows)]
pub(crate) fn recover_offscreen_window(hwnd_bits: isize) -> eyre::Result<bool> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::GetMonitorInfoW;
    use windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST;
    use windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONULL;
    use windows::Win32::Graphics::Gdi::MONITORINFO;
    use windows::Win32::Graphics::Gdi::MonitorFromRect;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    use windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE;
    use windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER;
    use windows::Win32::UI::WindowsAndMessaging::SetWindowPos;

    let hwnd = HWND(hwnd_bits as *mut std::ffi::c_void);
    // SAFETY: The caller supplies an enumerated Studio HWND or the app's own root HWND.
    if unsafe { IsIconic(hwnd) }.as_bool() {
        return Ok(false);
    }
    let mut rect = RECT::default();
    // SAFETY: The rectangle is initialized and writable for the Win32 call.
    unsafe { GetWindowRect(hwnd, &raw mut rect) }?;
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return Ok(false);
    }
    // SAFETY: Both monitor queries borrow a valid screen-coordinate rectangle.
    if !unsafe { MonitorFromRect(&raw const rect, MONITOR_DEFAULTTONULL) }
        .0
        .is_null()
    {
        return Ok(false);
    }
    // SAFETY: `rect` is a valid screen-coordinate rectangle populated by `GetWindowRect`.
    let monitor = unsafe { MonitorFromRect(&raw const rect, MONITOR_DEFAULTTONEAREST) };
    if monitor.0.is_null() {
        return Err(eyre::eyre!(
            "No display available for offscreen Studio recovery"
        ));
    }
    let mut info = MONITORINFO {
        cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>())?,
        ..Default::default()
    };
    // SAFETY: MONITORINFO has the required size and is writable.
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        return Err(windows::core::Error::from_thread().into());
    }
    let work = info.rcWork;
    let width = (rect.right - rect.left).min(work.right - work.left);
    let height = (rect.bottom - rect.top).min(work.bottom - work.top);
    if width <= 0 || height <= 0 {
        return Err(eyre::eyre!("Monitor work area has no usable dimensions"));
    }
    let x = work.left + (work.right - work.left - width) / 2;
    let y = work.top + (work.bottom - work.top - height) / 2;
    // SAFETY: Move only the identified Studio window; preserve z-order and focus.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }?;
    tracing::info!(x, y, width, height, "Recovered offscreen Studio window");
    Ok(true)
}

/// Install the platform multi-monitor DPI guard on the root window when supported.
#[must_use]
pub(crate) fn install_dpi_guard(
    handle_owner: &impl HasWindowHandle,
    min_logical: [f32; 2],
    zoom_factor: f32,
) -> WindowDpiGuard {
    WindowDpiGuard::install(handle_owner, min_logical, zoom_factor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_inner_pixels_scale_proportionally_across_monitor_dpis() {
        let min = [440.0, 320.0];
        assert_eq!(scaled_min_inner_pixels(min, 96, 1.0), (440, 320));
        assert_eq!(scaled_min_inner_pixels(min, 120, 1.0), (550, 400));
        assert_eq!(scaled_min_inner_pixels(min, 144, 1.0), (660, 480));
        assert_eq!(scaled_min_inner_pixels(min, 192, 1.0), (880, 640));
        // Zero DPI falls back safely to 96 DPI instead of collapsing to 0.
        assert_eq!(scaled_min_inner_pixels(min, 0, 1.0), (440, 320));
        // Respects egui zoom factor as well.
        assert_eq!(scaled_min_inner_pixels(min, 96, 1.25), (550, 400));
    }

    #[test]
    fn suggested_rect_validation_rejects_empty_or_inverted_rects() {
        assert!(is_valid_suggested_rect(0, 0, 960, 1040));
        assert!(is_valid_suggested_rect(-1920, 0, -960, 1040));
        assert!(!is_valid_suggested_rect(100, 100, 100, 500));
        assert!(!is_valid_suggested_rect(500, 100, 100, 500));
        assert!(!is_valid_suggested_rect(0, 500, 960, 500));
    }
}
