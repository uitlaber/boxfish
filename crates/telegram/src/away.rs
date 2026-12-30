//! Whether the person is away from the computer: no mouse or keyboard for a
//! while, or a locked screen.

use std::time::Duration;

/// Without input for this long, the person is taken to be away.
pub const IDLE: Duration = Duration::from_secs(2 * 60);

/// What the system says right now. On a system Boxfish cannot ask, nobody is
/// ever away.
pub fn away() -> bool {
    system::locked() || system::idle().is_some_and(|idle| idle >= IDLE)
}

#[cfg(windows)]
mod system {
    use std::time::Duration;
    use windows_sys::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SESSION, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
        WTSSessionInfoEx,
    };
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    pub(super) fn idle() -> Option<Duration> {
        let mut last = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: `last` is a LASTINPUTINFO with its size filled in.
        if unsafe { GetLastInputInfo(&mut last) } == 0 {
            return None;
        }
        // SAFETY: no arguments. Both count in the same wrapping milliseconds.
        let now = unsafe { GetTickCount() };
        Some(Duration::from_millis(now.wrapping_sub(last.dwTime).into()))
    }

    pub(super) fn locked() -> bool {
        /// `WTS_SESSIONSTATE_LOCK`, on Windows 8 and newer.
        const LOCKED: i32 = 0;
        let mut buffer = std::ptr::null_mut();
        let mut bytes = 0;
        // SAFETY: on success the system gives a buffer of `bytes` bytes, which
        // is freed below; a null server means this computer.
        unsafe {
            let read = WTSQuerySessionInformationW(
                std::ptr::null_mut(),
                WTS_CURRENT_SESSION,
                WTSSessionInfoEx,
                &mut buffer,
                &mut bytes,
            );
            if read == 0 || buffer.is_null() {
                return false;
            }
            let locked = bytes as usize >= size_of::<WTSINFOEXW>() && {
                let info = &*buffer.cast::<WTSINFOEXW>();
                info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags == LOCKED
            };
            WTSFreeMemory(buffer.cast());
            locked
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use core_foundation::base::TCFType;
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use std::time::Duration;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event: u32) -> f64;
        fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
    }

    pub(super) fn idle() -> Option<Duration> {
        /// `kCGEventSourceStateCombinedSessionState`.
        const SESSION: i32 = 0;
        /// `kCGAnyInputEventType`.
        const ANY: u32 = !0;
        // SAFETY: plain values in, a number out.
        let seconds = unsafe { CGEventSourceSecondsSinceLastEventType(SESSION, ANY) };
        Duration::try_from_secs_f64(seconds).ok()
    }

    pub(super) fn locked() -> bool {
        // SAFETY: the dictionary is ours to release, which the wrapper does;
        // null means there is no session to speak of.
        let session: CFDictionary<CFString, core_foundation::base::CFType> = unsafe {
            let session = CGSessionCopyCurrentDictionary();
            if session.is_null() {
                return false;
            }
            TCFType::wrap_under_create_rule(session)
        };
        let key = CFString::from_static_string("CGSSessionScreenIsLocked");
        session.find(&key).is_some_and(|value| {
            let yes = value.downcast::<CFBoolean>().map(bool::from);
            let one = value.downcast::<CFNumber>().and_then(|n| n.to_i32());
            yes == Some(true) || one == Some(1)
        })
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod system {
    use std::time::Duration;

    pub(super) fn idle() -> Option<Duration> {
        None
    }

    pub(super) fn locked() -> bool {
        false
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;

    /// Only reads: nothing is moved or locked.
    #[test]
    fn the_system_answers_both_questions() {
        assert!(system::idle().is_some_and(|idle| idle < Duration::from_secs(60 * 60 * 24 * 30)));
        let _ = system::locked();
    }
}
