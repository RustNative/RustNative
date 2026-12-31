//! Per-monitor DPI: the boundary between the core's logical pixels and the
//! device pixels Win32 addresses (`PLAN.md` Milestone 69, "Scale").
//!
//! The application manifest declares per-monitor V2 awareness, so Windows
//! hands this process device pixels and never stretches its windows. Layout
//! therefore runs in logical pixels — a 96-DPI pixel, the unit of every
//! `Size`, `Rect`, `EdgeInsets`, and style length — and this module converts
//! at the boundary, once per value:
//!
//! - geometry going *to* Win32 (window and control rectangles, scroll
//!   offsets, window regions) is multiplied by the window's scale;
//! - geometry coming *from* Win32 (client sizes, pointer positions, text
//!   measurements) is divided by it;
//! - fonts are created at their logical size times the scale (and the
//!   person's text scale), so text is as large as the layout made room for.
//!
//! A window's scale is its DPI over 96, read from `GetDpiForWindow` and
//! followed through `WM_DPICHANGED`. Rectangles convert their *edges* rather
//! than their origin and size separately, so neighbours that touch in
//! logical pixels still touch on screen at a fractional scale.

use rustnative_core::{NodeId, Point, Rect};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;

use super::rendering::Renderer;
use super::rendering::shape::{box_of, cut_box};
use super::util::{client_to_screen, screen_to_client};

/// The baseline DPI a logical pixel is defined at.
pub(crate) const BASELINE_DPI: u32 = 96;

#[cfg(test)]
thread_local! {
    /// A scale tests impose on every window of this thread, so geometry at
    /// 150 % is exercised on a machine at 96 DPI.
    static FORCED: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// Makes every window on this thread report `dpi` until the guard drops.
#[cfg(test)]
pub(crate) fn force_dpi(dpi: u32) -> ForcedDpi {
    FORCED.with(|forced| forced.set(Some(dpi)));
    ForcedDpi
}

/// Restores the real DPI when dropped.
#[cfg(test)]
pub(crate) struct ForcedDpi;

#[cfg(test)]
impl Drop for ForcedDpi {
    fn drop(&mut self) {
        FORCED.with(|forced| forced.set(None));
    }
}

/// `window`'s DPI (96 when it cannot be read).
pub(crate) fn dpi_of(window: HWND) -> u32 {
    #[cfg(test)]
    if let Some(dpi) = FORCED.with(std::cell::Cell::get) {
        return dpi;
    }
    if window.is_null() {
        return BASELINE_DPI;
    }
    // SAFETY: `GetDpiForWindow` takes a window handle by value and returns
    // 0 for one that is not a window, which is handled below.
    let dpi = unsafe { GetDpiForWindow(window) };
    if dpi == 0 { BASELINE_DPI } else { dpi }
}

/// The system DPI — the primary monitor's — which a window opens at before
/// it knows its own.
pub(crate) fn system_dpi() -> u32 {
    #[cfg(test)]
    if let Some(dpi) = FORCED.with(std::cell::Cell::get) {
        return dpi;
    }
    // SAFETY: no preconditions.
    let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() };
    if dpi == 0 { BASELINE_DPI } else { dpi }
}

/// The scale a DPI stands for: device pixels per logical pixel. A DPI of 0
/// (not yet known) is the baseline.
#[must_use]
pub(crate) fn scale(dpi: u32) -> f64 {
    if dpi == 0 { 1.0 } else { f64::from(dpi) / f64::from(BASELINE_DPI) }
}

/// A whole number, within `i32`'s range.
fn whole(value: f64) -> i32 {
    #[allow(clippy::cast_possible_truncation, reason = "clamped to i32's range before the cast")]
    let whole = value.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    whole
}

/// Rounds half away from zero into `i32`'s range.
fn round(value: f64) -> i32 {
    whole(value.round())
}

/// A logical length in device pixels.
#[must_use]
pub(crate) fn to_device(value: i32, dpi: u32) -> i32 {
    if dpi == BASELINE_DPI || dpi == 0 {
        return value;
    }
    round(f64::from(value) * scale(dpi))
}

/// A device length in logical pixels.
#[must_use]
pub(crate) fn to_logical(value: i32, dpi: u32) -> i32 {
    if dpi == BASELINE_DPI || dpi == 0 {
        return value;
    }
    round(f64::from(value) / scale(dpi))
}

/// A device length in logical pixels, rounded up — for a measurement, so
/// what was measured never ends up clipped by a pixel.
#[must_use]
pub(crate) fn to_logical_ceil(value: i32, dpi: u32) -> i32 {
    if dpi == BASELINE_DPI || dpi == 0 {
        return value;
    }
    #[allow(clippy::cast_possible_truncation, reason = "clamped to i32's range before the cast")]
    let rounded = (f64::from(value) / scale(dpi))
        .ceil()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    rounded
}

