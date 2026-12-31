//! Moving many windows at once.
//!
//! Moving one window that is shown takes Windows most of a millisecond, as
//! it works out what each of its neighbours covers and moves the picture. The
//! rare scroll that moves a content host's base (see [`super::scrolling`])
//! moves every window in it, and so two thousand rows stood still for a
//! second and more. With the drawing held back and all of them in one call it
//! is about ten milliseconds.

use rustnative_core::Rect;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
    RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, DeferWindowPos, EndDeferWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
    SetWindowPos, WM_SETREDRAW,
};

use super::super::util::is_window;
use super::super::win32::{best_effort, informational};
use super::native_controls::send;
use super::realization::is_shown;

/// While it lives, `hwnd` and what is in it are not drawn; then all of it is,
/// once.
#[derive(Debug)]
pub(super) struct HeldDrawing(Option<HWND>);

impl HeldDrawing {
    /// Of a window that is hidden there is nothing to hold, and it stays
    /// hidden: `WM_SETREDRAW` is the same bit, and would show it.
    pub(super) fn of(hwnd: HWND) -> Self {
        let held = is_shown(hwnd).then_some(hwnd);
        if let Some(hwnd) = held {
            set_redraw(hwnd, false);
        }
        Self(held)
    }
}

impl Drop for HeldDrawing {
    fn drop(&mut self) {
        // It may have been destroyed since.
        let there = |hwnd: &HWND| is_window(*hwnd);
        let Some(hwnd) = self.0.filter(there) else { return };
        set_redraw(hwnd, true);
        // With the frames: a field's border and scroll bar moved undrawn, too.
        let how = RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN;
        // SAFETY: `hwnd` is a live window of the renderer's registry; a null
        // rectangle and a null region are its whole client area.
        let asked = unsafe { RedrawWindow(hwnd, std::ptr::null(), std::ptr::null_mut(), how) } != 0;
        best_effort(asked, "RedrawWindow", "what was scrolled is drawn at the next paint");
    }
}

fn set_redraw(hwnd: HWND, on: bool) {
    informational(send(hwnd, WM_SETREDRAW, usize::from(on), 0));
}

/// Moves `hwnd` to `to`, in its parent's client area, leaving its place among
/// its neighbours. Reports whether Windows did.
pub(crate) fn put(hwnd: HWND, to: Rect) -> bool {
    let (none, only) = (std::ptr::null_mut(), SWP_NOACTIVATE | SWP_NOZORDER);
    // SAFETY: `hwnd` is a live window of this thread; a null
    // `hWndInsertAfter` with `SWP_NOZORDER` leaves z-order untouched, per its
    // documented contract.
    unsafe { SetWindowPos(hwnd, none, to.x, to.y, to.width, to.height, only) != 0 }
}

/// Moves windows of one parent, as [`put`] does each, in one go.
pub(super) fn put_all(windows: &[(HWND, Rect)]) -> bool {
    let each = |windows: &[(HWND, Rect)]| {
        windows.iter().fold(true, |all, (hwnd, to)| put(*hwnd, *to) && all)
    };
    // `DeferWindowPos` cuts a size at 32 767, and `SetWindowPos` does not.
    let (long, others): (Vec<_>, Vec<_>) =
        windows.iter().copied().partition(|(_, to)| to.width.max(to.height) > i32::from(i16::MAX));
    // One that Windows refuses is refused with all the others: then each by
    // itself, so that only that one stays.
    let moved = put_together(&others).is_some() || each(&others);
    each(&long) && moved
}

