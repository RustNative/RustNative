//! Icons in the notification area: what the tray icon
//! (`native::surfaces`) and the notifications an application sends through
//! `SystemService::notify` share, and the window the latter belong to.
//!
//! An icon is identified by a window and a number. Windows removes the icon
//! with its window, and a window goes with the thread that created it, so
//! the notification icon's window has a thread of its own that lasts as
//! long as the process (`L6-F55`): the blocking pool, where `notify` runs,
//! retires its threads after seconds without work.

use std::sync::{Mutex, PoisonError};

use rustnative_core::ServiceError;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{LoadIconW, MSG};

/// The icon numbered `id` of `window`, with nothing else set.
pub(crate) fn icon(window: HWND, id: u32) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: u32::try_from(size_of::<NOTIFYICONDATAW>()).unwrap_or(0),
        hWnd: window,
        uID: id,
        ..Default::default()
    }
}

/// Sets `data`'s picture to a stock icon and its tooltip to `tip`.
pub(crate) fn set_face(data: &mut NOTIFYICONDATAW, stock: windows_sys::core::PCWSTR, tip: &str) {
    data.uFlags |= NIF_ICON | NIF_TIP;
    // SAFETY: a null module and the id of a stock icon, which is shared and
    // never freed.
    data.hIcon = unsafe { LoadIconW(std::ptr::null_mut(), stock) };
    copy(tip, &mut data.szTip);
}

/// Sets the notification `data` shows.
pub(crate) fn set_message(data: &mut NOTIFYICONDATAW, title: &str, body: &str) {
    data.uFlags |= NIF_INFO;
    data.dwInfoFlags = NIIF_INFO;
    copy(title, &mut data.szInfoTitle);
    copy(body, &mut data.szInfo);
}

/// Tells the shell to do `action` with `data`'s icon; whether it did.
pub(crate) fn tell(action: u32, data: &NOTIFYICONDATAW) -> bool {
    // SAFETY: a complete structure that lives for the call. The shell
    // checks the window and the icon itself, and takes the call from any
    // thread.
    unsafe { Shell_NotifyIconW(action, data) != 0 }
}

/// Copies `text` into a fixed-size buffer, cut where it is full (between
/// characters) and always terminated.
fn copy(text: &str, into: &mut [u16]) {
    let mut used = 0;
    for character in text.chars() {
        // The terminator needs the last place.
        if used + character.len_utf16() >= into.len() {
            break;
        }
        used += character.encode_utf16(&mut into[used..]).len();
    }
    into[used..].fill(0);
}

/// Shows a notification, from any thread, until the shell takes it down.
///
/// The icon is updated in place when it is there, so it does not flicker,
/// and added when it is not: the first time, and after Explorer restarted.
pub(crate) fn notify(title: &str, body: &str) -> Result<(), ServiceError> {
    // Held throughout: of two first notifications, one adds the icon.
    static WINDOW: Mutex<Option<usize>> = Mutex::new(None);
    let mut window = WINDOW.lock().unwrap_or_else(PoisonError::into_inner);
    let window = match *window {
        Some(window) => window,
        None => *window.insert(lasting_window()?),
    };
    let mut data = icon(window as HWND, 1);
    set_face(&mut data, windows_sys::Win32::UI::WindowsAndMessaging::IDI_INFORMATION, title);
    set_message(&mut data, title, body);
    if tell(NIM_MODIFY, &data) || tell(NIM_ADD, &data) {
        Ok(())
    } else {
        Err(ServiceError::new("Shell_NotifyIconW failed to post the notification"))
    }
}

/// Creates an invisible window that lasts as long as the process, on a
/// thread that answers what it is sent and does nothing else.
fn lasting_window() -> Result<usize, ServiceError> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    };

    let (sender, created) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("rustnative-notifications".to_owned())
        .spawn(move || {
            let class = crate::ffi::wide_string("STATIC");
            // SAFETY: a system class and its NUL-terminated name;
            // `HWND_MESSAGE` makes the window message-only.
            let window = unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    std::ptr::null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            let window = if window.is_null() {
                let error = std::io::Error::last_os_error();
                Err(ServiceError::new(format!("CreateWindowExW failed: {error}"))
                    .with_source(error))
            } else {
                Ok(window as usize)
            };
            let made = window.is_ok();
            // Without a window, or anyone waiting for it, there is nothing
            // to stay for.
            if sender.send(window).is_err() || !made {
                return;
            }
            let mut message = MSG::default();
            // SAFETY: an out-structure of this thread, passed on as
            // retrieved. Nobody posts this thread a quit message, so the
            // loop ends only on an error (-1), and with it the thread.
            while unsafe { GetMessageW(&raw mut message, std::ptr::null_mut(), 0, 0) } > 0 {
                // SAFETY: the message just retrieved.
                unsafe { DispatchMessageW(&raw const message) };
            }
        })
        .map_err(|error| {
            ServiceError::new(format!("starting the notification thread failed: {error}"))
                .with_source(error)
        })?;
    created.recv().map_err(|_| ServiceError::new("the notification thread ended"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    // L6-F55
    #[test]
    fn the_notification_window_outlives_the_thread_that_asked_for_it() {
        // A window is a USER object (`harness::exclusive`).
        let _exclusive = crate::native::harness::exclusive();
        let window = std::thread::spawn(lasting_window).join().unwrap().unwrap();
        // SAFETY: any handle value may be asked about.
        let alive =
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(window as HWND) != 0 };
        assert!(alive, "the window went with the thread");
    }

    #[test]
    fn text_is_cut_to_its_buffer_between_characters() {
        let mut buffer = [7_u16; 4];
        copy("ab😀", &mut buffer);
        assert_eq!(buffer, [u16::from(b'a'), u16::from(b'b'), 0, 0], "no half of a pair");
        copy("", &mut buffer);
        assert_eq!(buffer, [0; 4]);
    }
}
