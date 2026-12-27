//! Where an Android scroll view stands, and where its container is scrolled
//! to.
//!
//! A scroll view moves over a content view no longer than a view can be
//! (`LayoutResult::host_size`), from its left end, and holds none of what is
//! left of it. A container's offset counts from the start of all of its
//! content, which from right to left is at the content view's right end.

use rustnative_core::{LayoutDirection, Point, ScrollOffset};

/// How a scroll container's content view lies in its content, in dp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ContentPlace {
    /// Where in the content the content view begins, and its children's
    /// rectangles count from (`LayoutResult::origin`).
    pub(crate) origin: ScrollOffset,
    /// How far right of its rectangle each child is
    /// (`LayoutResult::host_inset`).
    pub(crate) inset: i32,
    pub(crate) direction: LayoutDirection,
}

impl ContentPlace {
    /// Where the scroll view stands when the container is scrolled to
    /// `offset`: past either end of the content view when it cannot.
    pub(crate) fn position(self, offset: ScrollOffset) -> Point {
        let shift = offset.physical_shift(self.origin, self.direction);
        Point::new(self.inset.saturating_sub(shift.x), shift.y.saturating_neg())
    }

    /// Where the container is scrolled to while the scroll view stands at
    /// `position`.
    pub(crate) fn offset(self, position: Point) -> ScrollOffset {
        let shift = Point::new(self.inset.saturating_sub(position.x), position.y.saturating_neg());
        self.origin.dragged_by(shift, self.direction)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_right_to_left_container_starts_at_its_views_right_end() {
        let start = ScrollOffset::default();
        let ltr = ContentPlace::default();
        assert_eq!(ltr.position(ScrollOffset::new(30, 40)), Point::new(30, 40));
        assert_eq!(ltr.offset(Point::new(30, 40)), ScrollOffset::new(30, 40));
        // A content view 1000 wide behind a container 400 wide.
        let rtl = ContentPlace { inset: 600, direction: LayoutDirection::Rtl, ..ltr };
        assert_eq!(rtl.position(start), Point::new(600, 0));
        assert_eq!(rtl.position(ScrollOffset::new(600, 0)), Point::new(0, 0));
        assert_eq!(rtl.offset(Point::new(600, 0)), start);
        // One that turns while it is scrolled stays as far from its start
        // (`Renderer::scroll_moves`).
        assert_eq!(rtl.position(ltr.offset(Point::new(110, 0))), Point::new(490, 0));
        assert_eq!(ltr.position(rtl.offset(Point::new(490, 0))), Point::new(110, 0));
        // Far down a list, counted from elsewhere.
        let far = ContentPlace { origin: ScrollOffset::new(5_000_000_000, 0), ..rtl };
        let offset = ScrollOffset::new(5_000_000_250, 0);
        assert_eq!(far.position(offset), Point::new(350, 0));
        assert_eq!(far.offset(Point::new(350, 0)), offset);
    }
}
