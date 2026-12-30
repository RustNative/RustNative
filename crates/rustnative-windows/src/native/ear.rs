//! What Windows tells top-level windows only, for a root that is none: the
//! root of a tree in a host's window is a child, and neither a changed
//! setting nor the session's end is sent to it. Such a root has a top-level
//! window of its own beside it, never shown, which passes both on, so that a
//! host has nothing to do.
//!
//! (Not a message-only window: those are left out of what is sent to all.)

use std::cell::RefCell;

use rustnative_core::WindowId;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, WM_CLOSE, WM_DWMCOLORIZATIONCOLORCHANGED, WM_ENDSESSION, WM_POWERBROADCAST,
    WM_QUERYENDSESSION, WM_SETTINGCHANGE, WS_POPUP,
};

use super::delivered::Delivered;
use super::message_loop::guarded_proc;
use super::rendering::native_controls::send;
use super::util::{destroy_window, module_instance, wide};
use super::win32::best_effort;
use crate::{Error, NativeContext};

thread_local! {
    /// The windows that hear on this thread, each with the root it hears for.
    static EARS: RefCell<Vec<(HWND, HWND)>> = const { RefCell::new(Vec::new()) };
}

pub(crate) const EAR_CLASS_NAME: &str = "RustNativeFrameworkEar";

/// The window that hears for a root in a host's window; destroyed with this.
pub(crate) struct Ear {
    window: HWND,
}

impl Ear {
    /// Hears for `root` from now on.
    pub(crate) fn of(root: HWND) -> Result<Self, Error> {
        // SAFETY: the class is registered before any window is created; its
        // name outlives the call; no parent, menu or parameter is given.
        let window = unsafe {
            CreateWindowExW(
                0,
                wide(EAR_CLASS_NAME).as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                module_instance(),
                std::ptr::null(),
            )
        };
        if window.is_null() {
            return Err(Error::windows_api_in(
                "CreateWindowExW(ear)",
                NativeContext::none().with_window(WindowId::PRIMARY),
            ));
        }
        EARS.with_borrow_mut(|ears| ears.push((window, root)));
        Ok(Self { window })
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        EARS.with_borrow_mut(|ears| ears.retain(|(ear, _)| *ear != self.window));
        let gone = destroy_window(self.window);
        best_effort(gone, "DestroyWindow(ear)", "it stays, and hears for nobody");
    }
}

/// The root that `window` hears for; `None` for every window but an [`Ear`]'s.
pub(crate) fn root_of(window: HWND) -> Option<HWND> {
    EARS.try_with(|ears| ears.borrow().iter().find(|(ear, _)| *ear == window).map(|of| of.1))
        .ok()
        .flatten()
}

/// The window procedure of [`EAR_CLASS_NAME`]. The policy for a panic is that
/// of the root's application (`context::root_window` answers the root), since
/// what the root does in answer inherits it from here.
pub(crate) unsafe extern "system" fn ear_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    guarded_proc(
        "ear_proc",
        // SAFETY: this procedure's own arguments, dropped before it returns.
        &unsafe { Delivered::new(hwnd, message, wparam, lparam) },
        pass_on,
    )
}

fn pass_on(delivered: &Delivered) -> LRESULT {
    let (hwnd, message, wparam, lparam) = delivered.parts();
    let for_the_root = matches!(
        message,
        WM_SETTINGCHANGE
            | WM_DWMCOLORIZATIONCOLORCHANGED
            | WM_QUERYENDSESSION
            | WM_ENDSESSION
            | WM_POWERBROADCAST
    ) || message == super::surfaces::taskbar_created();
    match root_of(hwnd) {
        // As it came: its pointer is good until this returns.
        Some(root) if for_the_root => send(root, message, wparam, lparam),
        // It goes with its root, whoever closes every window of the thread.
        _ if message == WM_CLOSE => 0,
        _ => delivered.by_default(),
    }
}
