//! Native Windows `UpdateLayeredWindow` floating dictation overlay.
//!
//! Runs on its own lightweight Win32 window thread completely independent of `eframe`,
//! so it renders true per-pixel alpha translucency with anti-aliased rounded corners
//! and drop shadow, never steals keyboard focus (`WS_EX_NOACTIVATE`), never appears in
//! the taskbar (`WS_EX_TOOLWINDOW`), and works identically even when the main app is
//! minimized to the system tray.

pub(crate) mod canvas;

use crate::ui_egui::hotkeys::SharedHotkeyState;
use crate::ui_egui::hotkeys::TranscriptCopyOptions;
use crate::ui_egui::session::StudioData;
use eframe::egui::Context;
use std::sync::Arc;
use std::sync::Mutex;

/// Thread-safe handle used to wake the native overlay window whenever its state changes.
#[derive(Clone, Debug, Default)]
pub struct OverlayNotifier {
    #[cfg(windows)]
    hwnd_bits: Option<isize>,
}

impl OverlayNotifier {
    /// Wake the overlay window immediately so it shows, updates, or hides.
    pub fn notify(&self) {
        #[cfg(windows)]
        if let Some(bits) = self.hwnd_bits {
            platform::post_sync(bits);
        }
    }
}

/// Owns the background native dictation overlay window thread.
pub struct DictationOverlay {
    notifier: OverlayNotifier,
    #[cfg(windows)]
    inner: Option<platform::Win32Overlay>,
}

impl std::fmt::Debug for DictationOverlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DictationOverlay")
            .field("notifier", &self.notifier)
            .finish_non_exhaustive()
    }
}

impl DictationOverlay {
    /// Start the native floating overlay thread (initially hidden until triggered).
    #[must_use]
    pub(crate) fn start(
        shared: Arc<Mutex<SharedHotkeyState>>,
        studio: Arc<Mutex<StudioData>>,
        copy_options: Arc<TranscriptCopyOptions>,
        ctx: Context,
    ) -> Self {
        #[cfg(windows)]
        {
            let inner = platform::Win32Overlay::start(shared, studio, copy_options, ctx);
            let notifier = OverlayNotifier {
                hwnd_bits: inner.as_ref().map(platform::Win32Overlay::hwnd_bits),
            };
            Self { notifier, inner }
        }
        #[cfg(not(windows))]
        {
            let _ = (shared, studio, copy_options, ctx);
            Self {
                notifier: OverlayNotifier::default(),
            }
        }
    }

    /// Return a cloneable handle for waking the overlay thread from hotkey callbacks.
    #[must_use]
    pub fn notifier(&self) -> OverlayNotifier {
        self.notifier.clone()
    }

    /// Destroy the overlay window and join its thread cleanly.
    pub fn shutdown(&mut self) {
        #[cfg(windows)]
        if let Some(mut inner) = self.inner.take() {
            inner.shutdown();
        }
    }
}

