//! Small helpers shared across the native window backend: the current
//! module's `HINSTANCE`, reading a control's text back, and encoding text
//! for Win32's wide-character APIs.

use std::ffi::OsStr;
use std::iter::once;
use std::os::windows::ffi::OsStrExt;

use windows_sys::Win32::Foundation::{HANDLE, HINSTANCE, HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect, ScreenToClient};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetActiveWindow, GetFocus, SetActiveWindow, SetFocus,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GA_ROOT, GET_WINDOW_CMD, GW_OWNER, GetClientRect, GetCursorPos, GetPropW,
    GetWindow, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsChild, IsIconic, IsWindow,
    KillTimer, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW, PostMessageW, PostQuitMessage,
    RemovePropW, SetPropW, WM_APP, WindowFromPoint,
};

use super::context::ancestor;
use super::win32::{best_effort, ignored_by_contract, informational};

pub(crate) fn module_instance() -> HINSTANCE {
    // SAFETY: a null `lpModuleName` is `GetModuleHandleW`'s documented
    // way to retrieve the calling process's own module handle; it takes
    // no other arguments.
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

pub(crate) fn window_text(hwnd: HWND) -> String {
    // SAFETY: `hwnd` is a live HWND supplied by callers, all of which
    // hold it from this renderer's registry or a Win32 callback
    // parameter; `GetWindowTextLengthW` takes no pointer arguments.
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length <= 0 {
        return String::new();
    }

    // `length` was just checked positive above, so this cannot lose a
    // sign; a window's text length also never approaches `usize`'s
    // range on any platform this crate targets.
    #[expect(
        clippy::cast_sign_loss,
        reason = "a window text length is non-negative and far below `usize::MAX`"
    )]
    let mut buffer = vec![0u16; length as usize + 1];
    // A buffer sized from a real `GetWindowTextLengthW` result plus one
    // NUL terminator never approaches `i32::MAX` UTF-16 code units for
    // any window text a real application would ever set.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "the buffer holds one window text plus a terminator, far below `i32::MAX` units"
    )]
    let capacity = buffer.len() as i32;
    // SAFETY: `hwnd` is the same live HWND validated above; `buffer` is
    // sized `length + 1` wide chars, matching `GetWindowTextW`'s
    // documented contract of needing room for the text plus a
    // NUL terminator, and `capacity` (== `buffer.len()`) is passed as
    // the exact capacity so the call cannot write past it.
    let copied = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), capacity) };
    // `GetWindowTextW` documents its return value as the number of
    // characters copied, never negative, and never more than `capacity`
    // (== `buffer.len()`) was just given as.
    #[expect(
        clippy::cast_sign_loss,
        reason = "the copied count is non-negative and at most the capacity given"
    )]
    let copied_len = copied as usize;
    String::from_utf16_lossy(&buffer[..copied_len])
}

// What a window handle may be asked whatever it is: Win32 checks the handle
// of each of these and fails for one that is null, stale, or foreign, so none
// has an obligation for its caller to keep. What a failure means is still the
// caller's to say (`native::win32`).

/// Whether `hwnd` is a window that exists now.
pub(crate) fn is_window(hwnd: HWND) -> bool {
    // SAFETY: any handle value may be asked about.
    unsafe { IsWindow(hwnd) != 0 }
}

/// Whether `hwnd` is reduced to its button on the taskbar. Windows says then
/// that it has no size, and is far off the screen.
pub(crate) fn is_minimized(hwnd: HWND) -> bool {
    // SAFETY: any handle value may be asked about.
    unsafe { IsIconic(hwnd) != 0 }
}

/// Whether `hwnd`, of `size`, has no room because the window it is in is
/// minimized: a child of it, which is itself never minimized, or the window.
pub(crate) fn is_empty_in_minimized(hwnd: HWND, (width, height): (i32, i32)) -> bool {
    (width <= 0 || height <= 0) && is_minimized(ancestor(hwnd, GA_ROOT))
}

/// The window of this thread that has the keyboard; null when none has.
pub(crate) fn focused_window() -> HWND {
    // SAFETY: `GetFocus` takes no arguments.
    unsafe { GetFocus() }
}

/// The window that is `which` to `hwnd`; null where there is none.
pub(crate) fn related_window(hwnd: HWND, which: GET_WINDOW_CMD) -> HWND {
    // SAFETY: any handle value; one that is none is answered with null.
    unsafe { GetWindow(hwnd, which) }
}

/// The window that `hwnd` is over, as a dialog is; null for one over nothing.
pub(crate) fn owner_of(hwnd: HWND) -> HWND {
    related_window(hwnd, GW_OWNER)
}

/// The window of this thread that is active; null when none is.
pub(crate) fn active_window() -> HWND {
    // SAFETY: `GetActiveWindow` takes no arguments.
    unsafe { GetActiveWindow() }
}