fn put_together(windows: &[(HWND, Rect)]) -> Option<()> {
    let count = i32::try_from(windows.len()).ok().filter(|count| *count > 1)?;
    let (none, only) = (std::ptr::null_mut(), SWP_NOACTIVATE | SWP_NOZORDER);
    // SAFETY: `moves` is always the live structure of the call before, which
    // each call here replaces or uses up. A null one is never passed on:
    // documented, what was gathered is freed then, and is not to be ended.
    // Each `hwnd` is as in `put`.
    unsafe {
        let mut moves = BeginDeferWindowPos(count);
        for (hwnd, to) in windows {
            if moves.is_null() {
                return None;
            }
            moves = DeferWindowPos(moves, *hwnd, none, to.x, to.y, to.width, to.height, only);
        }
        (!moves.is_null() && EndDeferWindowPos(moves) != 0).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_STYLE, WS_CHILD, WS_POPUP, WS_VISIBLE,
    };

    use super::*;
    use crate::native::util::{wide, window_rect};

    fn window(style: WINDOW_STYLE, parent: HWND) -> HWND {
        let class = wide("STATIC");
        let none = std::ptr::null_mut();
        // SAFETY: a system class; both strings outlive the call.
        let hwnd = unsafe {
            let name = class.as_ptr();
            CreateWindowExW(0, name, name, style, 0, 0, 9, 9, parent, none, none, none)
        };
        assert!(!hwnd.is_null());
        hwnd
    }

    fn end(hwnd: HWND) {
        // SAFETY: a window of this thread, made by the test.
        assert_ne!(unsafe { DestroyWindow(hwnd) }, 0);
    }

    /// Holding the drawing of a window is hiding it, for Windows.
    #[test]
    fn what_was_hidden_is_hidden_after_its_drawing_was_held() {
        let parent = window(WS_POPUP, std::ptr::null_mut());
        for (style, shown) in [(WS_CHILD, false), (WS_CHILD | WS_VISIBLE, true)] {
            let child = window(style, parent);
            let held = HeldDrawing::of(child);
            assert!(!is_shown(child));
            drop(held);
            assert_eq!(is_shown(child), shown);
        }
        end(parent);
    }

    /// Whatever ends the move, the window is drawn again.
    #[test]
    fn a_panic_or_the_end_of_the_window_leaves_nothing_undrawn() {
        let parent = window(WS_POPUP, std::ptr::null_mut());
        let child = window(WS_CHILD | WS_VISIBLE, parent);
        let ended = std::panic::catch_unwind(|| {
            let _held = HeldDrawing::of(child);
            assert!(is_shown(child), "it is held, so this ends the test's closure");
        });
        assert!(ended.is_err());
        assert!(is_shown(child), "after a panic");
        crate::native::win32::failures();
        let held = HeldDrawing::of(child);
        end(child);
        drop(held);
        assert!(crate::native::win32::failures().is_empty(), "a window that is gone is let be");
        end(parent);
    }

    /// The call that moves many cuts a size that the one for one window keeps.
    #[test]
    fn a_long_window_is_as_long_among_others() {
        let parent = window(WS_POPUP, std::ptr::null_mut());
        let [one, long, other] = [0; 3].map(|_| window(WS_CHILD | WS_VISIBLE, parent));
        let to = |height| Rect::new(0, -100, 30, height);
        assert!(put_all(&[(one, to(40)), (long, to(50_000)), (other, to(32_767))]));
        let heights = [one, long, other].map(|hwnd| {
            let at = window_rect(hwnd).unwrap();
            at.bottom - at.top
        });
        assert_eq!(heights, [40, 50_000, 32_767]);
        end(parent);
    }

    /// Windows moves all that it is given at once, or nothing.
    #[test]
    fn a_window_that_is_gone_keeps_no_other_where_it_was() {
        let parent = window(WS_POPUP, std::ptr::null_mut());
        let [one, gone, other] = [0; 3].map(|_| window(WS_CHILD | WS_VISIBLE, parent));
        let place = |hwnd| {
            let (at, from) = (window_rect(hwnd).unwrap(), window_rect(parent).unwrap());
            Rect::new(
                at.left - from.left,
                at.top - from.top,
                at.right - at.left,
                at.bottom - at.top,
            )
        };
        let to = Rect::new(20, -40_000, 30, 40);
        assert!(put_all(&[(one, to), (gone, to), (other, to)]));
        // As far as 16 bits go, as one by one.
        assert_eq!([one, gone, other].map(place), [Rect::new(20, -32_768, 30, 40); 3]);
        end(gone);
        let to = Rect::new(5, 6, 7, 8);
        assert!(!put_all(&[(one, to), (gone, to), (other, to)]), "it says that one was not moved");
        assert_eq!([one, other].map(place), [to; 2]);
        end(parent);
    }
}
