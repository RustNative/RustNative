//! Plain geometric and layout-direction value types.
//!
//! These are intentionally simple public-field data carriers rather than
//! encapsulated types with accessor methods: every arithmetic consumer (the
//! layout engine, both crates' tests, a platform backend translating a
//! `Rect` into a native placement call) needs unrestricted field access,
//! and getters here would add call-site noise without protecting anything —
//! the same reasoning the Rust ecosystem generally applies to types like
//! `std::ops::Range` or a `Point { x, y }`. Contrast this with
//! `rustnative_core::Constraints`, whose fields *do* carry a real invariant
//! (`min <= max`) and are therefore private.
//!
//! # Values the types allow and what they mean
//!
//! Where a size is meant and nothing negative makes sense, the type is
//! unsigned, so no consumer has a negative one to handle: [`Size`],
//! [`SizeMode::Fixed`] and [`EdgeInsets`]. The signed fields that remain, and
//! what a value outside the obvious range means:
//!
//! - [`Rect`] and [`Point`] coordinates are signed because a child can sit
//!   left of or above its parent's origin (scrolled, or pulled out by a
//!   negative margin).
//! - A [`Rect`]'s `width`/`height` are signed so that coordinate arithmetic
//!   (`x + width`) stays in one type. The layout engine never produces a
//!   negative one; a negative extent means an empty rectangle, and
//!   [`Rect::size`] is the one place that reads it so.
//! - A [`Margin`] is signed because a negative one is meaningful: it pulls a
//!   node toward its neighbour, as in CSS (`margin-top: -4px`, `-mt-1`).
//! - A [`Size`] or an [`EdgeInsets`] past `i32::MAX` does not fit a [`Rect`];
//!   the layout engine saturates it at `i32::MAX`.
//!
//! With the `serde` feature, every field and variant has its serialized
//! name written out, so renaming one in Rust does not change a stored or
//! transmitted format (`tests/serialized.rs` pins each form).

/// A size in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Size {
    /// The width, in logical pixels.
    #[cfg_attr(feature = "serde", serde(rename = "width"))]
    pub width: u32,
    /// The height, in logical pixels.
    #[cfg_attr(feature = "serde", serde(rename = "height"))]
    pub height: u32,
}

impl Size {
    /// Creates a size from its width and height.
    #[must_use]
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

/// A rectangle in a native parent's local coordinate space (see
/// `rustnative_core::LayoutEngine` for the coordinate-space contract).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Rect {
    /// The x-coordinate of the rectangle's top-left corner.
    #[cfg_attr(feature = "serde", serde(rename = "x"))]
    pub x: i32,
    /// The y-coordinate of the rectangle's top-left corner.
    #[cfg_attr(feature = "serde", serde(rename = "y"))]
    pub y: i32,
    /// The rectangle's width; a negative width is empty (see
    /// [`Rect::size`]).
    #[cfg_attr(feature = "serde", serde(rename = "width"))]
    pub width: i32,
    /// The rectangle's height; a negative height is empty.
    #[cfg_attr(feature = "serde", serde(rename = "height"))]
    pub height: i32,
}

impl Rect {
    /// Creates a rectangle from its top-left corner and size.
    #[must_use]
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { x, y, width, height }
    }

    /// The rectangle's size, a negative width or height read as zero.
    #[must_use]
    pub const fn size(self) -> Size {
        const fn extent(value: i32) -> u32 {
            if value < 0 { 0 } else { value.unsigned_abs() }
        }
        Size::new(extent(self.width), extent(self.height))
    }

    /// The part of this rectangle inside `other`: an empty one, at the
    /// nearest place inside both starts, when they do not meet.
    #[must_use]
    pub fn intersection(self, other: Self) -> Self {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let end = |at: i32, length: i32| at.saturating_add(length);
        let right = end(self.x, self.width).min(end(other.x, other.width));
        let bottom = end(self.y, self.height).min(end(other.y, other.height));
        if right <= x || bottom <= y {
            Self::new(x, y, 0, 0)
        } else {
            Self::new(x, y, right.saturating_sub(x), bottom.saturating_sub(y))
        }
    }
}

