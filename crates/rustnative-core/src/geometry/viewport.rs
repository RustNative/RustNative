//! What a container shows of its content, and how it is scrolled to show
//! more: one rule for every backend that clips or scrolls by hand.

use super::{ContentSize, LayoutDirection, Overflow, Rect, ScrollOffset};

/// What the content of a container is seen through.
///
/// `viewport` is where the container shows its content and `around` is what
/// the container itself is seen through, both in the window's coordinates.
/// [`Overflow::Visible`] lets content past the container's own edge and never
/// past what clips the container.
///
/// ```
/// use rustnative_core::{Overflow, Rect, content_clip};
///
/// let list = Rect::new(0, 0, 100, 50);
/// let row = Rect::new(0, 40, 80, 30);
/// assert_eq!(content_clip(Overflow::Clip, row, list), Rect::new(0, 40, 80, 10));
/// assert_eq!(content_clip(Overflow::Visible, row, list), list);
/// ```
#[must_use]
pub fn content_clip(overflow: Overflow, viewport: Rect, around: Rect) -> Rect {
    match overflow {
        Overflow::Visible => around,
        Overflow::Clip | Overflow::Scroll => viewport.intersection(around),
    }
}

/// A container around a node, as [`scroll_into_view`] sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollPort {
    /// Where it shows its content, in the window's coordinates.
    pub viewport: Rect,
    /// Which way its content reads there, and so which way it moves as it is
    /// scrolled sideways ([`ScrollOffset::physical_shift`]).
    pub direction: LayoutDirection,
    /// Where it is scrolled to.
    pub offset: ScrollOffset,
    /// How much further into its content the node lies than its rectangle
    /// says: an item of a virtual list, or what is in one, that a coordinate
    /// cannot reach from where the list is scrolled
    /// ([`VirtualLists::beyond`](crate::VirtualLists::beyond)).
    pub beyond: (i64, i64),
    /// How far it scrolls: nowhere, for a container that does not.
    pub range: ContentSize,
    /// What it does with content past its edge.
    pub overflow: Overflow,
}

/// Where each container around a node is scrolled to so that the node is
/// seen: what a move of the focus by anything but the pointer does.
///
/// `target` is the node's rectangle in the window's coordinates and `around`
/// its containers, the nearest first. Each is scrolled by the least that
/// shows the node, or its start when it is longer than the viewport (its
/// right end, in a container that reads right to left), and not at all when
/// it shows it already; the next one out then has only what this one shows of
/// the node to show.
///
/// ```
/// use rustnative_core::{
///     ContentSize, LayoutDirection, Overflow, Rect, ScrollOffset, ScrollPort, scroll_into_view,
/// };
///
/// let list = ScrollPort {
///     viewport: Rect::new(0, 0, 100, 60),
///     direction: LayoutDirection::Ltr,
///     offset: ScrollOffset::default(),
///     beyond: (0, 0),
///     range: ContentSize::new(0, 500),
///     overflow: Overflow::Scroll,
/// };
/// let below = Rect::new(0, 80, 100, 20);
/// assert_eq!(scroll_into_view(below, [list]), [ScrollOffset::new(0, 40)]);
/// ```
#[must_use]
pub fn scroll_into_view(
    mut target: Rect,
    around: impl IntoIterator<Item = ScrollPort>,
) -> Vec<ScrollOffset> {
    around
        .into_iter()
        .map(|ScrollPort { viewport, direction, offset, beyond, range, overflow }| {
            // Where the container would be scrolled to for the node to be
            // where its rectangle says.
            let from = offset.scrolled_by(beyond.0, beyond.1);
            let to = from
                .scrolled_by(
                    toward(
                        across((target.x, target.width), direction),
                        across((viewport.x, viewport.width), direction),
                    ),
                    toward((target.y, target.height), (viewport.y, viewport.height)),
                )
                .within(range);
            // The node moves with the content: by what the container does
            // scroll, not by what was asked of it.
            let moved = to.moved_since(from, direction);
            target.x = target.x.saturating_add(moved.x);
            target.y = target.y.saturating_add(moved.y);
            if overflow != Overflow::Visible {
                (target.x, target.width) =
                    seen((target.x, target.width), (viewport.x, viewport.width));
                (target.y, target.height) =
                    seen((target.y, target.height), (viewport.y, viewport.height));
            }
            to
        })
        .collect()
}