impl Drop for DictationOverlay {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
mod platform {
    use super::canvas::OverlayFrameInput;
    use super::canvas::OverlayRenderer;
    use super::canvas::PixelRect;
    use super::canvas::SHADOW_MARGIN_LOGICAL;
    use crate::ui_egui::hotkeys::OverlayPhase;
    use crate::ui_egui::hotkeys::SharedHotkeyState;
    use crate::ui_egui::hotkeys::TranscriptCopyOptions;
    use crate::ui_egui::hotkeys::cycle_overlay_text_mode;
    use crate::ui_egui::session::SessionStatus;
    use crate::ui_egui::session::StudioData;
    use crate::ui_egui::theme::StudioTheme;
    use crate::ui_egui::views::live::format_transcript;
    use crate::ui_egui::win32_window::is_valid_suggested_rect;
    use eframe::egui::Color32;
    use eframe::egui::Context;
    use eframe::egui::Theme;
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::ptr::copy_nonoverlapping;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::mpsc::SyncSender;
    use std::sync::mpsc::sync_channel;
    use std::thread;
    use std::thread::JoinHandle;
    use std::time::Duration;
    use std::time::Instant;
    use tracing::info;
    use tracing::warn;
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::Graphics::Gdi::AC_SRC_ALPHA;
    use windows::Win32::Graphics::Gdi::AC_SRC_OVER;
    use windows::Win32::Graphics::Gdi::BI_RGB;
    use windows::Win32::Graphics::Gdi::BITMAPINFO;
    use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
    use windows::Win32::Graphics::Gdi::BLENDFUNCTION;
    use windows::Win32::Graphics::Gdi::CreateCompatibleDC;
    use windows::Win32::Graphics::Gdi::CreateDIBSection;
    use windows::Win32::Graphics::Gdi::DEVMODEW;
    use windows::Win32::Graphics::Gdi::DIB_RGB_COLORS;
    use windows::Win32::Graphics::Gdi::DeleteDC;
    use windows::Win32::Graphics::Gdi::DeleteObject;
    use windows::Win32::Graphics::Gdi::ENUM_CURRENT_SETTINGS;
    use windows::Win32::Graphics::Gdi::EnumDisplaySettingsW;
    use windows::Win32::Graphics::Gdi::GetMonitorInfoW;
    use windows::Win32::Graphics::Gdi::HBITMAP;
    use windows::Win32::Graphics::Gdi::HDC;
    use windows::Win32::Graphics::Gdi::HGDIOBJ;
    use windows::Win32::Graphics::Gdi::HMONITOR;
    use windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST;
    use windows::Win32::Graphics::Gdi::MONITORINFO;
    use windows::Win32::Graphics::Gdi::MONITORINFOEXW;
    use windows::Win32::Graphics::Gdi::MonitorFromPoint;
    use windows::Win32::Graphics::Gdi::MonitorFromWindow;
    use windows::Win32::Graphics::Gdi::SelectObject;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::CREATE_WAITABLE_TIMER_HIGH_RESOLUTION;
    use windows::Win32::System::Threading::CancelWaitableTimer;
    use windows::Win32::System::Threading::CreateWaitableTimerExW;
    use windows::Win32::System::Threading::INFINITE;
    use windows::Win32::System::Threading::SetWaitableTimer;
    use windows::Win32::System::Threading::TIMER_ALL_ACCESS;
    use windows::Win32::UI::HiDpi::GetDpiForMonitor;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI;
    use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows::Win32::UI::Input::KeyboardAndMouse::SetCapture;
    use windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
    use windows::Win32::UI::WindowsAndMessaging::CreateWindowExW;
    use windows::Win32::UI::WindowsAndMessaging::DefWindowProcW;
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
    use windows::Win32::UI::WindowsAndMessaging::DispatchMessageW;
    use windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    use windows::Win32::UI::WindowsAndMessaging::GetMessageW;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW;
    use windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST;
    use windows::Win32::UI::WindowsAndMessaging::IDC_ARROW;
    use windows::Win32::UI::WindowsAndMessaging::KillTimer;
    use windows::Win32::UI::WindowsAndMessaging::LoadCursorW;
    use windows::Win32::UI::WindowsAndMessaging::MA_NOACTIVATE;
    use windows::Win32::UI::WindowsAndMessaging::MSG;
    use windows::Win32::UI::WindowsAndMessaging::MsgWaitForMultipleObjects;
    use windows::Win32::UI::WindowsAndMessaging::PM_REMOVE;
    use windows::Win32::UI::WindowsAndMessaging::PeekMessageW;
    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
    use windows::Win32::UI::WindowsAndMessaging::PostQuitMessage;
    use windows::Win32::UI::WindowsAndMessaging::QS_ALLINPUT;
    use windows::Win32::UI::WindowsAndMessaging::RegisterClassW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE;
    use windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE;
    use windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE;
    use windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE;
    use windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER;
    use windows::Win32::UI::WindowsAndMessaging::SWP_SHOWWINDOW;
    use windows::Win32::UI::WindowsAndMessaging::SetTimer;
    use windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW;
    use windows::Win32::UI::WindowsAndMessaging::SetWindowPos;
    use windows::Win32::UI::WindowsAndMessaging::ShowWindow;
    use windows::Win32::UI::WindowsAndMessaging::TranslateMessage;
    use windows::Win32::UI::WindowsAndMessaging::ULW_ALPHA;
    use windows::Win32::UI::WindowsAndMessaging::UpdateLayeredWindow;
    use windows::Win32::UI::WindowsAndMessaging::WM_APP;
    use windows::Win32::UI::WindowsAndMessaging::WM_CAPTURECHANGED;
    use windows::Win32::UI::WindowsAndMessaging::WM_CLOSE;
    use windows::Win32::UI::WindowsAndMessaging::WM_CREATE;
    use windows::Win32::UI::WindowsAndMessaging::WM_DESTROY;
    use windows::Win32::UI::WindowsAndMessaging::WM_DPICHANGED;
    use windows::Win32::UI::WindowsAndMessaging::WM_DWMCOLORIZATIONCOLORCHANGED;
    use windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN;
    use windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP;
    use windows::Win32::UI::WindowsAndMessaging::WM_MOUSEACTIVATE;
    use windows::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE;
    use windows::Win32::UI::WindowsAndMessaging::WM_NCCREATE;
    use windows::Win32::UI::WindowsAndMessaging::WM_QUIT;
    use windows::Win32::UI::WindowsAndMessaging::WM_SETTINGCHANGE;
    use windows::Win32::UI::WindowsAndMessaging::WM_THEMECHANGED;
    use windows::Win32::UI::WindowsAndMessaging::WM_TIMER;
    use windows::Win32::UI::WindowsAndMessaging::WNDCLASSW;
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_LAYERED;
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_NOACTIVATE;
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_TOOLWINDOW;
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST;
    use windows::Win32::UI::WindowsAndMessaging::WS_POPUP;
    use windows::core::Owned;
    use windows::core::PCWSTR;
    use windows::core::w;

    const WM_APP_SYNC_OVERLAY: u32 = WM_APP + 10;
    const BASE_DPI: u32 = 96;
    const FALLBACK_TIMER_ID: usize = 1;
    const FALLBACK_TIMER_MS: u32 = 16;
    const MAX_OVERLAY_HZ: u32 = 120;
    const DEFAULT_FRAME_INTERVAL: Duration = Duration::from_nanos(16_666_667);
    const TIMER_DUE_EPSILON: Duration = Duration::from_micros(100);

    pub(super) fn post_sync(hwnd_bits: isize) {
        let hwnd = HWND(hwnd_bits as *mut c_void);
        // SAFETY: `hwnd` is our live layered overlay window created before `start` returned.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_APP_SYNC_OVERLAY, WPARAM(0), LPARAM(0)) };
    }

    pub(super) struct Win32Overlay {
        hwnd_bits: isize,
        thread: Option<JoinHandle<()>>,
    }

    impl Win32Overlay {
        pub(super) fn start(
            shared: Arc<Mutex<SharedHotkeyState>>,
            studio: Arc<Mutex<StudioData>>,
            copy_options: Arc<TranscriptCopyOptions>,
            ctx: Context,
        ) -> Option<Self> {
            let (ready_tx, ready_rx) = sync_channel::<Result<isize, String>>(1);
            let thread = thread::Builder::new()
                .name("dictation-overlay".to_owned())
                .spawn(move || {
                    if let Err(error) =
                        run_overlay_loop(shared, studio, copy_options, ctx, &ready_tx)
                    {
                        let _ = ready_tx.send(Err(error));
                    }
                })
                .ok()?;

            match ready_rx.recv() {
                Ok(Ok(hwnd_bits)) => Some(Self {
                    hwnd_bits,
                    thread: Some(thread),
                }),
                Ok(Err(message)) => {
                    warn!("dictation overlay unavailable: {message}");
                    let _ = thread.join();
                    None
                }
                Err(_) => {
                    let _ = thread.join();
                    None
                }
            }
        }

        pub(super) const fn hwnd_bits(&self) -> isize {
            self.hwnd_bits
        }

        pub(super) fn shutdown(&mut self) {
            let hwnd = HWND(self.hwnd_bits as *mut c_void);
            // SAFETY: Posting `WM_CLOSE` destroys the overlay window and ends its message loop.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    struct DibSurface {
        mem_dc: HDC,
        bitmap: HBITMAP,
        old_obj: HGDIOBJ,
        bits: *mut u8,
        width: u32,
        height: u32,
    }

