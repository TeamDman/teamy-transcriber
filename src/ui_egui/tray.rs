//! System tray icon and menu for minimize-to-tray support in the `egui` desktop app.

use eframe::egui::Context;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;

/// User command originating from the system tray icon or its context menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayCommand {
    ShowWindow,
    OpenTranscriptFolder,
    Exit,
}

/// Owns the background Windows system tray icon thread and command channel.
pub struct StudioTray {
    receiver: Receiver<TrayCommand>,
    #[cfg(windows)]
    inner: Option<platform::Win32Tray>,
}

impl std::fmt::Debug for StudioTray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StudioTray").finish_non_exhaustive()
    }
}

impl StudioTray {
    /// Start the system tray icon, wired to wake `ctx` and restore `main_hwnd_bits` on click.
    #[must_use]
    pub fn start(ctx: Context, main_hwnd_bits: Option<isize>) -> Self {
        let (sender, receiver) = mpsc::channel();
        #[cfg(windows)]
        let inner = platform::Win32Tray::start(sender, ctx, main_hwnd_bits);
        #[cfg(not(windows))]
        let _ = (sender, ctx, main_hwnd_bits);
        Self {
            receiver,
            #[cfg(windows)]
            inner,
        }
    }

    #[cfg(windows)]
    pub(crate) fn available(&self) -> bool {
        self.inner.as_ref().is_some_and(platform::Win32Tray::alive)
    }

