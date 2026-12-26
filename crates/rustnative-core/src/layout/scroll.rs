//! Where a container is scrolled to, and how far its content reaches.
//!
//! A [`Rect`](super::Rect) is `i32`, which is what every host places its
//! objects by, and about 89 million rows of 24 pixels are longer than that.
//! So a position in a container's *content* is another type than a position
//! among its *children*: [`ScrollOffset`] and [`ContentSize`] are wide, a
//! virtual list's children are placed from an origin near the ones realized
//! ([`LayoutResult::origin`](super::LayoutResult::origin)), and the only way
//! from an offset to a coordinate is [`ScrollOffset::shift`], which asks for
//! that origin. An offset subtracted from a rectangle does not compile.

use super::geometry::{Point, Size};

/// How finely a virtual list's origin moves, in logical pixels.
///
/// Children sit less than two of these from their origin, give or take the
/// realized window, so a coordinate stays a whole number of device pixels in
/// the `f32` that GTK and Android draw with (exact to 2^24) on a display of
/// up to four device pixels to a logical one.
const ORIGIN_STEP: u64 = 1 << 20;

/// How much of a virtual list's content a host's own scrolling view is given
/// at a time ([`LayoutResult::host_size`](super::LayoutResult::host_size)):
/// at least one step past the realized items each way.
pub(super) const HOST_LENGTH: u64 = 4 * ORIGIN_STEP;

/// The length past which offsets stop growing: the integers up to it are
/// exact in the `f64` of a JavaScript number and of a GTK adjustment.
pub(crate) const MAX_LENGTH: u64 = 1 << 53;

/// Where children around `offset` are placed from: a whole number of steps,
/// at least one step before them, and zero in the first two steps, where
/// nothing has to move.
pub(super) const fn origin_near(offset: u64) -> u64 {
    (offset / ORIGIN_STEP * ORIGIN_STEP).saturating_sub(ORIGIN_STEP)
}

/// Where something too far off for a coordinate is held: outside any
/// viewport, and near enough that adding a shift and a size to it does not
/// overflow.
const FAR: i32 = 1 << 29;

/// Where a virtual list whose children count from `origin` places the item
/// at `offset`.
pub(super) fn place_from(origin: u64, offset: u64) -> i32 {
    difference(origin, offset, -FAR)
}

/// `to - from`, held at `least` and at [`FAR`].
fn difference(from: u64, to: u64, least: i32) -> i32 {
    let difference = i128::from(to) - i128::from(from);
    i32::try_from(difference.clamp(least.into(), FAR.into())).unwrap_or_default()
}

/// How far a container is scrolled into its content, in logical pixels.
///
/// ```
/// use rustnative_core::{ContentSize, Point, ScrollOffset};
///
/// let far = ScrollOffset::new(0, 5_000_000_000);
/// let range = ContentSize::new(0, 5_000_000_100);
/// assert_eq!(far.scrolled_by(0, 40).within(range), ScrollOffset::new(0, 5_000_000_040));
/// assert_eq!(far.scrolled_by(0, 400).within(range).y, range.height, "the end");
///
/// // Where content placed from an origin near that offset is drawn.
/// let origin = ScrollOffset::new(0, 4_999_999_000);
/// assert_eq!(far.shift(origin), Point::new(0, -1000));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ScrollOffset {
    /// From the content's left edge.
    pub x: u64,
    /// From the content's top.
    pub y: u64,
}

impl ScrollOffset {
    /// An offset from its coordinates.
    #[must_use]
    pub const fn new(x: u64, y: u64) -> Self {
        Self { x, y }
    }

    /// This offset moved by a wheel, a key, or a drag, never past the start.
    #[must_use]
    pub fn scrolled_by(self, dx: i32, dy: i32) -> Self {
        Self::new(
            self.x.saturating_add_signed(i64::from(dx)),
            self.y.saturating_add_signed(i64::from(dy)),
        )
    }

    /// This offset, no further than a container's
    /// [scroll range](super::LayoutResult::scroll_ranges).
    #[must_use]
    pub fn within(self, range: ContentSize) -> Self {
        Self::new(self.x.min(range.width), self.y.min(range.height))
    }

    /// How far to move children placed from `origin` so that a container
    /// scrolled here shows them where they belong. Exact for every offset a
    /// coordinate can say; children further off are held far outside any
    /// viewport.
    #[must_use]
    pub fn shift(self, origin: Self) -> Point {
        let shift = |offset, origin| difference(offset, origin, -i32::MAX);
        Point::new(shift(self.x, origin.x), shift(self.y, origin.y))
    }
}

/// How large a container's content is, or how far past its viewport it
/// reaches, in logical pixels: every item of a virtual list, realized or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ContentSize {
    /// Along the horizontal axis.
    pub width: u64,
    /// Along the vertical axis.
    pub height: u64,
}

impl ContentSize {
    /// A size from its lengths.
    #[must_use]
    pub const fn new(width: u64, height: u64) -> Self {
        Self { width, height }
    }
}

impl From<Size> for ContentSize {
    fn from(size: Size) -> Self {
        Self::new(size.width.into(), size.height.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_origin_is_zero_near_the_start_and_near_the_offset_everywhere_else() {
        assert_eq!(origin_near(0), 0);
        assert_eq!(origin_near(2 * ORIGIN_STEP - 1), 0, "a short list is placed from its start");
        for offset in [2 * ORIGIN_STEP, 1 << 31, (1 << 40) + 12_345, MAX_LENGTH] {
            let from_origin = offset - origin_near(offset);
            assert!((ORIGIN_STEP..2 * ORIGIN_STEP).contains(&from_origin), "{offset}");
        }
    }

    #[test]
    fn a_shift_too_far_for_a_coordinate_is_held_and_not_wrapped() {
        let far = ScrollOffset::new(MAX_LENGTH, 0);
        assert_eq!(far.shift(ScrollOffset::default()), Point::new(-i32::MAX, 0));
        assert_eq!(ScrollOffset::default().shift(far), Point::new(FAR, 0));
        assert_eq!((place_from(0, MAX_LENGTH), place_from(MAX_LENGTH, 0)), (FAR, -FAR));
    }

    #[test]
    fn an_offset_stops_at_the_start_and_at_its_range() {
        let range = ContentSize::new(0, 1 << 40);
        let start = ScrollOffset::default();
        assert_eq!(start.scrolled_by(0, -5).within(range), start);
        assert_eq!(start.scrolled_by(7, 5).within(range), ScrollOffset::new(0, 5));
        let end = ScrollOffset::new(0, 1 << 40);
        assert_eq!(end.scrolled_by(0, i32::MAX).within(range), end);
    }
}
