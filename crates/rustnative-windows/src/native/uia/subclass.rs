//! `WM_GETOBJECT` for the system controls this crate creates.
//!
//! `BUTTON`, `EDIT`, and `STATIC` run the system's own window procedures,
//! which answer UI Automation with nothing but their default proxy. A
//! comctl32 subclass puts this crate's procedure in front of theirs for
//! exactly one message; everything else goes straight through
//! `DefSubclassProc`, so the control behaves exactly as before.

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_GETOBJECT, WM_NCDESTROY};

use super::super::win32::best_effort;

/// The node kinds whose system control is subclassed to answer
/// `WM_GETOBJECT` with this crate's provider.
///
/// Once a control's window answers, UI Automation stops consulting the
/// system's own proxy for it, so every pattern that proxy offered must come
/// from this crate's provider instead (`patterns::promised`; the table test
/// in `uia_kinds_integration.rs` asks a real client for each). A tab bar is not
/// answered for: its tabs are items of the system's proxy, which this
/// provider does not reproduce.
pub(crate) const fn answers_for(kind: rustnative_core::NodeKind) -> bool {
    use rustnative_core::NodeKind;
    matches!(kind, NodeKind::Label | NodeKind::Button | NodeKind::TextInput)
}

/// This crate's subclass id (any value unique among subclasses on the same
/// window works; this spells "UIA").
const SUBCLASS_ID: usize = 0x0055_4941;

/// Installs the `WM_GETOBJECT` hook on a system control. Best effort: a
/// control whose subclass cannot be installed keeps its native proxy.
pub(crate) fn install(hwnd: HWND) {
    // SAFETY: `hwnd` is a live control this thread just created;
    // `subclass_proc` has the signature `SetWindowSubclass` requires and
    // outlives the window (it is a function item).
    let installed = unsafe { SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, 0) } != 0;
    best_effort(installed, "SetWindowSubclass", "the control keeps its native accessibility only");
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    super::super::message_loop::guarded(
        "uia subclass_proc",
        hwnd,
        // SAFETY: forwards the message unchanged to the next procedure in
        // the subclass chain, as a subclass procedure must.
        || unsafe { DefSubclassProc(hwnd, message, wparam, lparam) },
        || subclass_proc_impl(hwnd, message, wparam, lparam),
    )
}

fn subclass_proc_impl(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = if message == WM_GETOBJECT {
        super::get_object(
            hwnd,
            windows::Win32::Foundation::WPARAM(wparam),
            windows::Win32::Foundation::LPARAM(lparam),
        )
        .map(|result| result.0)
    } else {
        None
    };
    if message == WM_NCDESTROY {
        // SAFETY: removes exactly the subclass `install` added, from its own
        // window, during that window's final message, as documented.
        let removed = unsafe { RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID) } != 0;
        best_effort(removed, "RemoveWindowSubclass(uia)", "the window is gone after this");
    }
    handled.unwrap_or_else(|| {
        // SAFETY: forwards the message unchanged to the next procedure in
        // the subclass chain, as a subclass procedure must.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    })
}