/// How a node's width or height along one axis is determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SizeMode {
    /// Sized to fit the node's content.
    #[default]
    #[cfg_attr(feature = "serde", serde(rename = "Auto"))]
    Auto,
    /// Sized to an exact value, in logical pixels; never negative.
    #[cfg_attr(feature = "serde", serde(rename = "Fixed"))]
    Fixed(u32),
    /// Sized to fill the remaining space its parent offers.
    #[cfg_attr(feature = "serde", serde(rename = "Fill"))]
    Fill,
}

impl SizeMode {
    /// A fixed size as the `i32` pixels layout works in, saturating at
    /// `i32::MAX`. Every reader of a [`SizeMode::Fixed`] (the layout
    /// engine, the web backend's CSS, the inspector) converts through this,
    /// so all of them agree on a size past `i32::MAX`.
    ///
    /// ```
    /// use rustnative_types::SizeMode;
    /// assert_eq!(SizeMode::px(120), 120);
    /// assert_eq!(SizeMode::px(u32::MAX), i32::MAX);
    /// ```
    #[must_use]
    pub const fn px(fixed: u32) -> i32 {
        // Up to `i32::MAX` the two types share their bits.
        if fixed > i32::MAX.unsigned_abs() {
            i32::MAX
        } else {
            i32::from_ne_bytes(fixed.to_ne_bytes())
        }
    }
}

/// Cross-axis (or `align_self`) alignment within the space a node is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Alignment {
    /// Aligned to the start of the cross axis.
    #[cfg_attr(feature = "serde", serde(rename = "Start"))]
    Start,
    /// Centered on the cross axis.
    #[cfg_attr(feature = "serde", serde(rename = "Center"))]
    Center,
    /// Aligned to the end of the cross axis.
    #[cfg_attr(feature = "serde", serde(rename = "End"))]
    End,
    /// Stretched to fill the cross axis.
    #[default]
    #[cfg_attr(feature = "serde", serde(rename = "Stretch"))]
    Stretch,
}

/// A position in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Point {
    /// The x-coordinate.
    #[cfg_attr(feature = "serde", serde(rename = "x"))]
    pub x: i32,
    /// The y-coordinate.
    #[cfg_attr(feature = "serde", serde(rename = "y"))]
    pub y: i32,
}

impl Point {
    /// Creates a point from its coordinates.
    #[must_use]
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// This point moved by `by`, held at the ends of `i32`.
    #[must_use]
    pub const fn moved_by(self, by: Self) -> Self {
        Self::new(self.x.saturating_add(by.x), self.y.saturating_add(by.y))
    }
}

/// How a container handles content that exceeds its bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Overflow {
    /// Content is drawn even where it exceeds the container's bounds.
    #[cfg_attr(feature = "serde", serde(rename = "Visible"))]
    Visible,
    /// Content beyond the container's bounds is clipped.
    #[default]
    #[cfg_attr(feature = "serde", serde(rename = "Clip"))]
    Clip,
    /// Content beyond the container's bounds is reachable by scrolling.
    #[cfg_attr(feature = "serde", serde(rename = "Scroll"))]
    Scroll,
}

/// Independent insets inside a box: padding, or the part of a window that
/// content stays clear of. Never negative, as in CSS; the space outside a
/// box, which can be, is a [`Margin`].
///
/// ```compile_fail,E0600
/// rustnative_types::EdgeInsets::all(-4);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EdgeInsets {
    /// The top inset.
    #[cfg_attr(feature = "serde", serde(rename = "top", with = "crate::as_i32"))]
    pub top: u32,
    /// The inset at the end of a line of text: the right in a
    /// left-to-right layout, the left in a right-to-left one.
    #[cfg_attr(feature = "serde", serde(rename = "end", with = "crate::as_i32"))]
    pub end: u32,
    /// The bottom inset.
    #[cfg_attr(feature = "serde", serde(rename = "bottom", with = "crate::as_i32"))]
    pub bottom: u32,
    /// The inset at the start of a line of text: the left in a
    /// left-to-right layout, the right in a right-to-left one.
    #[cfg_attr(feature = "serde", serde(rename = "start", with = "crate::as_i32"))]
    pub start: u32,
}

