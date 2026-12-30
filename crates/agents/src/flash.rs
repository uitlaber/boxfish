//! Blinks the window's taskbar button. It says only that Boxfish wants
//! attention: what an agent asked for is never shown outside the window.

use gpui_kit::Window;

#[cfg(windows)]
pub(crate) fn flash(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx,
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let info = FLASHWINFO {
        cbSize: size_of::<FLASHWINFO>() as u32,
        hwnd: handle.hwnd.get() as _,
        // Until the person comes back to the window.
        dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
        uCount: 0,
        dwTimeout: 0,
    };
    // SAFETY: `info` is a valid FLASHWINFO and the handle belongs to a live window.
    unsafe { FlashWindowEx(&info) };
}

#[cfg(not(windows))]
pub(crate) fn flash(_window: &Window) {}