    impl DibSurface {
        fn create(width: u32, height: u32) -> Option<Self> {
            let w = i32::try_from(width).ok()?;
            let h = i32::try_from(height).ok()?;
            // SAFETY: Creates a memory DC compatible with the screen; freed on drop.
            let mem_dc = unsafe { CreateCompatibleDC(None) };
            if mem_dc.is_invalid() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).ok()?,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..BITMAPINFOHEADER::default()
                },
                ..BITMAPINFO::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            // SAFETY: Allocates a 32-bit top-down DIB owned by `Self` until drop.
            let Ok(bitmap) = (unsafe {
                CreateDIBSection(
                    Some(mem_dc),
                    &raw const info,
                    DIB_RGB_COLORS,
                    &raw mut bits,
                    None,
                    0,
                )
            }) else {
                // SAFETY: Clean up `mem_dc` on failure.
                let _ = unsafe { DeleteDC(mem_dc) };
                return None;
            };
            if bitmap.is_invalid() || bits.is_null() {
                if !bitmap.is_invalid() {
                    // SAFETY: `bitmap` was allocated by `CreateDIBSection` and is not selected into `mem_dc`.
                    let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
                }
                // SAFETY: Clean up `mem_dc` on failure.
                let _ = unsafe { DeleteDC(mem_dc) };
                return None;
            }
            // SAFETY: Selects our owned DIB into `mem_dc`; restored before deletion in `Drop`.
            let old_obj = unsafe { SelectObject(mem_dc, HGDIOBJ(bitmap.0)) };
            Some(Self {
                mem_dc,
                bitmap,
                old_obj,
                bits: bits.cast::<u8>(),
                width,
                height,
            })
        }