/// The space outside a box, on each edge; a negative one pulls the box over
/// what is beside it. An [`EdgeInsets`] is a margin, too, held at `i32::MAX`.
///
/// ```
/// use rustnative_types::{EdgeInsets, Margin};
/// assert_eq!(Margin::from(EdgeInsets::symmetric(4, 8)), Margin::symmetric(4, 8));
/// assert_eq!(Margin::from(EdgeInsets::all(u32::MAX)), Margin::all(i32::MAX));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Margin {
    /// The space above.
    #[cfg_attr(feature = "serde", serde(rename = "top"))]
    pub top: i32,
    /// The space at the end of a line of text (see [`EdgeInsets::end`]).
    #[cfg_attr(feature = "serde", serde(rename = "end"))]
    pub end: i32,
    /// The space below.
    #[cfg_attr(feature = "serde", serde(rename = "bottom"))]
    pub bottom: i32,
    /// The space at the start of a line of text (see [`EdgeInsets::start`]).
    #[cfg_attr(feature = "serde", serde(rename = "start"))]
    pub start: i32,
}

impl From<EdgeInsets> for Margin {
    fn from(insets: EdgeInsets) -> Self {
        let EdgeInsets { top, end, bottom, start } = insets;
        Self::logical(
            SizeMode::px(top),
            SizeMode::px(end),
            SizeMode::px(bottom),
            SizeMode::px(start),
        )
    }
}

/// What both kinds of insets offer, in the numbers of each.
macro_rules! edges {
    ($name:ident, $length:ty) => {
        impl $name {
            /// The same on all four edges.
            #[must_use]
            pub const fn all(value: $length) -> Self {
                Self { top: value, end: value, bottom: value, start: value }
            }

            /// The same on the top and bottom edges, and the same on the
            /// start and end edges.
            #[must_use]
            pub const fn symmetric(vertical: $length, horizontal: $length) -> Self {
                Self { top: vertical, end: horizontal, bottom: vertical, start: horizontal }
            }

            /// In logical order (top, end, bottom, start), the order CSS's
            /// logical shorthands use. Start and end follow the layout
            /// direction, which is what lets a right-to-left locale mirror a
            /// screen without the application restating its spacing.
            #[must_use]
            pub const fn logical(
                top: $length,
                end: $length,
                bottom: $length,
                start: $length,
            ) -> Self {
                Self { top, end, bottom, start }
            }

            /// The sum of the start and end edges. Saturating: a
            /// pathologically large pair clamps instead of overflowing, as in
            /// every layout computation of `rustnative_core`.
            #[must_use]
            pub const fn horizontal(self) -> $length {
                self.start.saturating_add(self.end)
            }

            /// The sum of the top and bottom edges. See [`Self::horizontal`].
            #[must_use]
            pub const fn vertical(self) -> $length {
                self.top.saturating_add(self.bottom)
            }

            /// The physical left edge under `direction`.
            #[must_use]
            pub const fn left(self, direction: LayoutDirection) -> $length {
                match direction {
                    LayoutDirection::Ltr => self.start,
                    LayoutDirection::Rtl => self.end,
                }
            }

            /// The physical right edge under `direction`.
            #[must_use]
            pub const fn right(self, direction: LayoutDirection) -> $length {
                match direction {
                    LayoutDirection::Ltr => self.end,
                    LayoutDirection::Rtl => self.start,
                }
            }
        }
    };
}

edges!(EdgeInsets, u32);
edges!(Margin, i32);