/// A span across the window as it lies along what reads in `direction`: from
/// its right end, and further on to the left, when that is right to left.
fn across((at, size): (i32, i32), direction: LayoutDirection) -> (i32, i32) {
    (if direction.is_rtl() { at.saturating_add(size).saturating_neg() } else { at }, size)
}

/// How far a viewport scrolls along one axis to show a span, each a start
/// and a length: not at all when it does, and to the span's start when that
/// is longer than the viewport.
fn toward((at, size): (i32, i32), (start, length): (i32, i32)) -> i32 {
    let before = at.saturating_sub(start);
    let after = at.saturating_add(size).saturating_sub(start.saturating_add(length));
    if before < 0 { before } else { after.clamp(0, before) }
}

/// The part of a span a viewport shows: none, at the viewport's nearest
/// edge, when the span is outside it. What is further out then shows that
/// edge, and does not chase a node its own container cannot show.
fn seen((at, size): (i32, i32), (start, length): (i32, i32)) -> (i32, i32) {
    let end = start.saturating_add(length.max(0));
    let from = at.clamp(start, end);
    let to = at.saturating_add(size.max(0)).clamp(from, end);
    (from, to - from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(viewport: Rect, y: u64, height: u64) -> ScrollPort {
        ScrollPort {
            viewport,
            direction: LayoutDirection::Ltr,
            offset: ScrollOffset::new(0, y),
            beyond: (0, 0),
            range: ContentSize::new(0, height),
            overflow: Overflow::Scroll,
        }
    }

    fn down(target: Rect, around: &[ScrollPort]) -> Vec<u64> {
        scroll_into_view(target, around.iter().copied()).iter().map(|offset| offset.y).collect()
    }

    #[test]
    fn a_node_that_is_seen_scrolls_nothing() {
        let list = port(Rect::new(0, 100, 50, 60), 40, 500);
        for y in [100, 120, 140] {
            assert_eq!(down(Rect::new(0, y, 50, 20), &[list]), [40], "at {y}");
        }
    }

    #[test]
    fn a_node_out_of_view_is_scrolled_to_by_the_least_distance() {
        let list = port(Rect::new(0, 100, 50, 60), 40, 500);
        assert_eq!(down(Rect::new(0, 90, 50, 20), &[list]), [30], "above: to its top");
        assert_eq!(down(Rect::new(0, 155, 50, 20), &[list]), [55], "below: to its bottom");
        assert_eq!(down(Rect::new(0, 170, 50, 90), &[list]), [110], "too long: to its start");
        assert_eq!(down(Rect::new(0, 95, 50, 90), &[list]), [35], "too long, above");
    }

    #[test]
    fn every_container_around_the_node_scrolls_by_what_is_left_to_show() {
        // The inner list is itself below the outer one's viewport.
        let inner = port(Rect::new(0, 300, 50, 60), 0, 500);
        let outer = port(Rect::new(0, 0, 50, 100), 0, 1000);
        // Scrolled by 60 inside, the row ends where the inner list does, at
        // 360, which the outer one shows scrolled by 260.
        assert_eq!(down(Rect::new(0, 400, 50, 20), &[inner, outer]), [60, 260]);
    }

    #[test]
    fn a_container_at_its_end_leaves_no_more_than_its_edge_to_show() {
        let stuck = port(Rect::new(0, 0, 50, 60), 0, 0);
        let outer = port(Rect::new(0, 0, 50, 60), 0, 1000);
        assert_eq!(down(Rect::new(0, 400, 50, 20), &[stuck, outer]), [0, 0]);
        let open = ScrollPort { overflow: Overflow::Visible, ..stuck };
        assert_eq!(down(Rect::new(0, 400, 50, 20), &[open, outer]), [0, 360], "seen past its edge");
    }

    #[test]
    fn a_node_is_scrolled_to_far_into_a_long_list() {
        let far = 5_000_000_000;
        let list = port(Rect::new(0, 0, 50, 60), far, far + 100);
        assert_eq!(down(Rect::new(0, 80, 50, 20), &[list]), [far + 40]);
        assert_eq!(down(Rect::new(0, -20, 50, 20), &[list]), [far - 20]);
        assert_eq!(
            down(Rect::new(0, 400, 50, 20), &[list]),
            [far + 100],
            "no further than its end"
        );
    }

    #[test]
    fn a_node_is_scrolled_to_along_both_axes() {
        let grid = ScrollPort {
            viewport: Rect::new(0, 0, 50, 50),
            direction: LayoutDirection::Ltr,
            offset: ScrollOffset::new(30, 0),
            beyond: (0, 0),
            range: ContentSize::new(200, 200),
            overflow: Overflow::Scroll,
        };
        let to = scroll_into_view(Rect::new(-10, 60, 20, 20), [grid]);
        assert_eq!(to, [ScrollOffset::new(20, 30)]);
    }

    #[test]
    fn a_right_to_left_container_scrolls_further_to_show_what_is_at_its_left() {
        let row = ScrollPort {
            viewport: Rect::new(0, 0, 50, 50),
            direction: LayoutDirection::Rtl,
            offset: ScrollOffset::new(30, 0),
            beyond: (0, 0),
            range: ContentSize::new(200, 0),
            overflow: Overflow::Scroll,
        };
        let left = Rect::new(-10, 0, 20, 20);
        assert_eq!(scroll_into_view(left, [row]), [ScrollOffset::new(40, 0)]);
        assert_eq!(
            scroll_into_view(Rect::new(45, 0, 20, 20), [row]),
            [ScrollOffset::new(15, 0)],
            "at its right: back to the start"
        );
        // Inside it the node moved right by 10, to where what is around it
        // shows it too.
        let around = ScrollPort { viewport: Rect::new(0, 0, 20, 50), ..row };
        assert_eq!(scroll_into_view(left, [row, around])[1], around.offset);
    }

    #[test]
    fn a_node_held_nearer_than_it_lies_is_scrolled_to_where_it_lies() {
        // The first row of a list scrolled so far that no coordinate reaches
        // it: held a million pixels away, it lies the rest further.
        let far: u64 = 5_000_000_000;
        let held = Rect::new(0, -1_000_000, 50, 20);
        let list = ScrollPort {
            beyond: (0, 1_000_000 - 5_000_000_000),
            ..port(Rect::new(0, 0, 50, 60), far, far + 100)
        };
        assert_eq!(down(held, &[list]), [0]);
        // The last row, seen from the start.
        let list = ScrollPort {
            offset: ScrollOffset::default(),
            beyond: (0, 5_000_000_000 - 1_000_000),
            ..list
        };
        assert_eq!(down(Rect::new(0, 1_000_000, 50, 20), &[list]), [far - 40]);
    }

    // U51c fifth review 1: the row moved by more than it was held at, and the
    // containers around its list were told it had moved by no more than that.
    #[test]
    fn what_is_around_a_list_shows_a_row_the_list_scrolled_all_the_way_back_to() {
        // As a host places the first row of a list placed from `origin`: held
        // that far before it, and moved by where the list is scrolled.
        let (held, step): (i32, i32) = (1 << 29, 1 << 20);
        let origin = 5_000 * u64::from(step.unsigned_abs());
        let list = ScrollPort {
            beyond: (0, i64::from(held).saturating_sub_unsigned(origin)),
            ..port(Rect::new(0, 170, 50, 60), origin + u64::from(step.unsigned_abs()), 1 << 40)
        };
        let row = Rect::new(0, 170 - step - held, 50, 40);
        let page = port(Rect::new(0, 0, 50, 160), 0, 500);
        // The row is at 170 to 210 of a page that shows 160.
        assert_eq!(down(row, &[list, page]), [0, 50]);
        // And across: the list's start is at its right, 70 to 120 of a page
        // that shows 100, which reads the other way.
        let across = |port: ScrollPort, direction| ScrollPort {
            viewport: Rect::new(port.viewport.y - 100, 0, 50, 50),
            direction,
            offset: ScrollOffset::new(port.offset.y, 0),
            beyond: (port.beyond.1, 0),
            range: ContentSize::new(port.range.height, 0),
            ..port
        };
        let list = across(list, LayoutDirection::Rtl);
        let row = Rect::new(120 - 40 + step + held, 0, 40, 50);
        let page =
            ScrollPort { viewport: Rect::new(0, 0, 100, 50), ..across(page, LayoutDirection::Ltr) };
        let to = scroll_into_view(row, [list, page]);
        assert_eq!(to, [ScrollOffset::default(), ScrollOffset::new(20, 0)]);
    }

    #[test]
    fn what_moves_in_a_right_to_left_container_moves_the_other_way_for_what_is_around_it() {
        let row = ScrollPort {
            viewport: Rect::new(0, 0, 50, 50),
            direction: LayoutDirection::Rtl,
            offset: ScrollOffset::new(30, 0),
            beyond: (0, 0),
            range: ContentSize::new(200, 0),
            overflow: Overflow::Scroll,
        };
        // Its left end comes to 0 to 20 of the row, of which 10 show.
        let around = ScrollPort { viewport: Rect::new(-60, 0, 70, 50), ..row };
        let to = scroll_into_view(Rect::new(-10, 0, 20, 20), [row, around]);
        assert_eq!(to, [ScrollOffset::new(40, 0), ScrollOffset::new(20, 0)]);
    }

    // U51c fifth review 2: it was shown from its end.
    #[test]
    fn what_is_wider_than_its_container_is_shown_from_its_start_whichever_way_it_reads() {
        let row = |width, direction, x| ScrollPort {
            viewport: Rect::new(0, 0, width, 50),
            direction,
            offset: ScrollOffset::new(x, 0),
            beyond: (0, 0),
            range: ContentSize::new(1000, 0),
            overflow: Overflow::Scroll,
        };
        let shown =
            |width, direction, x, target| scroll_into_view(target, [row(width, direction, x)])[0].x;
        for (direction, at) in [(LayoutDirection::Ltr, 0), (LayoutDirection::Rtl, -200)] {
            let further = |by: i32| if direction.is_rtl() { at + by } else { at - by };
            let wide = |by| Rect::new(further(by), 0, 300, 50);
            assert_eq!(shown(100, direction, 0, wide(0)), 0, "{direction:?}: at its start");
            assert_eq!(shown(100, direction, 90, wide(90)), 0, "{direction:?}: back to it");
            assert_eq!(shown(100, direction, 0, wide(-150)), 150, "{direction:?}: on to it");
        }
        // Nothing shows in a container of no width, and its offset still says
        // which item it is at: the second of 50.
        let second = |direction: LayoutDirection| {
            Rect::new(if direction.is_rtl() { -100 } else { 50 }, 0, 50, 50)
        };
        for direction in [LayoutDirection::Ltr, LayoutDirection::Rtl] {
            assert_eq!(shown(0, direction, 0, second(direction)), 50, "{direction:?}");
        }
    }

    #[test]
    fn content_shown_past_its_container_is_still_clipped_by_what_is_around_it() {
        let around = Rect::new(0, 0, 50, 50);
        let viewport = Rect::new(10, 10, 100, 20);
        assert_eq!(content_clip(Overflow::Visible, viewport, around), around);
        for overflow in [Overflow::Clip, Overflow::Scroll] {
            assert_eq!(content_clip(overflow, viewport, around), Rect::new(10, 10, 40, 20));
        }
    }
}
