//! Native Win32 crash dialog backed by `TaskDialogIndirect` with `MessageBoxW` fallback.
//!
//! Resolves `TaskDialogIndirect` dynamically from `comctl32.dll` so test binaries
//! without an embedded Common Controls v6 manifest never fail to launch, while
//! `teamy-transcriber.exe` (which embeds the v6 manifest) presents a modern native
//! dialog with multi-click buttons that stay open until the user clicks Close.

use super::crash_dialog_action::CrashDialogAction;
use super::crash_dialog_model::CrashDialogModel;
use crate::ui_egui::control_bar_state::launch_in_explorer;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::ptr;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Foundation::HWND;
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Foundation::S_FALSE;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Foundation::WPARAM;
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::Win32::System::LibraryLoader::LoadLibraryW;
use windows::Win32::UI::Controls::TASKDIALOG_BUTTON;
use windows::Win32::UI::Controls::TASKDIALOG_NOTIFICATIONS;
use windows::Win32::UI::Controls::TASKDIALOGCONFIG;
use windows::Win32::UI::Controls::TASKDIALOGCONFIG_0;
use windows::Win32::UI::Controls::TD_ERROR_ICON;
use windows::Win32::UI::Controls::TDCBF_CLOSE_BUTTON;
use windows::Win32::UI::Controls::TDE_FOOTER;
use windows::Win32::UI::Controls::TDF_ALLOW_DIALOG_CANCELLATION;
use windows::Win32::UI::Controls::TDF_SIZE_TO_CONTENT;
use windows::Win32::UI::Controls::TDF_USE_COMMAND_LINKS;
use windows::Win32::UI::Controls::TDM_SET_ELEMENT_TEXT;
use windows::Win32::UI::Controls::TDN_BUTTON_CLICKED;
use windows::Win32::UI::WindowsAndMessaging::IDCLOSE;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR;
use windows::Win32::UI::WindowsAndMessaging::MB_OK;
use windows::Win32::UI::WindowsAndMessaging::MessageBoxW;
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
use windows::core::BOOL;
use windows::core::HRESULT;
use windows::core::Owned;
use windows::core::PCWSTR;
use windows::core::s;
use windows::core::w;

type TaskDialogIndirectFn = unsafe extern "system" fn(
    ptaskconfig: *const TASKDIALOGCONFIG,
    pnbutton: *mut i32,
    pnradiobutton: *mut i32,
    pfverificationflagchecked: *mut BOOL,
) -> HRESULT;

/// Display the native Windows crash dialog synchronously, falling back to `MessageBoxW`
/// if Common Controls v6 `TaskDialogIndirect` is unavailable.
pub(crate) fn show_native_crash_dialog(model: &CrashDialogModel) {
    if !try_show_task_dialog(model) {
        show_fallback_message_box(model);
    }
}

