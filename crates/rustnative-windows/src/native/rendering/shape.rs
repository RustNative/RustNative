//! A container's border and corner radius — the two approximated rows of
//! the Windows style capability table (`rustnative_style::WINDOWS`).
//!
//! A container is a plain child window this backend paints itself, so it
//! can draw a one-pixel border in the resolved border colour and be clipped
//! to a rounded window region. A native control keeps its system border
//! and shape: drawing either would mean owner-drawing it, which 2.14's
//! fourth rule forbids.
//!
//! Nobody sees that border yet: the container's content host lies over all of
//! the window it is drawn in. That is owed (OWED.md).
//!
//! Both values live in window properties (`SetPropW`), read back by the
//! container's own `WM_ERASEBKGND` and `WM_SIZE`, which cannot reach the
//! renderer; the container removes them at `WM_NCDESTROY`.
//!
//! So does where the whole container lies, if its window is a part of it
//! ([`box_of`]): the border and the corners are the container's, and so is
//! every place in it that anybody is told.

use rustnative_core::Rect;
use windows_sys::Win32::Foundation::{COLORREF, HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, DeleteObject, FrameRect, GDI_REGION_TYPE, GetWindowRgnBox, HDC, HRGN,
    RGN_ERROR, SetWindowRgn,
};

use super::super::util::{client_rect, invalidate, property, set_property};
use super::styling::dc_brush;
use crate::native::win32::{best_effort, informational};

const BORDER: &str = "RustNative.Border";
const RADIUS: &str = "RustNative.Radius";
/// How much of the container's start its window leaves out, and how large all
/// of it is, in device pixels.
const BOX: [&str; 4] =
    ["RustNative.CutLeft", "RustNative.CutTop", "RustNative.Width", "RustNative.Height"];

/// Records that the container on `hwnd` lies at `all`, and its window at
/// `window`, both from one place; and reports whether its window is another
/// part of it now.
pub(crate) fn set_box(hwnd: HWND, all: Rect, window: Rect) -> bool {
    let (left, top) = (window.x.saturating_sub(all.x), window.y.saturating_sub(all.y));
    let cut = [left, top, all.width, all.height];
    let cut = cut.map(|length| usize::try_from(length).unwrap_or(0));
    let kept = (all != window).then_some(cut);
    let before = property(hwnd, BOX[0]);
    if kept.is_none() && before.is_none() {
        return false;
    }
    let mut changed = false;
    for (axis, name) in BOX.into_iter().enumerate() {
        let value = kept.map(|cut| cut[axis]);
        if property(hwnd, name) != value {
            set_property(hwnd, name, value);
            changed = true;
        }
    }
    changed
}

/// Where the node on `hwnd` lies, in the window's own coordinates: at its
/// client area, or, for a container that is longer than a window reaches,
/// before that and past it. The one place that knows which part of it the
/// window is: a place in a node is counted from here.
pub(crate) fn box_of(hwnd: HWND) -> Option<RECT> {
    cut_box(hwnd).or_else(|| client_rect(hwnd))
}

/// [`box_of`], of a container whose window is a part of it alone.
pub(crate) fn cut_box(hwnd: HWND) -> Option<RECT> {
    let length = |name| property(hwnd, name).and_then(|length| i32::try_from(length).ok());
    let [Some(left), Some(top), Some(width), Some(height)] = BOX.map(length) else {
        return None;
    };
    Some(RECT { left: -left, top: -top, right: width - left, bottom: height - top })
}

/// Draws the border and the corners again, whose place in the window
/// [`set_box`] changed.
pub(crate) fn redraw(hwnd: HWND) {
    if property(hwnd, RADIUS).is_some() {
        apply_region(hwnd);
    }
    let drawn = invalidate(hwnd, true);
    best_effort(drawn, "InvalidateRect", "a border shows where it was until the next paint");
}

/// Records a container's resolved border colour and radius, and applies
/// the radius to its current size.
pub(crate) fn set_shape(hwnd: HWND, border: Option<COLORREF>, radius: u16) {
    set_property(hwnd, BORDER, border.map(|color| color as usize));
    // The radius is logical; the region is cut in device pixels.
    let radius = crate::native::dpi::to_device(i32::from(radius), crate::native::dpi::dpi_of(hwnd));
    set_property(hwnd, RADIUS, usize::try_from(radius).ok().filter(|radius| *radius > 0));
    apply_region(hwnd);
}