/// Makes `hwnd`, a top-level window of this thread, the active one. Where this
/// program is in front, `hwnd` is then. Where it is not, it stays so, but
/// `hwnd` may come above another program's window that was between it and the
/// window that was active (measured where no desktop is shown).
pub(crate) fn activate_window(hwnd: HWND) {
    // SAFETY: any handle value; it answers the window that was active.
    informational(unsafe { SetActiveWindow(hwnd) });
}

/// Gives the keyboard to `hwnd`, or to nothing where that is null.
pub(crate) fn focus_window(hwnd: HWND) {
    // SAFETY: any handle value; it answers the window that had the keyboard.
    informational(unsafe { SetFocus(hwnd) });
}

/// Puts `message`, which carries nothing, in the queue of `hwnd`'s thread,
/// from any thread. Returns whether it is there.
pub(crate) fn post(hwnd: HWND, message: u32) -> bool {
    post_number(hwnd, message, 0)
}

/// As [`post`], for a message of ours that carries a `number`.
pub(crate) fn post_number(hwnd: HWND, message: u32, number: usize) -> bool {
    debug_assert!(number == 0 || message >= WM_APP, "{message:#x} is not ours");
    // SAFETY: any handle value, also of a window that is gone: then it fails.
    // The parameters are 0 but for a number in a message of ours, so whoever
    // handles it finds no pointer in them but null.
    unsafe { PostMessageW(hwnd, message, number, 0) != 0 }
}

/// Those of `windows` that are inside `root`, at any depth.
pub(crate) fn within(root: HWND, windows: impl Iterator<Item = isize>) -> Vec<isize> {
    // SAFETY: `IsChild` accepts any handle values.
    windows.filter(|hwnd| unsafe { IsChild(root, *hwnd as HWND) } != 0).collect()
}

/// `hwnd`'s client area, from its own origin.
pub(crate) fn client_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    // SAFETY: any handle value, and a writable `RECT`.
    (unsafe { GetClientRect(hwnd, &raw mut rect) } != 0).then_some(rect)
}

/// `hwnd` with its frame, on the screen.
pub(crate) fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    // SAFETY: any handle value, and a writable `RECT`.
    (unsafe { GetWindowRect(hwnd, &raw mut rect) } != 0).then_some(rect)
}

/// A point of the screen in `hwnd`'s client coordinates.
pub(crate) fn screen_to_client(hwnd: HWND, mut point: POINT) -> Option<POINT> {
    // SAFETY: any handle value, and a writable `POINT`.
    (unsafe { ScreenToClient(hwnd, &raw mut point) } != 0).then_some(point)
}

/// A point of `hwnd`'s client area on the screen.
pub(crate) fn client_to_screen(hwnd: HWND, mut point: POINT) -> Option<POINT> {
    // SAFETY: any handle value, and a writable `POINT`.
    (unsafe { ClientToScreen(hwnd, &raw mut point) } != 0).then_some(point)
}

#[cfg(test)]
thread_local! {
    /// Where the mouse is for this thread, as a test states it instead of
    /// moving the person's.
    pub(crate) static CURSOR: std::cell::Cell<Option<POINT>> = const { std::cell::Cell::new(None) };
}

/// Where the mouse is, unless another desktop has it.
pub(crate) fn cursor_position() -> Option<POINT> {
    #[cfg(test)]
    if let Some(stated) = CURSOR.get() {
        return Some(stated);
    }
    let mut point = POINT::default();
    // SAFETY: a writable `POINT`.
    (unsafe { GetCursorPos(&raw mut point) } != 0).then_some(point)
}

/// The window that is seen at `point` of the screen, whoever's it is; null
/// when none is.
pub(crate) fn window_seen_at(point: POINT) -> HWND {
    // SAFETY: a plain `POINT`.
    let seen = unsafe { WindowFromPoint(point) };
    #[cfg(test)]
    let seen = super::test_sight::unless_covered(seen, point);
    seen
}

/// Has all of `hwnd` painted again, its background too with `erase`.
/// Returns whether it will be.
pub(crate) fn invalidate(hwnd: HWND, erase: bool) -> bool {
    // SAFETY: any handle value (null repaints the whole desktop, which is
    // harmless); a null rectangle is the whole client area.
    unsafe { InvalidateRect(hwnd, std::ptr::null(), i32::from(erase)) != 0 }
}

/// Whether the person can use `hwnd`.
pub(crate) fn enable_window(hwnd: HWND, enabled: bool) {
    // SAFETY: any handle value; it answers whether the window was disabled.
    ignored_by_contract(unsafe { EnableWindow(hwnd, i32::from(enabled)) });
}

/// Kills timer `timer` of `hwnd`, or of this thread's when that is null. One
/// that is not set is none.
pub(crate) fn kill_timer(hwnd: HWND, timer: usize) {
    // SAFETY: any handle value, and any number.
    ignored_by_contract(unsafe { KillTimer(hwnd, timer) });
}

