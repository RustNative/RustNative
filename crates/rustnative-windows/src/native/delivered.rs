//! What Windows hands a window procedure, and its default handling.

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::DefWindowProcW;

/// A message as Windows delivered it to the window procedure that is running.
///
/// The default handling of a message follows the pointers some messages
/// carry, so it is sound for a message as it was delivered and for no other:
/// that is what having one of these says. A procedure gets it by reference
/// ([`guarded_proc`](super::message_loop::guarded_proc)), so work postponed
/// until after the procedure, when those pointers are stale, cannot keep it.
pub(crate) struct Delivered {
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
}

impl Delivered {
    /// # Safety
    ///
    /// The four are the arguments of a window procedure that is running, as
    /// Windows passed them, and the value is dropped before it returns.
    pub(crate) unsafe fn new(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Self {
        Self { hwnd, message, wparam, lparam }
    }

    /// The four arguments.
    pub(crate) fn parts(&self) -> (HWND, u32, WPARAM, LPARAM) {
        (self.hwnd, self.message, self.wparam, self.lparam)
    }

    /// What Windows does with the message by default.
    pub(crate) fn by_default(&self) -> LRESULT {
        // SAFETY: a message as it was delivered, to the procedure that is
        // still running (`Self::new`); every message has a default handling.
        unsafe { DefWindowProcW(self.hwnd, self.message, self.wparam, self.lparam) }
    }
}