/// Which way lines of text — and therefore rows, start/end insets, and
/// start/end alignment — run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LayoutDirection {
    /// Left to right: Latin, Cyrillic, Greek, CJK, Devanagari, …
    #[default]
    #[cfg_attr(feature = "serde", serde(rename = "Ltr"))]
    Ltr,
    /// Right to left: Arabic, Hebrew, Persian, Urdu, …
    #[cfg_attr(feature = "serde", serde(rename = "Rtl"))]
    Rtl,
}

impl LayoutDirection {
    /// Whether this is right-to-left.
    #[must_use]
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::Rtl)
    }
}

/// For every value there is, not for a sample (gap E.6): run by
/// `cargo kani -p rustnative-types`.
#[cfg(kani)]
mod proofs {
    use super::{EdgeInsets, LayoutDirection, Margin, Point};

    /// `a + b` as whole numbers have it, held at the ends of `i32`.
    fn held(a: i32, b: i32) -> i64 {
        (i64::from(a) + i64::from(b)).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
    }

    #[kani::proof]
    fn a_point_moves_by_the_sum_held_at_the_ends() {
        let (from, by) =
            (Point::new(kani::any(), kani::any()), Point::new(kani::any(), kani::any()));
        let to = from.moved_by(by);
        assert!(i64::from(to.x) == held(from.x, by.x));
        assert!(i64::from(to.y) == held(from.y, by.y));
    }

    #[kani::proof]
    fn insets_add_up_and_swap_sides_with_the_direction() {
        let insets = EdgeInsets::logical(kani::any(), kani::any(), kani::any(), kani::any());
        let held = |a: u32, b: u32| (u64::from(a) + u64::from(b)).min(u64::from(u32::MAX));
        assert!(u64::from(insets.horizontal()) == held(insets.start, insets.end));
        assert!(u64::from(insets.vertical()) == held(insets.top, insets.bottom));
        let sides = |direction| (insets.left(direction), insets.right(direction));
        assert!(sides(LayoutDirection::Ltr) == (insets.start, insets.end));
        assert!(sides(LayoutDirection::Rtl) == (insets.end, insets.start));
    }

    #[kani::proof]
    fn a_margin_adds_up_and_swaps_sides_with_the_direction() {
        let margin = Margin::logical(kani::any(), kani::any(), kani::any(), kani::any());
        assert!(i64::from(margin.horizontal()) == held(margin.start, margin.end));
        assert!(i64::from(margin.vertical()) == held(margin.top, margin.bottom));
        let sides = |direction| (margin.left(direction), margin.right(direction));
        assert!(sides(LayoutDirection::Ltr) == (margin.start, margin.end));
        assert!(sides(LayoutDirection::Rtl) == (margin.end, margin.start));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_insets_sums_saturate_instead_of_overflowing() {
        let insets = EdgeInsets::all(u32::MAX);
        assert_eq!([insets.horizontal(), insets.vertical()], [u32::MAX; 2]);
        let margin = Margin::from(insets);
        assert_eq!([margin.horizontal(), margin.vertical()], [i32::MAX; 2]);
    }

    #[test]
    fn a_direction_says_whether_it_is_right_to_left() {
        assert!(LayoutDirection::Rtl.is_rtl() && !LayoutDirection::Ltr.is_rtl());
    }

    #[test]
    fn what_two_rectangles_share_is_empty_where_they_do_not_meet() {
        let page = Rect::new(0, 0, 100, 50);
        assert_eq!(page.intersection(Rect::new(80, 40, 40, 40)), Rect::new(80, 40, 20, 10));
        assert_eq!(page.intersection(Rect::new(0, 50, 100, 10)), Rect::new(0, 50, 0, 0), "touch");
        assert_eq!(page.intersection(Rect::new(20, -30, 10, 20)), Rect::new(20, 0, 0, 0), "above");
        let far = Rect::new(i32::MAX - 5, 0, 10, 10);
        assert_eq!(far.intersection(far).width, 5, "held at the last coordinate");
    }
}