/// Destroys `hwnd`, a window of this thread, and what is inside it. Returns
/// whether it did.
pub(crate) fn destroy_window(hwnd: HWND) -> bool {
    // SAFETY: any handle value: one that is null, stale or another thread's
    // makes it fail.
    unsafe { DestroyWindow(hwnd) != 0 }
}

/// Has this thread's message loop end with `code` once its queue is empty.
pub(crate) fn post_quit(code: i32) {
    // SAFETY: a number.
    unsafe { PostQuitMessage(code) };
}

/// Keeps a number on a window under `name` (`SetPropW`), or takes it away.
/// It is kept as `value + 1`, so that no property (a null handle) is none.
/// Whoever keeps one takes it away before the window is gone.
pub(crate) fn set_property(hwnd: HWND, name: &str, value: Option<usize>) {
    let key = wide(name);
    match value {
        // SAFETY: `key` is NUL-terminated and outlives the call, which answers
        // 0 for a window that is gone; the handle is a number, never
        // dereferenced by Windows or by us.
        Some(value) => best_effort(
            unsafe { SetPropW(hwnd, key.as_ptr(), (value + 1) as HANDLE) } != 0,
            "SetPropW",
            "the window keeps its previous border, shape or inset",
        ),
        // SAFETY: as above; taking an absent property away does nothing.
        None => informational(unsafe { RemovePropW(hwnd, key.as_ptr()) }),
    }
}

/// What [`set_property`] keeps on `hwnd` under `name`.
pub(crate) fn property(hwnd: HWND, name: &str) -> Option<usize> {
    let key = wide(name);
    // SAFETY: as in [`set_property`].
    let value = unsafe { GetPropW(hwnd, key.as_ptr()) } as usize;
    value.checked_sub(1)
}

pub(crate) fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(once(0)).collect()
}

/// Shows an error in a message box and returns once it is closed: whether it
/// could be shown. Nothing closes it but a person ([`super::single_instance`]
/// has one that nobody needs to be there for).
pub(crate) fn error_box(owner: HWND, text: &str, title: &str) -> bool {
    let (text, title) = (wide(text), wide(title));
    // One that belongs to no window would otherwise open behind the others.
    let front = if owner.is_null() { MB_SETFOREGROUND } else { 0 };
    let style = MB_OK | MB_ICONERROR | front;
    // SAFETY: both strings are NUL-terminated wide buffers alive for the
    // call; a stale or null owner is accepted.
    unsafe { MessageBoxW(owner, text.as_ptr(), title.as_ptr(), style) != 0 }
}

/// Extracts the low 16 bits of a packed Win32 message parameter — the
/// `LOWORD` macro from `windows.h`. Several window messages this crate
/// handles (`WM_SIZE`, `WM_COMMAND`, `WM_MOUSEWHEEL`, ...) pack two
/// logical 16-bit fields into one pointer-sized `WPARAM`/`LPARAM`, and
/// document that only the low 32 bits are ever meaningful for these
/// specific messages — this helper is only ever called on that
/// documented basis, not as a general-purpose truncation.
pub(crate) fn loword(value: usize) -> u16 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "masked to 16 bits first: this is the `LOWORD` macro"
    )]
    let word = (value & 0xffff) as u16;
    word
}

/// The `HIWORD` macro from `windows.h` — see [`loword`].
pub(crate) fn hiword(value: usize) -> u16 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "masked to 16 bits first: this is the `HIWORD` macro"
    )]
    let word = ((value >> 16) & 0xffff) as u16;
    word
}

/// [`loword`] for a signed `LPARAM`. The sign-to-unsigned reinterpretation
/// this performs is exactly what `windows.h`'s `LOWORD`/`GET_X_LPARAM`-style
/// macros do in C (a plain bit-reinterpretation of the same pointer-sized
/// storage, not a value-preserving numeric conversion) — callers that need
/// a signed logical field back (e.g. `WM_MOVE`'s coordinates, which can be
/// negative on a multi-monitor setup) reinterpret this function's `u16`
/// result as `i16` themselves, exactly as the C macros' typical call sites
/// do.
pub(crate) fn loword_signed(value: isize) -> u16 {
    #[expect(
        clippy::cast_sign_loss,
        reason = "reinterpreting the bits of a signed `LPARAM` is what `LOWORD` does"
    )]
    let bits = value as usize;
    loword(bits)
}

/// [`hiword`] for a signed `LPARAM` — see [`loword_signed`].
pub(crate) fn hiword_signed(value: isize) -> u16 {
    #[expect(
        clippy::cast_sign_loss,
        reason = "reinterpreting the bits of a signed `LPARAM` is what `HIWORD` does"
    )]
    let bits = value as usize;
    hiword(bits)
}