    /// Whether toggling the live Windows log console is available.
    #[must_use]
    pub fn supports_log_console(&self) -> bool {
        #[cfg(windows)]
        {
            self.available()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Toggle the live Windows log console window asynchronously via the tray thread.
    pub fn toggle_log_console(&self) {
        #[cfg(windows)]
        if let Some(inner) = &self.inner {
            inner.toggle_log_console();
        }
    }

    /// Drain pending tray commands without blocking.
    #[must_use]
    pub fn poll(&self) -> Vec<TrayCommand> {
        let mut commands = Vec::new();
        while let Ok(command) = self.receiver.try_recv() {
            commands.push(command);
        }
        commands
    }

    /// Remove the tray icon and join the background thread cleanly.
    pub fn shutdown(&mut self) {
        #[cfg(windows)]
        if let Some(mut inner) = self.inner.take() {
            inner.shutdown();
        }
    }
}

impl Drop for StudioTray {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
mod platform {
    use super::TrayCommand;
    use crate::console_log_buffer::CONSOLE_LOG_BUFFER;
    use crate::console_log_buffer::ConsoleLogBuffer;
    use crate::tray_console::ConsoleMode;
    use crate::tray_console::{self};
    use crate::ui_egui::win32_window;
    use eframe::egui::Context;
    use std::ffi::c_void;
    use std::sync::mpsc::Sender;
    use std::sync::mpsc::SyncSender;
    use std::sync::mpsc::sync_channel;
    use std::thread;
    use std::thread::JoinHandle;
    use tracing::warn;
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::NIF_ICON;
    use windows::Win32::UI::Shell::NIF_MESSAGE;
    use windows::Win32::UI::Shell::NIF_TIP;
    use windows::Win32::UI::Shell::NIM_ADD;
    use windows::Win32::UI::Shell::NIM_DELETE;
    use windows::Win32::UI::Shell::NOTIFYICONDATAW;
    use windows::Win32::UI::Shell::Shell_NotifyIconW;
    use windows::Win32::UI::WindowsAndMessaging::AppendMenuW;
    use windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
    use windows::Win32::UI::WindowsAndMessaging::CreatePopupMenu;
    use windows::Win32::UI::WindowsAndMessaging::CreateWindowExW;
    use windows::Win32::UI::WindowsAndMessaging::DefWindowProcW;
    use windows::Win32::UI::WindowsAndMessaging::DestroyMenu;
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
    use windows::Win32::UI::WindowsAndMessaging::DispatchMessageW;
    use windows::Win32::UI::WindowsAndMessaging::EnableMenuItem;
    use windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    use windows::Win32::UI::WindowsAndMessaging::GetMessageW;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW;
    use windows::Win32::UI::WindowsAndMessaging::HICON;
    use windows::Win32::UI::WindowsAndMessaging::IMAGE_ICON;
    use windows::Win32::UI::WindowsAndMessaging::LR_DEFAULTSIZE;
    use windows::Win32::UI::WindowsAndMessaging::LR_SHARED;
    use windows::Win32::UI::WindowsAndMessaging::LoadImageW;
    use windows::Win32::UI::WindowsAndMessaging::MF_BYCOMMAND;
    use windows::Win32::UI::WindowsAndMessaging::MF_GRAYED;
    use windows::Win32::UI::WindowsAndMessaging::MF_SEPARATOR;
    use windows::Win32::UI::WindowsAndMessaging::MF_STRING;
    use windows::Win32::UI::WindowsAndMessaging::MSG;
    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
    use windows::Win32::UI::WindowsAndMessaging::PostQuitMessage;
    use windows::Win32::UI::WindowsAndMessaging::RegisterClassW;
    use windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;
    use windows::Win32::UI::WindowsAndMessaging::SW_RESTORE;
    use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    use windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW;
    use windows::Win32::UI::WindowsAndMessaging::ShowWindow;
    use windows::Win32::UI::WindowsAndMessaging::TPM_LEFTALIGN;
    use windows::Win32::UI::WindowsAndMessaging::TPM_RETURNCMD;
    use windows::Win32::UI::WindowsAndMessaging::TPM_RIGHTBUTTON;
    use windows::Win32::UI::WindowsAndMessaging::TPM_TOPALIGN;
    use windows::Win32::UI::WindowsAndMessaging::TrackPopupMenu;
    use windows::Win32::UI::WindowsAndMessaging::TranslateMessage;
    use windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE;
    use windows::Win32::UI::WindowsAndMessaging::WM_CLOSE;
    use windows::Win32::UI::WindowsAndMessaging::WM_CREATE;
    use windows::Win32::UI::WindowsAndMessaging::WM_DESTROY;
    use windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDBLCLK;
    use windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP;
    use windows::Win32::UI::WindowsAndMessaging::WM_NCCREATE;
    use windows::Win32::UI::WindowsAndMessaging::WM_RBUTTONUP;
    use windows::Win32::UI::WindowsAndMessaging::WM_USER;
    use windows::Win32::UI::WindowsAndMessaging::WNDCLASSW;
    use windows::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW;
    use windows::core::PCWSTR;
    use windows::core::w;

    /// Primary icon resource ID declared in `resources/app.rc`.
    const APP_ICON_RESOURCE_ID: usize = 1;
    const TRAY_ICON_ID: u32 = 1;
    const WM_TRAY_CALLBACK: u32 = WM_USER + 1;
    const WM_TOGGLE_LOGS: u32 = WM_USER + 2;
    const CMD_SHOW_WINDOW: usize = 0x5100;
    const CMD_EXIT: usize = 0x5101;
    const CMD_SHOW_LOGS: usize = 0x5102;
    const CMD_HIDE_LOGS: usize = 0x5103;
    const CMD_OPEN_TRANSCRIPTS: usize = 0x5104;

    pub(super) struct Win32Tray {
        hwnd_bits: isize,
        thread: Option<JoinHandle<()>>,
    }

    impl Win32Tray {
        pub(super) fn start(
            sender: Sender<TrayCommand>,
            ctx: Context,
            main_hwnd_bits: Option<isize>,
        ) -> Option<Self> {
            let (ready_tx, ready_rx) = sync_channel::<Result<isize, String>>(1);
            let thread = thread::Builder::new()
                .name("studio-tray".to_owned())
                .spawn(move || {
                    if let Err(error) = run_tray_loop(sender, ctx, main_hwnd_bits, &ready_tx) {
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
                    warn!("system tray unavailable: {message}");
                    let _ = thread.join();
                    None
                }
                Err(_) => {
                    let _ = thread.join();
                    None
                }
            }
        }

        pub(super) fn alive(&self) -> bool {
            self.thread
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
        }

        pub(super) fn toggle_log_console(&self) {
            let hwnd = HWND(self.hwnd_bits as *mut c_void);
            // SAFETY: `hwnd` is our live hidden tray window created before `start` returned.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_TOGGLE_LOGS, WPARAM(0), LPARAM(0)) };
        }

        pub(super) fn shutdown(&mut self) {
            let hwnd = HWND(self.hwnd_bits as *mut c_void);
            // SAFETY: Posting `WM_CLOSE` to our tray window destroys it and stops the loop.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    struct TrayState {
        sender: Sender<TrayCommand>,
        ctx: Context,
        main_hwnd_bits: Option<isize>,
        taskbar_created_message: u32,
        inherited_console: bool,
        console_mode: ConsoleMode,
        log_buffer: ConsoleLogBuffer,
    }

    impl TrayState {
        fn emit(&self, command: TrayCommand) {
            let _ = self.sender.send(command);
            if command == TrayCommand::ShowWindow
                && let Some(bits) = self.main_hwnd_bits
            {
                let main_hwnd = HWND(bits as *mut c_void);
                // SAFETY: Restoring and focusing the main application window handle.
                let _ = unsafe { ShowWindow(main_hwnd, SW_RESTORE) };
                if let Err(error) = win32_window::ensure_window_on_screen(bits) {
                    warn!(%error, "Failed to keep restored Studio window on screen");
                }
                // SAFETY: Bringing the restored main window to the foreground.
                let _ = unsafe { SetForegroundWindow(main_hwnd) };
            }
            self.ctx.request_repaint();
        }

        const fn can_show_logs(&self) -> bool {
            !matches!(self.console_mode, ConsoleMode::Owned)
        }

        const fn can_hide_logs(&self) -> bool {
            matches!(self.console_mode, ConsoleMode::Owned)
        }

        fn show_logs(&mut self) {
            if let Err(error) =
                tray_console::show_owned_console(&self.log_buffer, &mut self.console_mode)
            {
                warn!(%error, "Failed to open log console");
            }
        }

        fn hide_logs(&mut self) {
            if let Err(error) =
                tray_console::hide_owned_console(self.inherited_console, &mut self.console_mode)
            {
                warn!(%error, "Failed to hide log console");
            }
        }
    }

    fn run_tray_loop(
        sender: Sender<TrayCommand>,
        ctx: Context,
        main_hwnd_bits: Option<isize>,
        ready_tx: &SyncSender<Result<isize, String>>,
    ) -> Result<(), String> {
        // SAFETY: Querying the current executable module handle has no preconditions.
        let module = unsafe { GetModuleHandleW(None) }.map_err(|error| error.to_string())?;
        let class_name = w!("teamy_transcriber_studio_tray");
        // SAFETY: Registering the standard Explorer restart broadcast message name.
        let taskbar_created_message = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(tray_wndproc),
            hInstance: HINSTANCE(module.0),
            lpszClassName: class_name,
            ..WNDCLASSW::default()
        };
        // SAFETY: `wnd_class` points to valid static strings and a valid `WNDPROC`.
        let _atom = unsafe { RegisterClassW(&raw const wnd_class) };

        let inherited_console = tray_console::is_inheriting_console();
        let console_mode = if inherited_console {
            ConsoleMode::Inherited
        } else {
            ConsoleMode::Detached
        };
        let state = Box::new(TrayState {
            sender,
            ctx,
            main_hwnd_bits,
            taskbar_created_message,
            inherited_console,
            console_mode,
            log_buffer: CONSOLE_LOG_BUFFER.clone(),
        });
        let state_ptr = Box::into_raw(state);

        // SAFETY: Creates a hidden top-level message window owning the system tray icon.
        let hwnd = match unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("Teamy Transcriber Tray"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(HINSTANCE(module.0)),
                Some(state_ptr.cast::<c_void>()),
            )
        } {
            Ok(hwnd) => hwnd,
            Err(error) => {
                // SAFETY: `CreateWindowExW` failed before `WM_NCCREATE` stored `state_ptr`.
                drop(unsafe { Box::from_raw(state_ptr) });
                return Err(error.to_string());
            }
        };

        if let Err(error) = add_tray_icon(hwnd) {
            // SAFETY: Destroy window cleanly if adding the tray icon fails.
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err(error);
        }

        let _ = ready_tx.send(Ok(hwnd.0 as isize));

        let mut message = MSG::default();
        loop {
            // SAFETY: Standard Win32 message loop for the hidden tray window.
            let status = unsafe { GetMessageW(&raw mut message, None, 0, 0) };
            if status.0 <= 0 {
                break;
            }
            // SAFETY: Translates virtual-key messages for the tray popup menu.
            let _ = unsafe { TranslateMessage(&raw const message) };
            // SAFETY: Dispatches window messages to `tray_wndproc`.
            let _ = unsafe { DispatchMessageW(&raw const message) };
        }
        Ok(())
    }

    fn load_tray_icon() -> Result<HICON, String> {
        // SAFETY: Querying the current executable module handle has no preconditions.
        let module = unsafe { GetModuleHandleW(None) }.map_err(|error| error.to_string())?;
        let resource_id = PCWSTR(APP_ICON_RESOURCE_ID as *const u16);
        // SAFETY: Loading shared embedded icon resource `1` managed by Windows.
        let handle = unsafe {
            LoadImageW(
                Some(HINSTANCE(module.0)),
                resource_id,
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE | LR_SHARED,
            )
        }
        .map_err(|error| error.to_string())?;
        Ok(HICON(handle.0))
    }

    fn build_notify_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
        let cb_size = u32::try_from(size_of::<NOTIFYICONDATAW>()).unwrap_or(0);
        let mut data = NOTIFYICONDATAW {
            cbSize: cb_size,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: icon,
            ..NOTIFYICONDATAW::default()
        };
        let tip: Vec<u16> = "Teamy Transcriber".encode_utf16().chain(Some(0)).collect();
        let len = tip.len().min(data.szTip.len());
        data.szTip[..len].copy_from_slice(&tip[..len]);
        data
    }

    fn add_tray_icon(hwnd: HWND) -> Result<(), String> {
        let icon = load_tray_icon()?;
        let data = build_notify_data(hwnd, icon);
        // SAFETY: Registers the notification icon for `hwnd`.
        unsafe { Shell_NotifyIconW(NIM_ADD, &raw const data) }
            .ok()
            .map_err(|error| error.to_string())
    }

    fn delete_tray_icon(hwnd: HWND) {
        let cb_size = u32::try_from(size_of::<NOTIFYICONDATAW>()).unwrap_or(0);
        let data = NOTIFYICONDATAW {
            cbSize: cb_size,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            ..NOTIFYICONDATAW::default()
        };
        // SAFETY: Removes our previously added tray icon.
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &raw const data) };
    }