/// A logical rectangle in device pixels, converting its edges so that
/// rectangles which touch still touch. Half a device pixel is rounded up on
/// both sides of zero, so that a rectangle moved by a whole number of device
/// pixels is the same one there: what is scrolled is counted from places that
/// move (`rendering/scrolling.rs`).
#[must_use]
pub(crate) fn rect_to_device(rect: Rect, dpi: u32) -> Rect {
    if dpi == BASELINE_DPI || dpi == 0 {
        return rect;
    }
    let edge = |value: i32| whole((f64::from(value) * scale(dpi) + 0.5).floor());
    let left = edge(rect.x);
    let top = edge(rect.y);
    let right = edge(rect.x.saturating_add(rect.width));
    let bottom = edge(rect.y.saturating_add(rect.height));
    Rect::new(left, top, right.saturating_sub(left), bottom.saturating_sub(top))
}

/// `screen`, a point of the screen as Win32 gives it, in `node`'s own
/// logical coordinates: the space its draw list, its hit regions, and its
/// virtual elements are in. The only way from one to the other, as a site
/// that converted for itself forgot the scale (drops and UI Automation did).
pub(crate) fn node_point(renderer: &Renderer, node: NodeId, screen: POINT) -> Option<Point> {
    let hwnd = renderer.registry.get(node)?.hwnd();
    let (point, all) = (screen_to_client(hwnd, screen)?, box_of(hwnd)?);
    let dpi = renderer.scale_dpi();
    let (x, y) = (point.x.saturating_sub(all.left), point.y.saturating_sub(all.top));
    Some(Point::new(to_logical(x, dpi), to_logical(y, dpi)))
}

/// `area` of `node`, in its own logical coordinates, as device pixels in those
/// of its window, which may be a part of it (`rendering::shape::box_of`).
pub(crate) fn in_window(renderer: &Renderer, node: NodeId, area: Rect) -> Option<Rect> {
    let all = box_of(renderer.registry.get(node)?.hwnd())?;
    let area = rect_to_device(area, renderer.scale_dpi());
    let (x, y) = (area.x.saturating_add(all.left), area.y.saturating_add(all.top));
    Some(Rect::new(x, y, area.width, area.height))
}

/// The way back: `area` of `node` as device pixels on the screen. In a
/// mirrored window the corners change sides, so both are converted.
pub(crate) fn on_screen(renderer: &Renderer, node: NodeId, area: Rect) -> Option<Rect> {
    screen_rect(renderer.registry.get(node)?.hwnd(), in_window(renderer, node, area)?)
}

/// Where all of the container on `hwnd` is on the screen, if its window is
/// only a part of it: what Windows says of the window is not that.
pub(crate) fn cut_on_screen(hwnd: HWND) -> Option<Rect> {
    let all = cut_box(hwnd)?;
    let (width, height) = (all.right - all.left, all.bottom - all.top);
    screen_rect(hwnd, Rect::new(all.left, all.top, width, height))
}

/// `area` of the window `hwnd` on the screen, both in device pixels.
fn screen_rect(hwnd: HWND, area: Rect) -> Option<Rect> {
    let far = (area.x.saturating_add(area.width), area.y.saturating_add(area.height));
    let one = client_to_screen(hwnd, POINT { x: area.x, y: area.y })?;
    let other = client_to_screen(hwnd, POINT { x: far.0, y: far.1 })?;
    Some(Rect::new(one.x.min(other.x), one.y.min(other.y), area.width, area.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_baseline_is_the_identity() {
        assert_eq!(to_device(37, 96), 37);
        assert_eq!(to_logical(37, 96), 37);
        let rect = Rect::new(3, 4, 5, 6);
        assert_eq!(rect_to_device(rect, 96), rect);
    }

    #[test]
    fn lengths_scale_and_round_half_away_from_zero() {
        assert_eq!(to_device(10, 144), 15);
        assert_eq!(to_device(1, 120), 1, "1.25 rounds to 1");
        assert_eq!(to_device(2, 120), 3, "2.5 rounds away from zero");
        assert_eq!(to_device(-2, 120), -3);
        assert_eq!(to_logical(15, 144), 10);
        assert_eq!(to_logical_ceil(16, 144), 11, "a measurement is never clipped");
    }

    #[test]
    fn touching_rectangles_still_touch_at_a_fractional_scale() {
        let left = Rect::new(0, 0, 7, 10);
        let right = Rect::new(7, 0, 7, 10);
        let (a, b) = (rect_to_device(left, 120), rect_to_device(right, 120));
        assert_eq!(a.x + a.width, b.x, "no gap and no overlap between neighbours");
        assert_eq!(rect_to_device(Rect::new(0, 0, 100, 50), 192), Rect::new(0, 0, 200, 100));
    }

    /// 96 logical pixels are a whole number of device pixels at every scale.
    #[test]
    fn a_rectangle_moved_by_whole_device_pixels_is_the_same_one_there() {
        for dpi in [96, 120, 144, 168, 192, 216, 240, 288, 336] {
            let device = i32::try_from(dpi).unwrap();
            for start in 0..96 {
                let here = rect_to_device(Rect::new(start, start, 7, 333), dpi);
                for steps in [1, 56, 500] {
                    let away = start - 96 * steps;
                    let there = rect_to_device(Rect::new(away, away, 7, 333), dpi);
                    let back = |place: i32| place + device * steps;
                    let there = Rect::new(back(there.x), back(there.y), there.width, there.height);
                    assert_eq!(there, here, "{dpi}: from {start}, {steps} steps before");
                }
            }
        }
    }
}
