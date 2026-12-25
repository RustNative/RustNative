//! Hit-testing for hosts with no native controls: a click hits the
//! last-drawn (deepest, latest) node whose visible area contains the point.
//!
//! Where Tab goes is core's rule, for these hosts as for every other that
//! moves focus itself: [`rustnative_core::TreeSnapshot::next_focus`].
//!
//! # Migration (layer-solidity U36)
//!
//! `FocusModel` is gone. A host keeps a [`rustnative_core::FocusPlace`]
//! where it kept the order, calls [`rustnative_core::FocusPlace::follow`]
//! after each render and focus move, and asks `next_focus` where to go.

use rustnative_core::{NodeId, Rect};

/// The last of `items` (in drawing order) whose rectangle contains `point`.
pub fn hit_test(
    items: impl IntoIterator<Item = (NodeId, Rect)>,
    point: rustnative_core::Point,
) -> Option<NodeId> {
    items
        .into_iter()
        .filter(|(_, rect)| {
            point.x >= rect.x
                && point.y >= rect.y
                && point.x < rect.x.saturating_add(rect.width)
                && point.y < rect.y.saturating_add(rect.height)
        })
        .last()
        .map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use rustnative_core::Point;

    use super::*;

    #[test]
    fn the_topmost_hit_wins() {
        let a = NodeId::from_key("a");
        let b = NodeId::from_key("b");
        let items = [(a, Rect::new(0, 0, 100, 100)), (b, Rect::new(10, 10, 10, 10))];
        assert_eq!(hit_test(items, Point::new(15, 15)), Some(b));
        assert_eq!(hit_test(items, Point::new(50, 50)), Some(a));
        assert_eq!(hit_test(items, Point::new(100, 0)), None);
    }
}