    fn show_context_menu(hwnd: HWND) {
        let mut can_show_logs = true;
        let mut can_hide_logs = false;
        with_state(hwnd, |state| {
            can_show_logs = state.can_show_logs();
            can_hide_logs = state.can_hide_logs();
        });
        // SAFETY: Creates a popup menu destroyed unconditionally below.
        let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
            return;
        };
        // SAFETY: Appending static menu strings to the valid popup menu handle.
        let _ = unsafe {
            AppendMenuW(
                menu,
                MF_STRING,
                CMD_SHOW_WINDOW,
                w!("Show Teamy Transcriber"),
            )
        };
        // SAFETY: The label is static and the popup is owned until DestroyMenu below.
        let _ = unsafe {
            AppendMenuW(
                menu,
                MF_STRING,
                CMD_OPEN_TRANSCRIPTS,
                w!("Open transcripts directory"),
            )
        };
        // SAFETY: Appending menu separator to the valid popup menu handle.
        let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
        // SAFETY: Appending static menu string to the valid popup menu handle.
        let _ = unsafe { AppendMenuW(menu, MF_STRING, CMD_SHOW_LOGS, w!("Show logs")) };
        // SAFETY: Appending static menu string to the valid popup menu handle.
        let _ = unsafe { AppendMenuW(menu, MF_STRING, CMD_HIDE_LOGS, w!("Hide logs")) };
        if !can_show_logs && let Ok(id) = u32::try_from(CMD_SHOW_LOGS) {
            // SAFETY: Disabling menu item on our valid popup menu handle.
            let _ = unsafe { EnableMenuItem(menu, id, MF_BYCOMMAND | MF_GRAYED) };
        }
        if !can_hide_logs && let Ok(id) = u32::try_from(CMD_HIDE_LOGS) {
            // SAFETY: Disabling menu item on our valid popup menu handle.
            let _ = unsafe { EnableMenuItem(menu, id, MF_BYCOMMAND | MF_GRAYED) };
        }
        // SAFETY: Appending menu separator to the valid popup menu handle.
        let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
        // SAFETY: Appending static menu string to the valid popup menu handle.
        let _ = unsafe { AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("Exit")) };
        // SAFETY: Microsoft docs require `SetForegroundWindow` before `TrackPopupMenu` on a tray icon.
        let _ = unsafe { SetForegroundWindow(hwnd) };

        let mut cursor = POINT::default();
        // SAFETY: `cursor` is a valid stack `POINT`.
        let _ = unsafe { GetCursorPos(&raw mut cursor) };
        // SAFETY: Displays the popup menu at the cursor and returns the chosen command ID.
        let selection = unsafe {
            TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_TOPALIGN | TPM_LEFTALIGN | TPM_RETURNCMD,
                cursor.x,
                cursor.y,
                Some(0),
                hwnd,
                None,
            )
        };
        // SAFETY: Destroys the popup menu created above.
        let _ = unsafe { DestroyMenu(menu) };

        if selection.0 == 0 {
            return;
        }
        let Ok(cmd) = usize::try_from(selection.0) else {
            return;
        };
        with_state(hwnd, |state| match cmd {
            CMD_SHOW_LOGS => state.show_logs(),
            CMD_HIDE_LOGS => state.hide_logs(),
            id => {
                if let Some(command) = menu_command(id) {
                    state.emit(command);
                }
            }
        });
    }

    // Only ShowWindow should restore Studio. Resolve the folder on the
    // application thread so a settings change never leaves a stale tray path.
    const fn menu_command(id: usize) -> Option<TrayCommand> {
        match id {
            CMD_SHOW_WINDOW => Some(TrayCommand::ShowWindow),
            CMD_OPEN_TRANSCRIPTS => Some(TrayCommand::OpenTranscriptFolder),
            CMD_EXIT => Some(TrayCommand::Exit),
            _ => None,
        }
    }

    fn with_state(hwnd: HWND, f: impl FnOnce(&mut TrayState)) {
        // SAFETY: Reads the `TrayState` pointer stored during `WM_NCCREATE`.
        let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if pointer == 0 {
            return;
        }
        // SAFETY: `pointer` is a live `Box<TrayState>` owned by `hwnd` until `WM_DESTROY`.
        let state = unsafe { &mut *(pointer as *mut TrayState) };
        f(state);
    }

    fn taskbar_created_message(hwnd: HWND) -> u32 {
        // SAFETY: Reads the `TrayState` pointer stored during `WM_NCCREATE`.
        let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if pointer == 0 {
            return 0;
        }
        // SAFETY: `pointer` is a live `Box<TrayState>` owned by `hwnd` until `WM_DESTROY`.
        unsafe { (*(pointer as *const TrayState)).taskbar_created_message }
    }

    unsafe extern "system" fn tray_wndproc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_NCCREATE => {
                // SAFETY: `lparam` points to `CREATESTRUCTW` during `WM_NCCREATE`.
                let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
                // SAFETY: Stores our boxed `TrayState` pointer in `GWLP_USERDATA`.
                let _ = unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize)
                };
                LRESULT(1)
            }
            WM_CREATE => LRESULT(0),
            WM_TRAY_CALLBACK => {
                let event = u32::try_from(lparam.0).unwrap_or(0);
                match event {
                    WM_RBUTTONUP => show_context_menu(hwnd),
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        with_state(hwnd, |state| state.emit(TrayCommand::ShowWindow));
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TOGGLE_LOGS => {
                with_state(hwnd, |state| {
                    if state.can_hide_logs() {
                        state.hide_logs();
                    } else {
                        state.show_logs();
                    }
                });
                LRESULT(0)
            }
            WM_CLOSE => {
                // SAFETY: Destroying our hidden tray window triggers `WM_DESTROY`.
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                delete_tray_icon(hwnd);
                // SAFETY: Clears `GWLP_USERDATA` and returns the previously stored pointer.
                let pointer = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
                if pointer != 0 {
                    // SAFETY: Reclaims the `Box<TrayState>` allocated in `run_tray_loop`.
                    let mut state = unsafe { Box::from_raw(pointer as *mut TrayState) };
                    let _ = tray_console::hide_owned_console(false, &mut state.console_mode);
                }
                // SAFETY: Signals the tray message loop to exit.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => {
                let recreated = taskbar_created_message(hwnd);
                if recreated != 0 && message == recreated {
                    let _ = add_tray_icon(hwnd);
                    LRESULT(0)
                } else {
                    // SAFETY: Delegates unhandled messages to the default window procedure.
                    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
                }
            }
        }
    }

    #[test]
    fn tray_folder_command_is_distinct_from_show_exit_and_console_controls() {
        assert_eq!(
            menu_command(CMD_OPEN_TRANSCRIPTS),
            Some(TrayCommand::OpenTranscriptFolder)
        );
        assert_eq!(menu_command(CMD_SHOW_WINDOW), Some(TrayCommand::ShowWindow));
        assert_eq!(menu_command(CMD_EXIT), Some(TrayCommand::Exit));
        for id in [0, CMD_SHOW_LOGS, CMD_HIDE_LOGS] {
            assert_eq!(menu_command(id), None);
        }
    }
}
