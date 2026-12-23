//! Native Windows `UpdateLayeredWindow` floating dictation overlay.
//!
//! Runs on its own lightweight Win32 window thread completely independent of `eframe`,
//! so it renders true per-pixel alpha translucency with anti-aliased rounded corners
//! and drop shadow, never steals keyboard focus (`WS_EX_NOACTIVATE`), never appears in
//! the taskbar (`WS_EX_TOOLWINDOW`), and works identically even when the main app is
//! minimized to the system tray.

mod canvas;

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
    use crate::ui_egui::hotkeys::toggle_overlay_ipa;
    use crate::ui_egui::session::StudioData;
    use crate::ui_egui::theme::StudioTheme;
    use crate::ui_egui::views::live::format_transcript;
    use eframe::egui::Color32;
    use eframe::egui::Context;
    use std::ffi::c_void;
    use std::ptr::copy_nonoverlapping;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::mpsc::SyncSender;
    use std::sync::mpsc::sync_channel;
    use std::thread;
    use std::thread::JoinHandle;
    use std::time::Instant;
    use tracing::info;
    use tracing::warn;
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::Foundation::POINT;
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
    use windows::Win32::Graphics::Gdi::DIB_RGB_COLORS;
    use windows::Win32::Graphics::Gdi::DeleteDC;
    use windows::Win32::Graphics::Gdi::DeleteObject;
    use windows::Win32::Graphics::Gdi::GetMonitorInfoW;
    use windows::Win32::Graphics::Gdi::HBITMAP;
    use windows::Win32::Graphics::Gdi::HDC;
    use windows::Win32::Graphics::Gdi::HGDIOBJ;
    use windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST;
    use windows::Win32::Graphics::Gdi::MONITORINFO;
    use windows::Win32::Graphics::Gdi::MonitorFromPoint;
    use windows::Win32::Graphics::Gdi::SelectObject;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::GetDpiForMonitor;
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
    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
    use windows::Win32::UI::WindowsAndMessaging::PostQuitMessage;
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
    use windows::Win32::UI::WindowsAndMessaging::WM_CLOSE;
    use windows::Win32::UI::WindowsAndMessaging::WM_CREATE;
    use windows::Win32::UI::WindowsAndMessaging::WM_DESTROY;
    use windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN;
    use windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP;
    use windows::Win32::UI::WindowsAndMessaging::WM_MOUSEACTIVATE;
    use windows::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE;
    use windows::Win32::UI::WindowsAndMessaging::WM_NCCREATE;
    use windows::Win32::UI::WindowsAndMessaging::WM_TIMER;
    use windows::Win32::UI::WindowsAndMessaging::WNDCLASSW;
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_LAYERED;
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_NOACTIVATE;
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_TOOLWINDOW;
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST;
    use windows::Win32::UI::WindowsAndMessaging::WS_POPUP;
    use windows::core::w;

    const WM_APP_SYNC_OVERLAY: u32 = WM_APP + 10;
    const FRAME_TIMER_ID: usize = 1;
    const FRAME_INTERVAL_MS: u32 = 16;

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

        fn upload_and_present(&self, hwnd: HWND, x: i32, y: i32, bgra: &[u8]) {
            let expected = (self.width as usize) * (self.height as usize) * 4;
            if bgra.len() != expected {
                return;
            }
            // SAFETY: `self.bits` points to `width * height * 4` writable DIB bytes.
            unsafe { copy_nonoverlapping(bgra.as_ptr(), self.bits, expected) };
            let Ok(cx) = i32::try_from(self.width) else {
                return;
            };
            let Ok(cy) = i32::try_from(self.height) else {
                return;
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
            }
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
        accent_color: Color32,
        close_rect: PixelRect,
        buttons: [PixelRect; 5],
        close_hovered: bool,
        dragging: bool,
        drag_offset_x: i32,
        drag_offset_y: i32,
    }

    impl OverlayWindowState {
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
                let (x, y, scale) = compute_cursor_placement();
                self.x = x;
                self.y = y;
                self.scale = scale;
                self.accent_color =
                    StudioTheme::windows_accent_color().unwrap_or(StudioTheme::ACCENT);
                self.close_hovered = false;
                info!(x, y, scale, "Showing native dictation overlay");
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
                // SAFETY: Starts 60fps refresh timer while the overlay is visible.
                let _ = unsafe { SetTimer(Some(hwnd), FRAME_TIMER_ID, FRAME_INTERVAL_MS, None) };
            }
        }

        fn hide(&mut self, hwnd: HWND) {
            if !self.visible {
                return;
            }
            self.visible = false;
            self.dragging = false;
            self.close_hovered = false;
            // SAFETY: Stops the frame timer when hidden so idle CPU usage is zero.
            let _ = unsafe { KillTimer(Some(hwnd), FRAME_TIMER_ID) };
            // SAFETY: Hides the overlay window cleanly.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }

        fn render_and_present(&mut self, hwnd: HWND, phase: OverlayPhase, hotkey_label: String) {
            let input = self.collect_frame_input(phase, hotkey_label);
            let frame = self.renderer.render(&input, self.scale);
            self.close_rect = frame.close_rect;
            self.buttons = frame.buttons;

            let needs_new_dib = self
                .dib
                .as_ref()
                .is_none_or(|dib| dib.width != frame.width || dib.height != frame.height);
            if needs_new_dib {
                self.dib = DibSurface::create(frame.width, frame.height);
            }
            if let Some(dib) = &self.dib {
                dib.upload_and_present(hwnd, self.x, self.y, &frame.bgra);
            }
        }

        fn collect_frame_input(
            &self,
            phase: OverlayPhase,
            hotkey_label: String,
        ) -> OverlayFrameInput {
            let show_phonemes = self.copy_options.show_phonemes();
            let show_timestamps = self.copy_options.show_timestamps();
            let (speech_active, vad_probability, waveform_bins, transcript) =
                match self.studio.lock() {
                    Ok(data) => {
                        let transcript = format_transcript(
                            &data.active_document().utterances,
                            show_phonemes,
                            show_timestamps,
                        );
                        (
                            data.speech_active,
                            data.vad_probability,
                            data.waveform_bins.iter().copied().collect(),
                            transcript,
                        )
                    }
                    Err(_) => (false, None, Vec::new(), String::new()),
                };

            let mut controls = self
                .shared
                .lock()
                .map_or_default(|state| state.overlay.clone());
            controls.show_phonemes = show_phonemes;

            OverlayFrameInput {
                controls,
                phase,
                hotkey_label,
                accent_color: self.accent_color,
                speech_active,
                vad_probability,
                waveform_bins,
                transcript,
                now: Instant::now(),
                close_hovered: self.close_hovered,
            }
        }

        fn on_mouse_down(&mut self, hwnd: HWND, client_x: i32, client_y: i32) {
            if self.close_rect.contains(client_x, client_y) {
                if let Ok(mut shared) = self.shared.lock() {
                    shared.overlay.phase = OverlayPhase::Hidden;
                }
                if let Ok(mut data) = self.studio.lock() {
                    let _discarded = data.finish_dot_popup(false);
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
                    toggle_overlay_ipa(&self.shared, &self.copy_options, self.seen_generation)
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
                            2 if o.dot_ready || o.dot_armed => {
                                o.arm_request = Some(!o.dot_armed);
                                true
                            }
                            3 if o.dot_ready || o.dot_armed => {
                                o.delivery.continuous = false;
                                o.delivery_changed = true;
                                true
                            }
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

        fn on_mouse_move(&mut self, hwnd: HWND, client_x: i32, client_y: i32) {
            if self.dragging {
                let mut cursor = POINT::default();
                // SAFETY: Queries current cursor position while dragging.
                if unsafe { GetCursorPos(&raw mut cursor) }.is_ok() {
                    self.x = cursor.x - self.drag_offset_x;
                    self.y = cursor.y - self.drag_offset_y;
                    // SAFETY: Moves the topmost overlay without activating or changing size.
                    let _ = unsafe {
                        SetWindowPos(
                            hwnd,
                            None,
                            self.x,
                            self.y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                    };
                }
                return;
            }
            self.close_hovered = self.close_rect.contains(client_x, client_y);
        }

        fn on_mouse_up(&mut self) {
            if self.dragging {
                self.dragging = false;
                // SAFETY: Releases mouse capture acquired in `on_mouse_down`.
                let _ = unsafe { ReleaseCapture() };
            }
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "screen coordinates and DPI scales fit comfortably in f32/i32"
    )]
    fn compute_cursor_placement() -> (i32, i32, f32) {
        let mut cursor = POINT::default();
        // SAFETY: `cursor` is a valid writable stack `POINT`.
        let got_cursor = unsafe { GetCursorPos(&raw mut cursor) }.is_ok();
        if !got_cursor {
            return (100, 100, 1.0);
        }

        // SAFETY: Finds the monitor containing or nearest to the mouse cursor.
        let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
        let mut dpi_x = 96_u32;
        let mut dpi_y = 96_u32;
        // SAFETY: Queries the effective DPI of the monitor under the cursor.
        let scale = if unsafe {
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y)
        }
        .is_ok()
            && dpi_x >= 72
        {
            (dpi_x as f32 / 96.0).clamp(0.75, 4.0)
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

        (x, y, scale)
    }

    fn run_overlay_loop(
        shared: Arc<Mutex<SharedHotkeyState>>,
        studio: Arc<Mutex<StudioData>>,
        copy_options: Arc<TranscriptCopyOptions>,
        ctx: Context,
        ready_tx: &SyncSender<Result<isize, String>>,
    ) -> Result<(), String> {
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

        let state = Box::new(OverlayWindowState {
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
            accent_color: StudioTheme::windows_accent_color().unwrap_or(StudioTheme::ACCENT),
            close_rect: PixelRect::default(),
            buttons: [PixelRect::default(); 5],
            close_hovered: false,
            dragging: false,
            drag_offset_x: 0,
            drag_offset_y: 0,
        });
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

        let mut msg = MSG::default();
        loop {
            // SAFETY: Standard Win32 message loop for the overlay window.
            let status = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
            if status.0 <= 0 {
                break;
            }
            // SAFETY: Translates messages for the overlay window.
            let _ = unsafe { TranslateMessage(&raw const msg) };
            // SAFETY: Dispatches messages to `overlay_wndproc`.
            let _ = unsafe { DispatchMessageW(&raw const msg) };
        }
        Ok(())
    }

    fn with_state(hwnd: HWND, f: impl FnOnce(&mut OverlayWindowState)) {
        // SAFETY: Reads our `OverlayWindowState` pointer from `GWLP_USERDATA`.
        let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if pointer == 0 {
            return;
        }
        // SAFETY: `pointer` is a live `Box<OverlayWindowState>` owned until `WM_DESTROY`.
        let state = unsafe { &mut *(pointer as *mut OverlayWindowState) };
        f(state);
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
            WM_APP_SYNC_OVERLAY | WM_TIMER => {
                with_state(hwnd, |state| state.sync(hwnd));
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = unpack_lparam_coords(lparam);
                with_state(hwnd, |state| state.on_mouse_down(hwnd, x, y));
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = unpack_lparam_coords(lparam);
                with_state(hwnd, |state| state.on_mouse_move(hwnd, x, y));
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                with_state(hwnd, OverlayWindowState::on_mouse_up);
                LRESULT(0)
            }
            WM_CLOSE => {
                // SAFETY: Destroying the overlay triggers `WM_DESTROY`.
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                // SAFETY: Stops the frame timer before tearing down state.
                let _ = unsafe { KillTimer(Some(hwnd), FRAME_TIMER_ID) };
                // SAFETY: Clears `GWLP_USERDATA` and returns the owned state pointer.
                let pointer = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
                if pointer != 0 {
                    // SAFETY: Drops `Box<OverlayWindowState>` (including `DibSurface` GDI objects).
                    drop(unsafe { Box::from_raw(pointer as *mut OverlayWindowState) });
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
}