fn try_show_task_dialog(model: &CrashDialogModel) -> bool {
    // SAFETY: Static UTF-16 DLL name remains valid for the synchronous `LoadLibraryW` call.
    let Ok(raw_module) = (unsafe { LoadLibraryW(w!("comctl32.dll")) }) else {
        return false;
    };
    // SAFETY: Transfers ownership of the newly loaded module handle to `Owned` so `FreeLibrary` runs on drop.
    let module: Owned<HMODULE> = unsafe { Owned::new(raw_module) };
    // SAFETY: `*module` is a live loaded `comctl32.dll` handle and `"TaskDialogIndirect"` is NUL-terminated ASCII.
    let Some(proc) = (unsafe { GetProcAddress(*module, s!("TaskDialogIndirect")) }) else {
        return false;
    };
    // SAFETY: `comctl32.dll`'s exported `TaskDialogIndirect` uses the documented `extern "system"` ABI
    // matching `TaskDialogIndirectFn`.
    let task_dialog_indirect: TaskDialogIndirectFn = unsafe { std::mem::transmute(proc) };

    let title = to_wide_null(&model.title);
    let main_instruction = to_wide_null(&model.main_instruction);
    let content = to_wide_null(&model.content);
    let footer = to_wide_null(&model.footer);
    let expanded_details = model.expanded_details.as_deref().map(to_wide_null);
    let expanded_control = to_wide_null("Hide technical details");
    let collapsed_control = to_wide_null("Show technical details");

    let button_texts: Vec<Vec<u16>> = model
        .buttons
        .iter()
        .map(|button| to_wide_null(&button.command_link_text()))
        .collect();
    let buttons: Vec<TASKDIALOG_BUTTON> = model
        .buttons
        .iter()
        .zip(button_texts.iter())
        .map(|(button, wide_text)| TASKDIALOG_BUTTON {
            nButtonID: button.action.button_id(),
            pszButtonText: PCWSTR(wide_text.as_ptr()),
        })
        .collect();

    let mut flags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_SIZE_TO_CONTENT;
    if !buttons.is_empty() {
        flags |= TDF_USE_COMMAND_LINKS;
    }

    let default_button = model
        .buttons
        .first()
        .map_or(IDCLOSE.0, |first| first.action.button_id());

    let mut config = TASKDIALOGCONFIG {
        cbSize: u32::try_from(size_of::<TASKDIALOGCONFIG>()).unwrap_or(0),
        dwFlags: flags,
        dwCommonButtons: TDCBF_CLOSE_BUTTON,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        Anonymous1: TASKDIALOGCONFIG_0 {
            pszMainIcon: TD_ERROR_ICON,
        },
        pszMainInstruction: PCWSTR(main_instruction.as_ptr()),
        pszContent: PCWSTR(content.as_ptr()),
        cButtons: u32::try_from(buttons.len()).unwrap_or(0),
        pButtons: if buttons.is_empty() {
            ptr::null()
        } else {
            buttons.as_ptr()
        },
        nDefaultButton: default_button,
        pszFooter: PCWSTR(footer.as_ptr()),
        pfCallback: Some(task_dialog_callback),
        lpCallbackData: ptr::from_ref(model) as isize,
        ..TASKDIALOGCONFIG::default()
    };

    if let Some(details) = expanded_details.as_ref() {
        config.pszExpandedInformation = PCWSTR(details.as_ptr());
        config.pszExpandedControlText = PCWSTR(expanded_control.as_ptr());
        config.pszCollapsedControlText = PCWSTR(collapsed_control.as_ptr());
    }

    let mut pressed_button = 0_i32;
    // SAFETY: All pointers in `config` reference stack buffers and `model` that remain pinned
    // and valid for the entire synchronous lifetime of `TaskDialogIndirect`.
    let hr = unsafe {
        task_dialog_indirect(
            &raw const config,
            &raw mut pressed_button,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    hr.is_ok()
}

fn show_fallback_message_box(model: &CrashDialogModel) {
    let title = to_wide_null(&model.title);
    let body = to_wide_null(&model.fallback_message_box_text());
    // SAFETY: `body` and `title` are valid NUL-terminated UTF-16 buffers for synchronous `MessageBoxW`.
    let _ = unsafe {
        MessageBoxW(
            None,
            PCWSTR(body.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        )
    };
}

unsafe extern "system" fn task_dialog_callback(
    hwnd: HWND,
    msg: TASKDIALOG_NOTIFICATIONS,
    wparam: WPARAM,
    _lparam: LPARAM,
    lp_ref_data: isize,
) -> HRESULT {
    if msg != TDN_BUTTON_CLICKED {
        return S_OK;
    }

    let button_id = i32::try_from(wparam.0).unwrap_or(CrashDialogAction::CLOSE_ID);
    let action = CrashDialogAction::from_button_id(button_id);
    if action.closes_dialog() {
        return S_OK;
    }

    if lp_ref_data == 0 {
        return S_FALSE;
    }

    let status = catch_unwind(AssertUnwindSafe(|| {
        let model_ptr = lp_ref_data as *const CrashDialogModel;
        // SAFETY: `lp_ref_data` carries the pointer to the caller's live `CrashDialogModel`
        // for the synchronous duration of `TaskDialogIndirect`.
        let model = unsafe { &*model_ptr };
        execute_non_closing_action(action, model)
    }))
    .unwrap_or_else(|_| "Action failed unexpectedly.".to_owned());

    update_dialog_footer(hwnd, &status);
    // Returning `S_FALSE` instructs Win32 TaskDialog to keep the dialog open.
    S_FALSE
}

fn execute_non_closing_action(action: CrashDialogAction, model: &CrashDialogModel) -> String {
    let Some(path) = model.report_path.as_deref() else {
        return "Crash report file path is unavailable.".to_owned();
    };
    match action {
        CrashDialogAction::OpenCrashLog => match open::that_detached(path) {
            Ok(()) => "Opened crash report in the default viewer.".to_owned(),
            Err(error) => format!("Could not open crash report: {error}"),
        },
        CrashDialogAction::OpenCrashFolder => match launch_in_explorer(path) {
            Ok(()) => "Opened crash reports folder in File Explorer.".to_owned(),
            Err(error) => format!("Could not open crash folder: {error}"),
        },
        CrashDialogAction::CopyLogPath => {
            let text = path.display().to_string();
            match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text)) {
                Ok(()) => "Copied crash report path to the clipboard.".to_owned(),
                Err(error) => format!("Could not copy crash report path: {error}"),
            }
        }
        CrashDialogAction::Close => String::new(),
    }
}

fn update_dialog_footer(hwnd: HWND, footer_text: &str) {
    let wide = to_wide_null(footer_text);
    let msg_id = u32::try_from(TDM_SET_ELEMENT_TEXT.0).unwrap_or(0);
    let element_id = usize::try_from(TDE_FOOTER.0).unwrap_or(0);
    // SAFETY: `hwnd` is the active TaskDialog window handle passed into our callback and `wide`
    // is a NUL-terminated UTF-16 string valid for the synchronous `SendMessageW` call.
    let _ = unsafe {
        SendMessageW(
            hwnd,
            msg_id,
            Some(WPARAM(element_id)),
            Some(LPARAM(wide.as_ptr() as isize)),
        )
    };
}

fn to_wide_null(text: &str) -> Vec<u16> {
    OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
