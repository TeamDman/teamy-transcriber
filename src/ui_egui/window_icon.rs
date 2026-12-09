//! Load the desktop window icon directly from the executable's embedded Windows resources.
//!
//! Avoids bundling the icon bytes a second time via `include_bytes!` because `build.rs`
//! already embeds `resources/main.ico` into the executable as icon group `1`.

use eframe::egui::IconData;
use std::path::Path;

/// Load the embedded application icon from the current executable for
/// `eframe::egui::ViewportBuilder::with_icon`.
#[must_use]
pub fn load() -> Option<IconData> {
    platform::load()
}

/// Load the embedded application icon from a specific executable file.
#[must_use]
pub fn load_from_executable(path: &Path) -> Option<IconData> {
    platform::load_from_executable(path)
}

#[cfg(windows)]
mod platform {
    use eframe::egui::IconData;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Gdi::BI_RGB;
    use windows::Win32::Graphics::Gdi::BITMAP;
    use windows::Win32::Graphics::Gdi::BITMAPINFO;
    use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
    use windows::Win32::Graphics::Gdi::DIB_RGB_COLORS;
    use windows::Win32::Graphics::Gdi::DeleteObject;
    use windows::Win32::Graphics::Gdi::GetDC;
    use windows::Win32::Graphics::Gdi::GetDIBits;
    use windows::Win32::Graphics::Gdi::GetObjectW;
    use windows::Win32::Graphics::Gdi::HBITMAP;
    use windows::Win32::Graphics::Gdi::HGDIOBJ;
    use windows::Win32::Graphics::Gdi::ReleaseDC;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::LibraryLoader::LOAD_LIBRARY_AS_DATAFILE;
    use windows::Win32::System::LibraryLoader::LOAD_LIBRARY_AS_IMAGE_RESOURCE;
    use windows::Win32::System::LibraryLoader::LoadLibraryExW;
    use windows::Win32::UI::WindowsAndMessaging::GetIconInfo;
    use windows::Win32::UI::WindowsAndMessaging::HICON;
    use windows::Win32::UI::WindowsAndMessaging::ICONINFO;
    use windows::Win32::UI::WindowsAndMessaging::IMAGE_ICON;
    use windows::Win32::UI::WindowsAndMessaging::LR_SHARED;
    use windows::Win32::UI::WindowsAndMessaging::LoadImageW;
    use windows::core::PCWSTR;

    /// Primary icon resource ID declared in `resources/app.rc`.
    const APP_ICON_RESOURCE_ID: usize = 1;
    /// Preferred icon frame size for high-DPI window and taskbar rendering.
    const TARGET_ICON_SIZE: i32 = 256;

    struct OwnedGdiObject(HGDIOBJ);

    impl Drop for OwnedGdiObject {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` is an owned GDI bitmap handle returned by `GetIconInfo`.
                let _ = unsafe { DeleteObject(self.0) };
            }
        }
    }

    struct OwnedModule(HMODULE);

    impl Drop for OwnedModule {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was loaded by `LoadLibraryExW` and is freed once on drop.
                let _ = unsafe { FreeLibrary(self.0) };
            }
        }
    }

    pub(super) fn load() -> Option<IconData> {
        // SAFETY: Querying the current executable module handle is always safe.
        let module = unsafe { GetModuleHandleW(None) }.ok()?;
        load_from_module(module)
    }

    pub(super) fn load_from_executable(path: &Path) -> Option<IconData> {
        let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide_path` is a NUL-terminated UTF-16 path and the returned module handle
        // is immediately wrapped in `OwnedModule` so `FreeLibrary` runs on all return paths.
        let module = unsafe {
            LoadLibraryExW(
                PCWSTR(wide_path.as_ptr()),
                None,
                LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
            )
        }
        .ok()?;
        let owned = OwnedModule(module);
        load_from_module(owned.0)
    }

    fn load_from_module(module: HMODULE) -> Option<IconData> {
        let resource_id = PCWSTR(APP_ICON_RESOURCE_ID as *const u16);

        // SAFETY: Loading a shared embedded icon resource (`LR_SHARED`) does not transfer
        // ownership; Windows manages the shared handle for the lifetime of the module.
        let handle = unsafe {
            LoadImageW(
                Some(HINSTANCE(module.0)),
                resource_id,
                IMAGE_ICON,
                TARGET_ICON_SIZE,
                TARGET_ICON_SIZE,
                LR_SHARED,
            )
        }
        .ok()?;
        let hicon = HICON(handle.0);

        let mut info = ICONINFO::default();
        // SAFETY: `hicon` is a valid shared icon handle and `info` is a writable stack struct.
        unsafe { GetIconInfo(hicon, &raw mut info) }.ok()?;
        let _color_guard = OwnedGdiObject(HGDIOBJ(info.hbmColor.0));
        let _mask_guard = OwnedGdiObject(HGDIOBJ(info.hbmMask.0));

        if info.hbmColor.is_invalid() {
            return None;
        }
        extract_bitmap_rgba(info.hbmColor)
    }

    fn extract_bitmap_rgba(bitmap_handle: HBITMAP) -> Option<IconData> {
        let mut bitmap = BITMAP::default();
        let bitmap_bytes = i32::try_from(size_of::<BITMAP>()).ok()?;
        // SAFETY: `bitmap_handle` is a valid HBITMAP and `bitmap` is a writable `BITMAP` buffer.
        let copied = unsafe {
            GetObjectW(
                HGDIOBJ(bitmap_handle.0),
                bitmap_bytes,
                Some((&raw mut bitmap).cast::<c_void>()),
            )
        };
        if copied == 0 || bitmap.bmWidth <= 0 || bitmap.bmHeight <= 0 {
            return None;
        }

        let width = u32::try_from(bitmap.bmWidth).ok()?;
        let height = u32::try_from(bitmap.bmHeight).ok()?;
        let pixel_bytes = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?
            .checked_mul(4)?;
        let mut bgra = vec![0_u8; pixel_bytes];

        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).ok()?,
                biWidth: bitmap.bmWidth,
                biHeight: -bitmap.bmHeight,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..BITMAPINFOHEADER::default()
            },
            ..BITMAPINFO::default()
        };

        // SAFETY: `GetDC(None)` returns the screen DC, released unconditionally below.
        let hdc = unsafe { GetDC(None) };
        if hdc.is_invalid() {
            return None;
        }
        // SAFETY: `bgra` is sized to `width * height * 4` bytes matching the 32-bit `BITMAPINFO`.
        let scanlines = unsafe {
            GetDIBits(
                hdc,
                bitmap_handle,
                0,
                height,
                Some(bgra.as_mut_ptr().cast::<c_void>()),
                &raw mut header,
                DIB_RGB_COLORS,
            )
        };
        // SAFETY: `hdc` was acquired by `GetDC(None)` above.
        let _ = unsafe { ReleaseDC(None, hdc) };
        if scanlines == 0 {
            return None;
        }

        // Convert Win32 BGRA pixel order into egui's RGBA order in place.
        for chunk in bgra.as_chunks_mut::<4>().0 {
            chunk.swap(0, 2);
        }

        Some(IconData {
            rgba: bgra,
            width,
            height,
        })
    }
}

#[cfg(not(windows))]
mod platform {
    use eframe::egui::IconData;
    use std::path::Path;

    pub(super) fn load() -> Option<IconData> {
        None
    }

    pub(super) fn load_from_executable(_path: &Path) -> Option<IconData> {
        None
    }
}