/// Clips the container to its rounded rectangle, at its current size, or
/// removes the clip it had while its corners were round. Called again on
/// every `WM_SIZE`, where most containers have neither: Windows is asked for
/// nothing then, as it draws the whole window again each time it is.
pub(crate) fn apply_region(hwnd: HWND) {
    let radius = property(hwnd, RADIUS).and_then(|radius| i32::try_from(radius).ok());
    let region = match radius {
        Some(radius) => {
            let Some(all) = box_of(hwnd) else { return };
            let diameter = radius.saturating_mul(2);
            // SAFETY: plain integer arguments; a null result (GDI handle
            // exhaustion) is handled below by leaving the window unclipped.
            unsafe {
                CreateRoundRectRgn(
                    all.left,
                    all.top,
                    all.right.saturating_add(1),
                    all.bottom.saturating_add(1),
                    diameter,
                    diameter,
                )
            }
        }
        None if region_kind(hwnd) != RGN_ERROR => std::ptr::null_mut(),
        None => return,
    };
    if radius.is_some() && region.is_null() {
        return;
    }
    clip(hwnd, region);
}

/// What kind of region `hwnd` has: `RGN_ERROR` is none. Windows is asked, so
/// that there is no second account of it to keep: a region it refused was
/// never there.
pub(crate) fn region_kind(hwnd: HWND) -> GDI_REGION_TYPE {
    let mut bounds = RECT::default();
    // SAFETY: `bounds` is an exclusively borrowed `RECT`; a window that is
    // gone, as one without a region, is answered with an error.
    unsafe { GetWindowRgnBox(hwnd, &raw mut bounds) }
}

#[cfg(test)]
thread_local! {
    /// How often this thread gave a window a region, or took its region away.
    pub(crate) static CLIPPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Clips `hwnd` to `region`, or removes its clip when that is null. A
/// region the window does not take is freed here.
fn clip(hwnd: HWND, region: HRGN) {
    #[cfg(test)]
    CLIPPED.set(CLIPPED.get() + 1);
    // SAFETY: `SetWindowRgn` answers 0 for a window that is gone; `region`
    // is null (remove the clip) or the caller's own, whose ownership passes
    // to the system on success — it must not be used or freed afterwards,
    // and it is not.
    let applied = unsafe { SetWindowRgn(hwnd, region, 1) } != 0;
    if !applied && !region.is_null() {
        // SAFETY: refused, so still this function's to free (L6-F27).
        informational(unsafe { DeleteObject(region) });
    }
    best_effort(applied, "SetWindowRgn", "the container keeps its previous shape");
}

/// Draws the container's border, if it has one, over the background just
/// erased into `hdc`.
pub(crate) fn paint_border(hwnd: HWND, hdc: HDC) {
    let Some(color) = property(hwnd, BORDER).and_then(|color| COLORREF::try_from(color).ok())
    else {
        return;
    };
    let Some(all) = box_of(hwnd) else { return };
    let brush = dc_brush(hdc, color);
    // SAFETY: `hdc` is the erase DC Windows passed for this message;
    // `all` is a rectangle of its window; `brush` is the system's own.
    let framed = unsafe { FrameRect(hdc, &raw const all, brush) } != 0;
    best_effort(framed, "FrameRect", "the border is missing for one frame");
}

/// The container's recorded border colour, if any.
#[cfg(test)]
pub(crate) fn border_of(hwnd: HWND) -> Option<COLORREF> {
    property(hwnd, BORDER).and_then(|color| COLORREF::try_from(color).ok())
}

/// Removes the properties before the window is destroyed, as `SetPropW`
/// requires.
pub(crate) fn forget(hwnd: HWND) {
    set_property(hwnd, BORDER, None);
    set_property(hwnd, RADIUS, None);
    for name in BOX {
        set_property(hwnd, name, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // L6-F27: a refused region is still this process's, which may have ten
    // thousand GDI objects.
    #[test]
    fn a_region_a_window_refuses_is_freed() {
        use windows_sys::Win32::System::Threading::{
            GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources,
        };
        let _exclusive = crate::native::harness::exclusive();
        // SAFETY: this process's pseudo-handle and a documented flag.
        let objects = || unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        let before = objects();
        for _ in 0..2_000 {
            // SAFETY: plain integer arguments.
            let region = unsafe { CreateRoundRectRgn(0, 0, 20, 20, 8, 8) };
            assert!(!region.is_null());
            // No window at all refuses every region.
            clip(std::ptr::null_mut(), region);
        }
        // Other tests create and free a few at the same time.
        let grown = objects().saturating_sub(before);
        assert!(grown < 1_000, "{grown} more GDI objects after 2000 refused regions");
    }
}