        fn upload_and_present(&self, hwnd: HWND, x: i32, y: i32, bgra: &[u8]) -> bool {
            let expected = (self.width as usize) * (self.height as usize) * 4;
            if bgra.len() != expected {
                return false;
            }
            // SAFETY: `self.bits` points to `width * height * 4` writable DIB bytes.
            unsafe { copy_nonoverlapping(bgra.as_ptr(), self.bits, expected) };
            let Ok(cx) = i32::try_from(self.width) else {
                return false;
            };
            let Ok(cy) = i32::try_from(self.height) else {
                return false;
            };
            let dst_pt = POINT { x, y };
            let size = SIZE { cx, cy };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: u8::try_from(AC_SRC_OVER).unwrap_or(0),
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: u8::try_from(AC_SRC_ALPHA).unwrap_or(1),
            };
            // SAFETY: Updates the layered window's position, size, and premultiplied-alpha pixels.
            if let Err(error) = unsafe {
                UpdateLayeredWindow(
                    hwnd,
                    None,
                    Some(&raw const dst_pt),
                    Some(&raw const size),
                    Some(self.mem_dc),
                    Some(&raw const src_pt),
                    COLORREF(0),
                    Some(&raw const blend),
                    ULW_ALPHA,
                )
            } {
                warn!("UpdateLayeredWindow failed: {error}");
                return false;
            }
            true
        }
    }

    impl Drop for DibSurface {
        fn drop(&mut self) {
            if !self.mem_dc.is_invalid() {
                if !self.old_obj.is_invalid() {
                    // SAFETY: Restores the previous GDI object before deleting the DIB.
                    let _ = unsafe { SelectObject(self.mem_dc, self.old_obj) };
                }
                if !self.bitmap.is_invalid() {
                    // SAFETY: Frees the DIB section created in `create`.
                    let _ = unsafe { DeleteObject(HGDIOBJ(self.bitmap.0)) };
                }
                // SAFETY: Frees the memory DC created in `create`.
                let _ = unsafe { DeleteDC(self.mem_dc) };
            }
        }
    }

    #[expect(
        clippy::struct_excessive_bools,
        reason = "OverlayWindowState tracks independent visibility, hover, drag, timer, and DPI re-entrancy flags"
    )]
    struct OverlayWindowState {
        shared: Arc<Mutex<SharedHotkeyState>>,
        studio: Arc<Mutex<StudioData>>,
        copy_options: Arc<TranscriptCopyOptions>,
        ctx: Context,
        renderer: OverlayRenderer,
        dib: Option<DibSurface>,
        visible: bool,
        seen_generation: u64,
        scale: f32,
        x: i32,
        y: i32,
        accent_color: Option<Color32>,
        system_theme_hint: Option<(u64, Theme)>,
        close_rect: PixelRect,
        appendix_rect: PixelRect,
        buttons: [PixelRect; 5],
        close_hovered: bool,
        dragging: bool,
        drag_offset_x: i32,
        drag_offset_y: i32,
        frame_interval: Duration,
        next_frame_at: Option<Instant>,
        use_fallback_timer: bool,
        in_dpi_change: bool,
    }

    impl OverlayWindowState {
        fn refresh_appearance(&mut self) {
            self.accent_color = StudioTheme::windows_accent_color();
            self.system_theme_hint = StudioTheme::windows_theme_hint(&self.ctx);
        }

        fn sync(&mut self, hwnd: HWND) {
            let (phase, generation, hotkey_label) = match self.shared.lock() {
                Ok(state) => (
                    state.overlay.phase,
                    state.overlay.open_generation,
                    state.overlay.hotkey_label.clone(),
                ),
                Err(_) => return,
            };

            if phase == OverlayPhase::Hidden {
                self.hide(hwnd);
                return;
            }

            let freshly_opened = !self.visible || generation != self.seen_generation;
            if freshly_opened {
                self.seen_generation = generation;
                let (x, y, scale, frame_interval) = compute_cursor_placement();
                self.x = x;
                self.y = y;
                self.scale = scale;
                self.frame_interval = frame_interval;
                self.refresh_appearance();
                self.close_hovered = false;
                info!(
                    x,
                    y,
                    scale,
                    frame_interval_ms = frame_interval.as_secs_f32() * 1000.0,
                    "Showing native dictation overlay"
                );
            } else {
                self.reconcile_window_dpi(hwnd);
            }

            self.render_and_present(hwnd, phase, hotkey_label);

            if !self.visible {
                self.visible = true;
                // SAFETY: Shows the layered overlay on top without activating or stealing focus.
                let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
                // SAFETY: Reasserts topmost z-order without activating.
                let _ = unsafe {
                    SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    )
                };
                if self.use_fallback_timer {
                    // SAFETY: Fallback refresh timer when waitable timer creation was unavailable.
                    let _ =
                        unsafe { SetTimer(Some(hwnd), FALLBACK_TIMER_ID, FALLBACK_TIMER_MS, None) };
                } else {
                    self.next_frame_at = Some(Instant::now() + self.frame_interval);
                }
            }
        }

        fn on_frame_tick(&mut self, hwnd: HWND, now: Instant) {
            if !self.visible {
                self.next_frame_at = None;
                return;
            }
            let prev = self.next_frame_at.unwrap_or(now);
            self.next_frame_at = Some(advance_frame_deadline(prev, now, self.frame_interval));
            self.sync(hwnd);
        }

        fn reconcile_window_dpi(&mut self, hwnd: HWND) {
            if self.in_dpi_change {
                return;
            }
            // SAFETY: Querying effective DPI on our live visible overlay window handle.
            let current_dpi = unsafe { GetDpiForWindow(hwnd) };
            if current_dpi < 72 {
                return;
            }
            let expected_scale = dpi_to_scale(current_dpi);
            if (self.scale - expected_scale).abs() < 0.001 {
                return;
            }
            let (old_w, old_h) = OverlayRenderer::surface_pixel_size(self.scale);
            let (new_w, new_h) = OverlayRenderer::surface_pixel_size(expected_scale);
            let (new_x, new_y) =
                compute_dpi_change_origin((self.x, self.y), (old_w, old_h), (new_w, new_h), None);
            self.scale = expected_scale;
            self.x = new_x;
            self.y = new_y;
            if self.dragging {
                let mut cursor = POINT::default();
                // SAFETY: Re-anchors drag offset after DPI rescale so dragging stays continuous.
                if unsafe { GetCursorPos(&raw mut cursor) }.is_ok() {
                    self.drag_offset_x = cursor.x - self.x;
                    self.drag_offset_y = cursor.y - self.y;
                }
            }
            // SAFETY: Queries the monitor currently hosting the overlay window.
            let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            self.frame_interval = monitor_frame_interval(monitor);
        }

        fn on_dpi_changed(&mut self, hwnd: HWND, new_dpi: u32, suggested: Option<RECT>) {
            if !self.visible || self.in_dpi_change {
                return;
            }
            let resolved_dpi = if new_dpi >= 72 {
                new_dpi
            } else {
                // SAFETY: Querying effective DPI on our live overlay window handle.
                let reported = unsafe { GetDpiForWindow(hwnd) };
                if reported >= 72 { reported } else { BASE_DPI }
            };
            let new_scale = dpi_to_scale(resolved_dpi);
            // SAFETY: Queries the monitor currently hosting the overlay window.
            let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            self.frame_interval = monitor_frame_interval(monitor);

            if (self.scale - new_scale).abs() < 0.001 {
                return;
            }

            let (old_w, old_h) = OverlayRenderer::surface_pixel_size(self.scale);
            let (new_w, new_h) = OverlayRenderer::surface_pixel_size(new_scale);
            let suggested_origin = suggested
                .filter(|rect| {
                    is_valid_suggested_rect(rect.left, rect.top, rect.right, rect.bottom)
                })
                .map(|rect| (rect.left, rect.top));
            let (new_x, new_y) = compute_dpi_change_origin(
                (self.x, self.y),
                (old_w, old_h),
                (new_w, new_h),
                suggested_origin,
            );

            self.in_dpi_change = true;
            self.scale = new_scale;
            self.x = new_x;
            self.y = new_y;
            if self.dragging {
                let mut cursor = POINT::default();
                // SAFETY: Re-anchors drag offset after DPI resize so mouse tracking stays glued.
                if unsafe { GetCursorPos(&raw mut cursor) }.is_ok() {
                    self.drag_offset_x = cursor.x - self.x;
                    self.drag_offset_y = cursor.y - self.y;
                }
            }
            info!(
                dpi = resolved_dpi,
                scale = self.scale,
                width = new_w,
                height = new_h,
                x = self.x,
                y = self.y,
                "Rescaled native dictation overlay for monitor DPI change"
            );

            let overlay_state = self
                .shared
                .lock()
                .ok()
                .map(|state| (state.overlay.phase, state.overlay.hotkey_label.clone()));
            if let Some((phase, hotkey_label)) = overlay_state
                && phase != OverlayPhase::Hidden
            {
                self.render_and_present(hwnd, phase, hotkey_label);
            }
            self.in_dpi_change = false;
        }

        fn hide(&mut self, hwnd: HWND) {
            if !self.visible {
                return;
            }
            self.visible = false;
            self.dragging = false;
            self.close_hovered = false;
            self.next_frame_at = None;
            if self.use_fallback_timer {
                // SAFETY: Stops the fallback timer when hidden so idle CPU usage is zero.
                let _ = unsafe { KillTimer(Some(hwnd), FALLBACK_TIMER_ID) };
            }
            // SAFETY: Hides the overlay window cleanly.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }

        fn render_and_present(&mut self, hwnd: HWND, phase: OverlayPhase, hotkey_label: String) {
            let input = self.collect_frame_input(phase, hotkey_label);
            let frame = self.renderer.render(&input, self.scale);
            self.close_rect = frame.close_rect;
            self.appendix_rect = frame.appendix_rect;
            self.buttons = frame.buttons;

            let needs_new_dib = self
                .dib
                .as_ref()
                .is_none_or(|dib| dib.width != frame.width || dib.height != frame.height);
            if needs_new_dib {
                self.dib = DibSurface::create(frame.width, frame.height);
            }
            if let Some(dib) = &self.dib
                && dib.upload_and_present(hwnd, self.x, self.y, &frame.bgra)
            {
                input.presented();
            }
        }

        fn collect_frame_input(
            &self,
            phase: OverlayPhase,
            hotkey_label: String,
        ) -> OverlayFrameInput {
            let text_mode = self.copy_options.text_mode();
            let show_timestamps = self.copy_options.show_timestamps();
            let (
                is_live,
                speech_active,
                vad_probability,
                waveform_bins,
                transcript,
                available,
                has_appendix,
            ) = match self.studio.lock() {
                Ok(data) => {
                    let mut transcript = format_transcript(
                        &data.active_document().utterances,
                        text_mode,
                        show_timestamps,
                    );
                    if let Some((_, text)) = &data.saving_text
                        && !text.is_empty()
                    {
                        if !transcript.is_empty() {
                            transcript.push('\n');
                        }
                        transcript.push_str(text);
                    }
                    // Display-only hypothesis. Closing/copying still reads finalized utterances.
                    if data.session == SessionStatus::Live
                        && !matches!(text_mode, crate::transcript::TranscriptTextMode::IpaOnly)
                    {
                        for (source, draft) in
                            ["Mic", "Playback"].into_iter().zip(&data.word_previews)
                        {
                            if !draft.is_empty() {
                                if !transcript.is_empty() {
                                    transcript.push('\n');
                                }
                                transcript.push_str(source);
                                transcript.push_str(" draft   ");
                                transcript.push_str(draft);
                            }
                        }
                    }
                    (
                        data.session == SessionStatus::Live,
                        data.speech_active,
                        data.vad_probability,
                        data.waveform_bins.iter().copied().collect(),
                        crate::composition::overlay_preview(
                            transcript,
                            data.active_document().appendix.text(),
                        ),
                        data.composer_folder.is_some() && !data.is_private(),
                        !data.active_document().appendix.is_empty(),
                    )
                }
                Err(_) => (false, false, None, Vec::new(), String::new(), false, false),
            };

            let mut controls = self
                .shared
                .lock()
                .map_or_default(|state| state.overlay.clone());
            controls.text_mode = text_mode;
            controls.appendix_available = available;
            controls.has_appendix = has_appendix;
            let is_live = controls
                .activation
                .as_ref()
                .map_or(is_live, |a| a.listening() && is_live);

            let colors = StudioTheme::for_overlay(&self.ctx, self.system_theme_hint);
            OverlayFrameInput {
                colors,
                controls,
                phase,
                hotkey_label,
                accent_color: colors.overlay_accent(self.accent_color),
                is_live,
                speech_active,
                vad_probability,
                waveform_bins,
                transcript,
                now: Instant::now(),
                close_hovered: self.close_hovered,
            }
        }

        fn on_mouse_down(&mut self, hwnd: HWND, client_x: i32, client_y: i32) {
            if self.appendix_rect.contains(client_x, client_y) {
                if let Ok(mut state) = self.shared.lock()
                    && state.overlay.phase == OverlayPhase::Listening
                    && state.overlay.open_generation == self.seen_generation
                {
                    state.overlay.request_appendix = true;
                    self.ctx.request_repaint();
                }
                return;
            }
            if self.close_rect.contains(client_x, client_y) {
                if let Ok(mut shared) = self.shared.lock() {
                    shared.overlay.close();
                }
                if let Ok(mut data) = self.studio.lock() {
                    #[cfg(feature = "dot")]
                    let _discarded = data.finish_dot_popup(false);
                    data.close_typed_document();
                }
                self.hide(hwnd);
                self.ctx.request_repaint();
                return;
            }
            if let Some(index) = self
                .buttons
                .iter()
                .position(|r| r.contains(client_x, client_y))
            {
                let handled = if index == 1 {
                    cycle_overlay_text_mode(&self.shared, &self.copy_options, self.seen_generation)
                        .is_some()
                } else if let Ok(mut s) = self.shared.lock() {
                    let o = &mut s.overlay;
                    if o.phase != OverlayPhase::Listening
                        || o.open_generation != self.seen_generation
                    {
                        false
                    } else {
                        match index {
                            0 => {
                                o.delivery.paste_on_close = !o.delivery.paste_on_close;
                                o.delivery_changed = true;
                                true
                            }
                            #[cfg(feature = "dot")]
                            2 if o.dot_ready || o.dot_armed => {
                                o.arm_request = Some(!o.dot_armed);
                                true
                            }
                            #[cfg(feature = "dot")]
                            3 if o.dot_ready || o.dot_armed => {
                                o.delivery.continuous = false;
                                o.delivery_changed = true;
                                true
                            }
                            #[cfg(feature = "dot")]
                            4 if o.dot_ready || o.dot_armed => {
                                o.delivery.continuous = true;
                                o.delivery_changed = true;
                                true
                            }
                            _ => false,
                        }
                    }
                } else {
                    false
                };
                if handled {
                    self.sync(hwnd);
                    self.ctx.request_repaint();
                }
                return;
            }
            let mut cursor = POINT::default();
            // SAFETY: Queries current cursor position for smooth dragging.
            if unsafe { GetCursorPos(&raw mut cursor) }.is_ok() {
                self.dragging = true;
                self.drag_offset_x = cursor.x - self.x;
                self.drag_offset_y = cursor.y - self.y;
                // SAFETY: Captures mouse drag until button release.
                let _ = unsafe { SetCapture(hwnd) };
            }
        }

        fn on_mouse_move(&mut self, client_x: i32, client_y: i32) -> Option<(i32, i32)> {
            if self.dragging {
                let mut cursor = POINT::default();
                // SAFETY: Queries current cursor position while dragging.
                if unsafe { GetCursorPos(&raw mut cursor) }.is_ok() {
                    self.x = cursor.x - self.drag_offset_x;
                    self.y = cursor.y - self.drag_offset_y;
                    return Some((self.x, self.y));
                }
                return None;
            }
            self.close_hovered = self.close_rect.contains(client_x, client_y);
            None
        }

        fn on_mouse_up(&mut self) {
            if self.dragging {
                self.dragging = false;
                // SAFETY: Releases mouse capture acquired in `on_mouse_down`.
                let _ = unsafe { ReleaseCapture() };
            }
        }
    }

    fn dpi_to_scale(dpi: u32) -> f32 {
        if dpi >= 72 {
            #[expect(
                clippy::cast_precision_loss,
                reason = "Windows DPI values fit exactly in f32"
            )]
            let scale = (dpi as f32 / BASE_DPI as f32).clamp(0.75, 4.0);
            scale
        } else {
            1.0
        }
    }

    fn dpi_from_wparam(wparam: WPARAM) -> u32 {
        u32::try_from(wparam.0 & 0xFFFF).unwrap_or(BASE_DPI)
    }

    fn compute_dpi_change_origin(
        old_origin: (i32, i32),
        old_size: (u32, u32),
        new_size: (u32, u32),
        suggested_origin: Option<(i32, i32)>,
    ) -> (i32, i32) {
        if let Some(origin) = suggested_origin {
            return origin;
        }
        let dx = (old_size.0.cast_signed() - new_size.0.cast_signed()) / 2;
        let dy = (old_size.1.cast_signed() - new_size.1.cast_signed()) / 2;
        (old_origin.0 + dx, old_origin.1 + dy)
    }

    /// Derive a monitor-synced overlay frame interval capped at 120 Hz using an
    /// exact integer divisor of high-refresh displays (e.g. 144 Hz -> 72 Hz,
    /// 240 Hz -> 120 Hz) to eliminate 16 ms vsync beat judder.
    fn overlay_frame_interval(monitor_hz: u32) -> Duration {
        if monitor_hz < 30 {
            return DEFAULT_FRAME_INTERVAL;
        }
        if monitor_hz == 59 {
            // Windows reports 59 for 59.94 Hz (60000 / 1001) displays.
            return Duration::from_nanos(16_683_333);
        }
        let clamped_hz = monitor_hz.min(1_000);
        let divisor = clamped_hz.div_ceil(MAX_OVERLAY_HZ);
        let nanos = (1_000_000_000_u64 * u64::from(divisor)) / u64::from(clamped_hz);
        Duration::from_nanos(nanos)
    }

    /// Advance the next frame deadline without cumulative drift while resyncing
    /// cleanly after a stall instead of bursting catch-up frames.
    fn advance_frame_deadline(prev_deadline: Instant, now: Instant, interval: Duration) -> Instant {
        let next = prev_deadline + interval;
        if next > now { next } else { now + interval }
    }

    fn monitor_frame_interval(monitor: HMONITOR) -> Duration {
        let mut info = MONITORINFOEXW {
            monitorInfo: MONITORINFO {
                cbSize: u32::try_from(size_of::<MONITORINFOEXW>()).unwrap_or(0),
                ..MONITORINFO::default()
            },
            szDevice: [0; 32],
        };
        // SAFETY: `info.monitorInfo.cbSize` is initialized to `size_of::<MONITORINFOEXW>()`.
        let got_info =
            unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()) }.as_bool();
        if !got_info {
            return DEFAULT_FRAME_INTERVAL;
        }
        let mut devmode = DEVMODEW {
            dmSize: u16::try_from(size_of::<DEVMODEW>()).unwrap_or(0),
            ..DEVMODEW::default()
        };
        // SAFETY: `szDevice` is NUL-terminated by `GetMonitorInfoW` and `devmode.dmSize` is set.
        let got_mode = unsafe {
            EnumDisplaySettingsW(
                PCWSTR(info.szDevice.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &raw mut devmode,
            )
        }
        .as_bool();
        if got_mode {
            overlay_frame_interval(devmode.dmDisplayFrequency)
        } else {
            DEFAULT_FRAME_INTERVAL
        }
    }

    fn create_frame_timer() -> Option<Owned<HANDLE>> {
        // SAFETY: Creates an unnamed high-resolution synchronization waitable timer.
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .or_else(|_| {
            // SAFETY: Falls back to a standard waitable timer on older Windows builds.
            unsafe { CreateWaitableTimerExW(None, None, 0, TIMER_ALL_ACCESS.0) }
        })
        .ok()?;
        // SAFETY: `handle` is a newly created valid kernel timer owned exclusively here.
        Some(unsafe { Owned::new(handle) })
    }

    fn arm_waitable_timer(timer: HANDLE, delay: Duration) {
        let ticks_100ns = i64::try_from((delay.as_nanos() / 100).max(1)).unwrap_or(i64::MAX);
        let due_time = -ticks_100ns;
        // SAFETY: `timer` is a live waitable timer handle and `due_time` is a valid stack pointer.
        let _ = unsafe { SetWaitableTimer(timer, &raw const due_time, 0, None, None, false) };
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "screen coordinates and DPI scales fit comfortably in f32/i32"
    )]
    fn compute_cursor_placement() -> (i32, i32, f32, Duration) {
        let mut cursor = POINT::default();
        // SAFETY: `cursor` is a valid writable stack `POINT`.
        let got_cursor = unsafe { GetCursorPos(&raw mut cursor) }.is_ok();
        if !got_cursor {
            return (100, 100, 1.0, DEFAULT_FRAME_INTERVAL);
        }

        // SAFETY: Finds the monitor containing or nearest to the mouse cursor.
        let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
        let frame_interval = monitor_frame_interval(monitor);
        let mut dpi_x = BASE_DPI;
        let mut dpi_y = BASE_DPI;
        // SAFETY: Queries the effective DPI of the monitor under the cursor.
        let scale = if unsafe {
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y)
        }
        .is_ok()
        {
            dpi_to_scale(dpi_x)
        } else {
            1.0
        };

        let (surface_width, surface_height) = OverlayRenderer::surface_pixel_size(scale);
        let surf_w = surface_width.cast_signed();
        let surf_h = surface_height.cast_signed();
        let shadow_px = (SHADOW_MARGIN_LOGICAL * scale).round() as i32;
        let gap_px = (18.0 * scale).round() as i32;

        // Place slightly below and horizontally centered on the cursor.
        let mut x = cursor.x - surf_w / 2;
        let mut y = cursor.y + gap_px - shadow_px;

        let mut info = MONITORINFO {
            cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(0),
            ..MONITORINFO::default()
        };
        // SAFETY: `info.cbSize` is initialized and `info` is writable.
        if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
            let work = info.rcWork;
            let edge_pad = (6.0 * scale).round() as i32;
            let min_x = work.left + edge_pad - shadow_px;
            let max_x = (work.right - surf_w - edge_pad + shadow_px).max(min_x);
            let min_y = work.top + edge_pad - shadow_px;
            let max_y = (work.bottom - surf_h - edge_pad + shadow_px).max(min_y);

            if y > max_y {
                // Flip above cursor if below would collide with the taskbar/bottom edge.
                y = cursor.y - surf_h - gap_px + shadow_px;
            }
            x = x.clamp(min_x, max_x);
            y = y.clamp(min_y, max_y);
        }

        (x, y, scale, frame_interval)
    }

    fn run_overlay_loop(
        shared: Arc<Mutex<SharedHotkeyState>>,
        studio: Arc<Mutex<StudioData>>,
        copy_options: Arc<TranscriptCopyOptions>,
        ctx: Context,
        ready_tx: &SyncSender<Result<isize, String>>,
    ) -> Result<(), String> {
        let frame_timer = create_frame_timer();
        // SAFETY: Querying the current module handle has no preconditions.
        let module = unsafe { GetModuleHandleW(None) }.map_err(|error| error.to_string())?;
        // SAFETY: Loading the standard system arrow cursor.
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let class_name = w!("teamy_transcriber_dictation_overlay");
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(overlay_wndproc),
            hInstance: HINSTANCE(module.0),
            hCursor: cursor,
            lpszClassName: class_name,
            ..WNDCLASSW::default()
        };
        // SAFETY: Registers our overlay window class with valid static name and WNDPROC.
        let _atom = unsafe { RegisterClassW(&raw const wnd_class) };

        let state = Box::new(RefCell::new(OverlayWindowState {
            shared,
            studio,
            copy_options,
            ctx,
            renderer: OverlayRenderer::new(),
            dib: None,
            visible: false,
            seen_generation: 0,
            scale: 1.0,
            x: 100,
            y: 100,
            accent_color: None,
            system_theme_hint: None,
            close_rect: PixelRect::default(),
            appendix_rect: PixelRect::default(),
            buttons: [PixelRect::default(); 5],
            close_hovered: false,
            dragging: false,
            drag_offset_x: 0,
            drag_offset_y: 0,
            frame_interval: DEFAULT_FRAME_INTERVAL,
            next_frame_at: None,
            use_fallback_timer: frame_timer.is_none(),
            in_dpi_change: false,
        }));
        let state_ptr = Box::into_raw(state);

        let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        // SAFETY: Creates a borderless, layered, topmost, non-activating popup window.
        let hwnd = match unsafe {
            CreateWindowExW(
                ex_style,
                class_name,
                w!("Teamy Transcriber Dictation Overlay"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(HINSTANCE(module.0)),
                Some(state_ptr.cast::<c_void>()),
            )
        } {
            Ok(hwnd) => hwnd,
            Err(error) => {
                // SAFETY: `CreateWindowExW` failed before `WM_NCCREATE` took ownership.
                drop(unsafe { Box::from_raw(state_ptr) });
                return Err(error.to_string());
            }
        };

        let _ = ready_tx.send(Ok(hwnd.0 as isize));
        pump_overlay_messages(hwnd, frame_timer.as_ref());
        Ok(())
    }

    fn pump_overlay_messages(hwnd: HWND, frame_timer: Option<&Owned<HANDLE>>) {
        let mut msg = MSG::default();
        loop {
            let mut quit = false;
            loop {
                // SAFETY: Drains pending Win32 messages without blocking the frame timer.
                let has_msg =
                    unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool();
                if !has_msg {
                    break;
                }
                if msg.message == WM_QUIT {
                    quit = true;
                    break;
                }
                // SAFETY: Translates messages for the overlay window.
                let _ = unsafe { TranslateMessage(&raw const msg) };
                // SAFETY: Dispatches messages to `overlay_wndproc`.
                let _ = unsafe { DispatchMessageW(&raw const msg) };
            }
            if quit {
                break;
            }

            let next_deadline = with_state(hwnd, |state| state.next_frame_at).flatten();
            if let Some(deadline) = next_deadline {
                let now = Instant::now();
                let remaining = deadline.saturating_duration_since(now);
                if remaining <= TIMER_DUE_EPSILON {
                    let _ = with_state(hwnd, |state| state.on_frame_tick(hwnd, now));
                    continue;
                }
                if let Some(timer) = frame_timer {
                    arm_waitable_timer(**timer, remaining);
                    let handles = [**timer];
                    // SAFETY: Sleeps until the high-resolution frame timer or any Win32 message arrives.
                    let _ = unsafe {
                        MsgWaitForMultipleObjects(Some(&handles), false, INFINITE, QS_ALLINPUT)
                    };
                    continue;
                }
            } else if let Some(timer) = frame_timer {
                // SAFETY: Cancels the frame timer while hidden so idle CPU usage stays zero.
                let _ = unsafe { CancelWaitableTimer(**timer) };
            }

            // SAFETY: Blocks cleanly with zero CPU usage while hidden or using fallback `WM_TIMER`.
            let status = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
            if status.0 <= 0 {
                break;
            }
            // SAFETY: Translates messages for the overlay window.
            let _ = unsafe { TranslateMessage(&raw const msg) };
            // SAFETY: Dispatches messages to `overlay_wndproc`.
            let _ = unsafe { DispatchMessageW(&raw const msg) };
        }
    }

    fn with_state<R>(hwnd: HWND, f: impl FnOnce(&mut OverlayWindowState) -> R) -> Option<R> {
        // SAFETY: Reads our `RefCell<OverlayWindowState>` pointer from `GWLP_USERDATA`.
        let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if pointer == 0 {
            return None;
        }
        // SAFETY: `pointer` is a live `Box<RefCell<OverlayWindowState>>` owned until `WM_DESTROY`.
        let cell = unsafe { &*(pointer as *const RefCell<OverlayWindowState>) };
        let mut state = cell.try_borrow_mut().ok()?;
        Some(f(&mut state))
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "Win32 lParam mouse coordinates are packed signed 16-bit integers"
    )]
    const fn unpack_lparam_coords(lparam: LPARAM) -> (i32, i32) {
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        (x, y)
    }

    unsafe extern "system" fn overlay_wndproc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_NCCREATE => {
                // SAFETY: `lparam` points to `CREATESTRUCTW` during `WM_NCCREATE`.
                let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
                // SAFETY: Stores our boxed state pointer in `GWLP_USERDATA`.
                let _ = unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize)
                };
                LRESULT(1)
            }
            WM_CREATE => LRESULT(0),
            WM_MOUSEACTIVATE => {
                let code = isize::try_from(MA_NOACTIVATE).unwrap_or(3);
                LRESULT(code)
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_DWMCOLORIZATIONCOLORCHANGED => {
                // A visible popup paints on its own timer. Hidden popups refresh
                // on open, without activating the root or starting a session.
                let _ = with_state(hwnd, |state| {
                    if state.visible {
                        state.refresh_appearance();
                    }
                });
                // SAFETY: Preserve the default handling of the original broadcast.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_APP_SYNC_OVERLAY | WM_TIMER => {
                let _ = with_state(hwnd, |state| state.sync(hwnd));
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let new_dpi = dpi_from_wparam(wparam);
                let suggested = if lparam.0 == 0 {
                    None
                } else {
                    let rect_ptr = lparam.0 as *const RECT;
                    // SAFETY: Windows guarantees `lparam` in `WM_DPICHANGED` points to a valid `RECT`.
                    Some(unsafe { *rect_ptr })
                };
                let _ = with_state(hwnd, |state| state.on_dpi_changed(hwnd, new_dpi, suggested));
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = unpack_lparam_coords(lparam);
                let _ = with_state(hwnd, |state| state.on_mouse_down(hwnd, x, y));
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = unpack_lparam_coords(lparam);
                // Release the `RefCell` borrow before `SetWindowPos` because crossing a
                // monitor boundary dispatches `WM_DPICHANGED` synchronously on this thread.
                let move_target = with_state(hwnd, |state| state.on_mouse_move(x, y)).flatten();
                if let Some((new_x, new_y)) = move_target {
                    // SAFETY: Moves the topmost overlay without activating or changing size.
                    let _ = unsafe {
                        SetWindowPos(
                            hwnd,
                            None,
                            new_x,
                            new_y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                    };
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let _ = with_state(hwnd, OverlayWindowState::on_mouse_up);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                let _ = with_state(hwnd, |state| state.dragging = false);
                LRESULT(0)
            }
            WM_CLOSE => {
                // SAFETY: Destroying the overlay triggers `WM_DESTROY`.
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                // SAFETY: Stops any fallback timer before tearing down state.
                let _ = unsafe { KillTimer(Some(hwnd), FALLBACK_TIMER_ID) };
                // SAFETY: Clears `GWLP_USERDATA` and returns the owned state pointer.
                let pointer = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
                if pointer != 0 {
                    // SAFETY: Drops `Box<RefCell<OverlayWindowState>>` (including `DibSurface` GDI objects).
                    drop(unsafe { Box::from_raw(pointer as *mut RefCell<OverlayWindowState>) });
                }
                // SAFETY: Exits the overlay message loop cleanly.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => {
                // SAFETY: Delegates unhandled messages to the default window procedure.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn overlay_frame_interval_matches_monitor_refresh_or_clean_integer_divisor() {
            assert_eq!(overlay_frame_interval(0), DEFAULT_FRAME_INTERVAL);
            assert_eq!(overlay_frame_interval(1), DEFAULT_FRAME_INTERVAL);
            assert_eq!(overlay_frame_interval(59), Duration::from_nanos(16_683_333));
            assert_eq!(overlay_frame_interval(60), Duration::from_nanos(16_666_666));
            assert_eq!(overlay_frame_interval(120), Duration::from_nanos(8_333_333));
            // 144 Hz -> 72 Hz (exact 1:2 divisor), 240 Hz -> 120 Hz (exact 1:2 divisor).
            assert_eq!(
                overlay_frame_interval(144),
                Duration::from_nanos(13_888_888)
            );
            assert_eq!(overlay_frame_interval(240), Duration::from_nanos(8_333_333));
            assert_eq!(overlay_frame_interval(360), Duration::from_nanos(8_333_333));
        }

        #[test]
        fn advance_frame_deadline_avoids_drift_and_resyncs_after_stalls() {
            let t0 = Instant::now();
            let interval = Duration::from_micros(16_667);
            // Normal frame finishing 1 ms after deadline keeps exact deadline + interval cadence.
            let next = advance_frame_deadline(t0, t0 + Duration::from_millis(1), interval);
            assert_eq!(next, t0 + interval);
            // After a 50 ms stall, resync cleanly to now + interval without bursting.
            let stalled_now = t0 + Duration::from_millis(50);
            let resynced = advance_frame_deadline(t0, stalled_now, interval);
            assert_eq!(resynced, stalled_now + interval);
        }

        #[test]
        fn dpi_scale_and_surface_size_rescale_cleanly_across_monitor_dpis() {
            assert!((dpi_to_scale(96) - 1.0).abs() < f32::EPSILON);
            assert!((dpi_to_scale(120) - 1.25).abs() < f32::EPSILON);
            assert!((dpi_to_scale(144) - 1.5).abs() < f32::EPSILON);
            assert!((dpi_to_scale(192) - 2.0).abs() < f32::EPSILON);
            assert!((dpi_to_scale(0) - 1.0).abs() < f32::EPSILON);

            let (w1, h1) = OverlayRenderer::surface_pixel_size(dpi_to_scale(96));
            let (w15, h15) = OverlayRenderer::surface_pixel_size(dpi_to_scale(144));
            let (w2, h2) = OverlayRenderer::surface_pixel_size(dpi_to_scale(192));
            assert_eq!(w2, w1 * 2);
            assert_eq!(h2, h1 * 2);
            assert!(w15 > w1 && w15 < w2);
            assert!(h15 > h1 && h15 < h2);

            // Uses Windows suggested origin when available.
            assert_eq!(
                compute_dpi_change_origin((100, 200), (w1, h1), (w15, h15), Some((1_920, 120))),
                (1_920, 120)
            );
            // Falls back to preserving window center when no suggested rect is given.
            let fallback = compute_dpi_change_origin((100, 200), (w1, h1), (w2, h2), None);
            assert_eq!(
                fallback.0 + w2.cast_signed() / 2,
                100 + w1.cast_signed() / 2
            );
            assert_eq!(
                fallback.1 + h2.cast_signed() / 2,
                200 + h1.cast_signed() / 2
            );
        }
    }
}
