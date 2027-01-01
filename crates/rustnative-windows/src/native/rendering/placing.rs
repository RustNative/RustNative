//! Moving many windows at once.
//!
//! Moving one window that is shown takes Windows most of a millisecond, as
//! it works out what each of its neighbours covers and moves the picture. The
//! rare scroll that moves a content host's base (see [`super::scrolling`])
//! moves every window in it, and so two thousand rows stood still for a
//! second and more. With the drawing held back and all of them in one call it
//! is about ten milliseconds. Another order is cheaper in one call, too, with
//! the drawing as it is: four hundred siblings turned round one by one took
//! half of the whole render.

use rustnative_core::Rect;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
    RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, DeferWindowPos, EndDeferWindowPos, GW_HWNDPREV, SET_WINDOW_POS_FLAGS,
    SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetWindowPos, WM_SETREDRAW,
};

use super::super::util::{is_window, related_window};
use super::super::win32::{best_effort, informational};
use super::native_controls::send;
use super::realization::{is_shown, set_visible};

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
    put_one(std::ptr::null_mut(), hwnd, to, ONLY_PLACE)
}

const ONLY_PLACE: SET_WINDOW_POS_FLAGS = SWP_NOACTIVATE | SWP_NOZORDER;
const ONLY_ORDER: SET_WINDOW_POS_FLAGS = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;

/// Puts `hwnd` behind its sibling `before` and at `to`, as far as `how` does
/// not leave that as it is.
fn put_one(before: HWND, hwnd: HWND, to: Rect, how: SET_WINDOW_POS_FLAGS) -> bool {
    note_order(how);
    // SAFETY: live windows of this thread; or null for `before`, which is
    // `HWND_TOP`, and is not looked at with `SWP_NOZORDER`.
    unsafe { SetWindowPos(hwnd, before, to.x, to.y, to.width, to.height, how) != 0 }
}

#[cfg(test)]
thread_local! {
    /// How often this thread asked Windows for another order of windows.
    pub(crate) static ORDERED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_order(how: SET_WINDOW_POS_FLAGS) {
    ORDERED.set(ORDERED.get() + usize::from(how & SWP_NOZORDER == 0));
}

#[cfg(not(test))]
const fn note_order(_: SET_WINDOW_POS_FLAGS) {}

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
    let none = std::ptr::null_mut();
    let all: Vec<_> = others.iter().map(|(hwnd, to)| (none, *hwnd, *to)).collect();
    let together = put_together(&all, ONLY_PLACE).is_some();
    let moved = together || each(&others);
    each(&long) && moved
}

/// Puts windows of one parent each right behind the sibling before it, or
/// before all of them for `HWND_TOP`, from the first on. Asks nothing for one
/// that is there, and once for all others. Reports whether Windows did.
pub(super) fn put_all_behind(windows: &[(HWND, HWND)]) -> bool {
    let is_there = |before, hwnd| related_window(hwnd, GW_HWNDPREV) == before;
    let mut to_put: Vec<(HWND, HWND, Rect)> = Vec::new();
    for &(before, hwnd) in windows {
        // One that is there does not stay so when the one before it goes.
        if to_put.last().is_some_and(|(_, last, _)| *last == before) || !is_there(before, hwnd) {
            to_put.push((before, hwnd, Rect::default()));
        }
    }
    // Then each that is not there yet by itself: one alone, or all when
    // Windows refused one of them.
    informational(put_together(&to_put, ONLY_ORDER));
    windows.iter().fold(true, |all, &(before, hwnd)| {
        (is_there(before, hwnd) || put_one(before, hwnd, Rect::default(), ONLY_ORDER)) && all
    })
}

/// Shows and hides windows of one parent, in one go.
pub(super) fn show_and_hide(show: &[HWND], hide: &[HWND]) {
    let show = show.iter().map(|hwnd| (*hwnd, true));
    let all: Vec<_> = show.chain(hide.iter().map(|hwnd| (*hwnd, false))).collect();
    informational(defer(all.iter().map(|&(hwnd, shown)| {
        let how = if shown { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
        (std::ptr::null_mut(), hwnd, Rect::default(), how | ONLY_ORDER | SWP_NOZORDER)
    })));
    // Each that is not as it should be by itself: one alone, or all when
    // Windows refused one of them.
    for (hwnd, shown) in all {
        set_visible(hwnd, shown);
    }
}

/// [`put_one`] for windows of one parent, in one go.
fn put_together(windows: &[(HWND, HWND, Rect)], how: SET_WINDOW_POS_FLAGS) -> Option<()> {
    if windows.len() > 1 {
        note_order(how);
    }
    defer(windows.iter().map(|&(before, hwnd, to)| (before, hwnd, to, how)))
}

/// What [`put_one`] does with each of `windows`, in one go: of one parent, and
/// two at least.
fn defer(
    windows: impl ExactSizeIterator<Item = (HWND, HWND, Rect, SET_WINDOW_POS_FLAGS)>,
) -> Option<()> {
    let count = i32::try_from(windows.len()).ok().filter(|count| *count > 1)?;
    // SAFETY: `moves` is always the live structure of the call before, which
    // each call here replaces or uses up. A null one is never passed on:
    // documented, what was gathered is freed then, and is not to be ended.
    // Each window is as in `put_one`.
    unsafe {
        let mut moves = BeginDeferWindowPos(count);
        for (before, hwnd, to, how) in windows {
            if moves.is_null() {
                return None;
            }
            moves = DeferWindowPos(moves, hwnd, before, to.x, to.y, to.width, to.height, how);
        }
        (!moves.is_null() && EndDeferWindowPos(moves) != 0).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GW_CHILD, GW_HWNDNEXT, GetWindow, WINDOW_STYLE, WS_CHILD,
        WS_POPUP, WS_VISIBLE,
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

    /// The windows in `parent`, from the first.
    fn order(parent: HWND) -> Vec<HWND> {
        // SAFETY: a live window, asked for its first child, and that for those
        // behind it.
        let next = |hwnd, which| Some(unsafe { GetWindow(hwnd, which) }).filter(|to| !to.is_null());
        std::iter::successors(next(parent, GW_CHILD), |hwnd| next(*hwnd, GW_HWNDNEXT)).collect()
    }

    /// As one after another would, also when Windows refuses one of them, and
    /// with the place and the size each has, however long.
    #[test]
    fn windows_put_behind_one_another_together_keep_their_places() {
        let parent = window(WS_POPUP, std::ptr::null_mut());
        let all = [0; 5].map(|_| window(WS_CHILD | WS_VISIBLE, parent));
        let [one, two, three, four, five] = all;
        assert!(put(three, Rect::new(3, -40, 30, 50_000)));
        let places = || all.map(|hwnd| window_rect(hwnd).map(|at| (at.left, at.top, at.bottom)));
        let before = places();
        let none = std::ptr::null_mut();
        assert!(put_all_behind(&[(none, five), (five, four), (four, three), (three, two)]));
        assert_eq!(order(parent), [five, four, three, two, one]);
        // `four` is behind `five`, but not once that has gone to the end.
        assert!(put_all_behind(&[(none, one), (two, five), (five, four)]));
        assert_eq!(order(parent), [one, three, two, five, four]);
        assert_eq!(places(), before);
        end(two);
        assert!(!put_all_behind(&[(none, four), (four, two), (four, five)]), "one is gone");
        assert_eq!(order(parent), [four, five, one, three]);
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
