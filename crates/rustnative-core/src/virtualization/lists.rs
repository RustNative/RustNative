//! One window's virtual lists: what each has measured, where it is
//! scrolled, and which items it therefore needs realized — the state every
//! backend's renderer keeps per window.
//!
//! A backend supplies what needs a live window — each list's current scroll
//! offset and laid-out viewport — and asks [`VirtualLists`] a question at
//! each phase boundary of a render ("what are the caches?", "did measuring
//! move anything?", "did any range change?"), then reports each changed
//! range to the component as `Event::VisibleRangeChanged`.

use std::collections::HashMap;

use super::{Axis, ExtentCache, ScrollAnchor, VirtualListStyle, VirtualRange};
use crate::geometry::beyond_place;
use crate::identity::NodeId;
use crate::layout::{MeasuredItem, Rect, ScrollOffset};
use crate::reconcile::{TreeNode, TreeSnapshot};

/// What one virtual list is, beyond its measured extents.
#[derive(Debug, Clone)]
struct ListMeta {
    style: VirtualListStyle,
    /// The range last reported to the component.
    range: VirtualRange,
}

/// Every virtual list in one window.
#[derive(Debug, Clone, Default)]
pub struct VirtualLists {
    /// Each list's extent cache, in the shape the layout engine takes, with
    /// where the list is scrolled: what its items are placed near.
    extents: HashMap<NodeId, ExtentCache>,
    meta: HashMap<NodeId, ListMeta>,
    /// Ranges that changed and have not yet been reported to a component.
    pending: Vec<(NodeId, VirtualRange)>,
    /// Whether a `VisibleRangeChanged` dispatch is already in flight for
    /// this window — see [`Self::is_dispatching`].
    dispatching: bool,
}

impl VirtualLists {
    /// Whether this window has any virtual list at all.
    ///
    /// Every phase hook below is a no-op for a window without one, and this
    /// is what lets the renderer skip them outright.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.meta.is_empty()
    }

    /// The extent caches, keyed by list, for the layout engine.
    #[must_use]
    pub fn extents(&self) -> &HashMap<NodeId, ExtentCache> {
        &self.extents
    }

    /// Adds, updates, and drops list state to match `snapshot`.
    ///
    /// A list whose item count changed keeps what it has measured about the
    /// items that remain (see [`ExtentCache::set_count`]); one whose extent
    /// policy changed starts over, because what it measured was measured
    /// under a different policy.
    pub fn sync(&mut self, snapshot: &TreeSnapshot) {
        for node in snapshot.nodes() {
            if let Some(style) = node.virtualization {
                self.sync_one(node.id, style);
            }
        }
        self.extents.retain(|id, _| snapshot.contains(*id));
        self.meta.retain(|id, _| snapshot.contains(*id));
    }

    /// [`Self::sync`] from the operations that changed the snapshot, for a
    /// backend that updates its snapshot in place: only the lists an
    /// operation touched are looked at (L3-F30).
    pub fn sync_changes(&mut self, diff: &crate::reconcile::TreeDiff) {
        use crate::reconcile::TreeOp;
        for operation in diff.operations() {
            match operation {
                TreeOp::Insert(node) | TreeOp::Update(node) => {
                    if let Some(style) = node.virtualization {
                        self.sync_one(node.id, style);
                    } else {
                        self.extents.remove(&node.id);
                        self.meta.remove(&node.id);
                    }
                }
                TreeOp::Remove(node) => {
                    self.extents.remove(&node.id);
                    self.meta.remove(&node.id);
                }
                TreeOp::Move { .. } => {}
            }
        }
    }

    fn sync_one(&mut self, id: NodeId, style: VirtualListStyle) {
        match self.meta.get_mut(&id) {
            Some(meta) if meta.style.extent == style.extent => {
                meta.style = style;
                if let Some(extents) = self.extents.get_mut(&id) {
                    extents.set_count(style.item_count);
                }
            }
            _ => {
                let mut extents = style.extents();
                // Measured anew, and still scrolled where it was.
                if let Some(old) = self.extents.get_mut(&id) {
                    extents.scrolled_to(old.scrolled(|_| None), old.take_anchor());
                }
                self.extents.insert(id, extents);
                self.meta.insert(id, ListMeta { style, range: VirtualRange::EMPTY });
            }
        }
    }

    /// Records what layout measured, reporting whether any of it moved an
    /// item's offset.
    ///
    /// A `true` here is the renderer's signal to lay out once more: the
    /// offsets it just used are now known to be wrong.
    pub fn record(&mut self, measured: &[MeasuredItem]) -> bool {
        let mut changed = false;
        for item in measured {
            if let Some(extents) = self.extents.get_mut(&item.list) {
                changed |= extents.record(item.index, item.extent);
            }
        }
        changed
    }

    /// Recomputes every list's visible range from where it is scrolled and
    /// how big its viewport is, queueing the ones that changed.
    ///
    /// `viewport_of` gives a list's laid-out rectangle and `offset_of` its
    /// current scroll offset; both come from the renderer, which owns them.
    pub fn update_ranges(
        &mut self,
        viewport_of: impl Fn(NodeId) -> Option<Rect>,
        offset_of: impl Fn(NodeId) -> ScrollOffset,
    ) {
        for (id, meta) in &mut self.meta {
            let Some(viewport) = viewport_of(*id) else {
                continue;
            };
            let Some(extents) = self.extents.get_mut(id) else {
                continue;
            };
            let offset = along(meta.style.axis, offset_of(*id));
            let anchor = extents.take_anchor();
            extents.scrolled_to(offset, anchor);
            let length = length(meta.style.axis, viewport);
            let range = VirtualRange::compute(offset, length, extents, meta.style.overscan);
            if range == meta.range {
                continue;
            }
            meta.range = range;
            self.pending.retain(|(pending, _)| pending != id);
            self.pending.push((*id, range));
        }
    }

    /// Whether a person sees `node`, as far as the virtual lists it is in
    /// tell: whether the item it is, or is in, has any part in the viewport
    /// of each. The items beyond, which a list builds ahead
    /// ([`VirtualListStyle::overscan`]) or keeps, are not seen.
    ///
    /// `viewport_of` and `offset_of` are [`Self::update_ranges`]'s, asked
    /// now, as a list may have been scrolled since.
    #[must_use]
    pub fn shows(
        &self,
        snapshot: &TreeSnapshot,
        node: NodeId,
        viewport_of: impl Fn(NodeId) -> Option<Rect>,
        offset_of: impl Fn(NodeId) -> ScrollOffset,
    ) -> bool {
        let up = |node: &&TreeNode| snapshot.get(node.parent?);
        std::iter::successors(snapshot.get(node), up).all(|item| {
            let list = item.parent.and_then(|list| {
                Some((self.extents.get(&list)?, self.meta.get(&list)?, viewport_of(list)?, list))
            });
            list.is_none_or(|(extents, meta, viewport, list)| {
                let axis = meta.style.axis;
                let offset = along(axis, offset_of(list));
                VirtualRange::compute(offset, length(axis, viewport), extents, 0)
                    .contains(item.item_index.unwrap_or(item.index))
            })
        })
    }

    /// The range changes not yet reported to a component.
    pub fn take_changes(&mut self) -> Vec<(NodeId, VirtualRange)> {
        std::mem::take(&mut self.pending)
    }

    /// Whether a range change is already being dispatched for this window.
    ///
    /// Answering a `VisibleRangeChanged` renders new items, which lays out,
    /// which can compute a further range — the ordinary way a list settles
    /// after its items turn out to be a different size than estimated.
    /// Letting that recurse would nest one dispatch inside another; instead
    /// the inner pass queues its change and the outer loop picks it up.
    #[must_use]
    pub fn is_dispatching(&self) -> bool {
        self.dispatching
    }

    /// Marks the start or end of a dispatch loop (see
    /// [`Self::is_dispatching`]).
    pub fn set_dispatching(&mut self, dispatching: bool) {
        self.dispatching = dispatching;
    }

    /// Remembers, for each list, which item is at the top of its viewport,
    /// so a render that inserts or removes items above it can put it back,
    /// and lays the list out around where it will be.
    ///
    /// `item_at` finds the node realizing one item of one list.
    pub fn capture_anchors(
        &mut self,
        offset_of: impl Fn(NodeId) -> ScrollOffset,
        item_at: impl Fn(NodeId, usize) -> Option<NodeId>,
    ) {
        for (id, meta) in &self.meta {
            let Some(extents) = self.extents.get_mut(id) else {
                continue;
            };
            let offset = along(meta.style.axis, offset_of(*id));
            let anchor = ScrollAnchor::capture(offset, extents, |index| item_at(*id, index));
            extents.scrolled_to(offset, anchor);
        }
    }

    /// How much further into `list`'s content its item `index` lies than its
    /// rectangle, which counts from `origin`, says: across and down.
    ///
    /// Nothing for any item near where the list is scrolled. One kept
    /// realized too far off for a coordinate (it has the focus, say) is held
    /// at the edge of what is placed, so a host that scrolls to an item by
    /// its rectangle counts from
    /// [`offset.scrolled_by`](ScrollOffset::scrolled_by) this much, and not
    /// from the list's offset itself.
    #[must_use]
    pub fn beyond(&self, list: NodeId, index: usize, origin: ScrollOffset) -> (i64, i64) {
        let Some((extents, meta)) = self.extents.get(&list).zip(self.meta.get(&list)) else {
            return (0, 0);
        };
        let axis = meta.style.axis;
        let beyond = beyond_place(along(axis, origin), extents.offset_of(index));
        match axis {
            Axis::Vertical => (0, beyond),
            Axis::Horizontal => (beyond, 0),
        }
    }

    /// Drops every captured anchor, for a render that turned out to move
    /// nothing (so there is nothing to put back).
    pub fn forget_anchors(&mut self) {
        for extents in self.extents.values_mut() {
            extents.take_anchor();
        }
    }

    /// The scroll offset each list should be at for its anchored item to be
    /// back where it was, for the lists where that is known.
    ///
    /// `index_of` gives the item index a node now realizes.
    pub fn resolve_anchors(
        &mut self,
        index_of: impl Fn(NodeId) -> Option<usize>,
    ) -> Vec<(NodeId, ScrollOffset)> {
        let mut offsets = Vec::new();
        for (id, meta) in &self.meta {
            let Some(extents) = self.extents.get_mut(id) else {
                continue;
            };
            let Some(anchor) = extents.take_anchor() else {
                continue;
            };
            let Some(offset) = anchor.resolve(extents, &index_of) else {
                continue;
            };
            extents.scrolled_to(offset, None);
            offsets.push((
                *id,
                match meta.style.axis {
                    Axis::Vertical => ScrollOffset::new(0, offset),
                    Axis::Horizontal => ScrollOffset::new(offset, 0),
                },
            ));
        }
        offsets
    }
}

/// The node realizing item `index` of virtual list `list`, if realized.
#[must_use]
pub fn item_at(snapshot: &TreeSnapshot, list: NodeId, index: usize) -> Option<NodeId> {
    snapshot
        .children_of(list)
        .find(|child| child.item_index.unwrap_or(child.index) == index)
        .map(|child| child.id)
}

/// Which item of its virtual list `node` realizes.
#[must_use]
pub fn index_of(snapshot: &TreeSnapshot, node: NodeId) -> Option<usize> {
    snapshot.get(node).map(|node| node.item_index.unwrap_or(node.index))
}

/// A list's scroll offset along its own axis.
const fn along(axis: Axis, offset: ScrollOffset) -> u64 {
    match axis {
        Axis::Vertical => offset.y,
        Axis::Horizontal => offset.x,
    }
}

/// How much of a list a viewport shows along the list's own axis.
fn length(axis: Axis, viewport: Rect) -> u32 {
    match axis {
        Axis::Vertical => viewport.size().height,
        Axis::Horizontal => viewport.size().width,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Node;
    use crate::virtualization::ItemExtent;

    fn list(count: usize, extent: ItemExtent) -> TreeSnapshot {
        let rows = (0..count.min(3))
            .map(|index| Node::label(format!("row-{index}"), "row").with_item_index(index));
        TreeSnapshot::from_node(&Node::virtual_list(
            "list",
            VirtualListStyle::new(count, extent).overscan(0),
            rows,
        ))
        .expect("a valid tree")
    }

    fn id() -> NodeId {
        NodeId::from_key("list")
    }

    fn viewport(height: i32) -> impl Fn(NodeId) -> Option<Rect> {
        move |_| Some(Rect::new(0, 0, 100, height))
    }

    #[test]
    fn a_list_shows_an_item_with_any_part_in_its_viewport_and_none_it_built_ahead() {
        let rows = (0..8).map(|index| {
            let inside = [Node::label(format!("in-{index}"), "x")];
            Node::column(format!("row-{index}"), inside).with_item_index(index)
        });
        let style = VirtualListStyle::new(100, ItemExtent::Fixed(20));
        let tree = Node::column("root", [Node::virtual_list("list", style, rows)]);
        let snapshot = TreeSnapshot::from_node(&tree).expect("a valid tree");
        let mut lists = VirtualLists::default();
        let shows = |lists: &VirtualLists, key: &str, offset| {
            let at = |_| ScrollOffset::new(0, offset);
            lists.shows(&snapshot, NodeId::from_key(key), viewport(60), at)
        };
        assert!(shows(&lists, "row-7", 0), "nothing is known of the list yet");
        lists.sync(&snapshot);
        for (offset, seen) in [(0, 0..3), (30, 1..5), (40, 2..5)] {
            for index in 0..8 {
                let expected = seen.contains(&index);
                assert_eq!(shows(&lists, &format!("row-{index}"), offset), expected, "{index}");
                assert_eq!(shows(&lists, &format!("in-{index}"), offset), expected, "in {index}");
            }
        }
        assert!(shows(&lists, "list", 40) && shows(&lists, "root", 40));
    }

    #[test]
    fn a_list_gets_a_cache_covering_every_item_not_just_the_realized_ones() {
        let mut lists = VirtualLists::default();
        lists.sync(&list(100_000, ItemExtent::Fixed(20)));
        assert_eq!(lists.extents()[&id()].count(), 100_000);
        assert_eq!(lists.extents()[&id()].total(), 2_000_000);
    }

    #[test]
    fn only_a_changed_range_is_reported() {
        let mut lists = VirtualLists::default();
        lists.sync(&list(1000, ItemExtent::Fixed(20)));
        // A 90 px viewport over 20 px rows shows rows 0..5.
        lists.update_ranges(viewport(90), |_| ScrollOffset::new(0, 0));
        assert_eq!(
            lists.take_changes(),
            vec![(id(), VirtualRange { first: 0, last_exclusive: 5 })]
        );

        // Scrolled 5 px: the same five rows still cover the viewport.
        lists.update_ranges(viewport(90), |_| ScrollOffset::new(0, 5));
        assert!(lists.take_changes().is_empty(), "scrolling inside a range must reach no one");

        // A whole row further down, and the window of rows moves with it.
        lists.update_ranges(viewport(90), |_| ScrollOffset::new(0, 20));
        assert_eq!(
            lists.take_changes(),
            vec![(id(), VirtualRange { first: 1, last_exclusive: 6 })]
        );
    }

    // L3-F43
    #[test]
    fn an_anchor_and_a_range_past_two_to_the_31_pixels_are_exact() {
        let mut lists = VirtualLists::default();
        lists.sync(&list(1_000_000_000, ItemExtent::Fixed(20)));
        let offset = ScrollOffset::new(0, 600_000_000 * 20 + 7);
        lists.update_ranges(viewport(90), |_| offset);
        let range = VirtualRange { first: 600_000_000, last_exclusive: 600_000_005 };
        assert_eq!(lists.take_changes(), vec![(id(), range)]);

        lists.capture_anchors(|_| offset, |_, _| Some(NodeId::from_key("row")));
        let resolved = lists.resolve_anchors(|_| Some(600_000_010));
        assert_eq!(resolved, vec![(id(), ScrollOffset::new(0, 600_000_010 * 20 + 7))]);
    }

    // Rows realized far below where the list was are laid out around where
    // it will be, by the layout that comes before it is scrolled there.
    #[test]
    fn a_layout_is_around_where_its_anchor_will_be() {
        let rows = |before: usize| {
            let row = |index: usize| {
                Node::label(format!("row-{index}"), "row").with_item_index(before + index)
            };
            let style = VirtualListStyle::new(before + 1_000, ItemExtent::Fixed(40));
            Node::virtual_list("list", style, (500..510).map(row))
        };
        let mut lists = VirtualLists::default();
        let first = TreeSnapshot::from_node(&rows(0)).expect("a valid tree");
        lists.sync(&first);
        lists.capture_anchors(
            |_| ScrollOffset::new(0, 502 * 40 + 7),
            |list, index| item_at(&first, list, index),
        );
        let next = TreeSnapshot::from_node(&rows(90_000_000)).expect("a valid tree");
        lists.sync(&next);
        let laid_out = crate::layout::LayoutEngine::new().layout_result_with(
            &next,
            crate::layout::Size::new(300, 400),
            &crate::layout::DefaultIntrinsicMeasurer,
            lists.extents(),
        );
        let resolved = lists.resolve_anchors(|node| index_of(&next, node));
        assert_eq!(resolved, vec![(id(), ScrollOffset::new(0, 90_000_502 * 40 + 7))]);
        let shift = resolved[0].1.shift(laid_out.origin(id()));
        for (row, y) in [("row-502", -7), ("row-505", 113)] {
            assert_eq!(laid_out.rects[&NodeId::from_key(row)].y + shift.y, y, "{row}");
        }
    }

    // Review of U20c: the rectangle of a row held far off is not where it is.
    #[test]
    fn a_rectangle_and_what_it_leaves_out_say_where_an_item_is() {
        let mut lists = VirtualLists::default();
        lists.sync(&list(1_000_000_000, ItemExtent::Fixed(20)));
        for scrolled in [0, 5_000_000_000, 19_999_999_000] {
            let origin = crate::geometry::origin_near(scrolled);
            for index in [0, 1, 250_000_000, 999_999_999] {
                let at = index as u64 * 20;
                let place = i64::from(crate::geometry::place_from(origin, at));
                let (across, down) = lists.beyond(id(), index, ScrollOffset::new(0, origin));
                assert_eq!(across, 0);
                assert_eq!(origin.checked_add_signed(place + down), Some(at), "{index}");
                assert_eq!(down == 0, origin.abs_diff(at) <= 1 << 29, "{index} from {origin}");
            }
        }
        let other = NodeId::from_key("other");
        assert_eq!(lists.beyond(other, 0, ScrollOffset::new(0, 1 << 40)), (0, 0), "no list");
    }

    #[test]
    fn measuring_an_item_moves_the_offsets_after_it() {
        let mut lists = VirtualLists::default();
        lists.sync(&list(100, ItemExtent::Estimated(20)));
        assert!(lists.record(&[MeasuredItem { list: id(), index: 0, extent: 60 }]));
        assert_eq!(lists.extents()[&id()].offset_of(1), 60);
        assert!(
            !lists.record(&[MeasuredItem { list: id(), index: 0, extent: 60 }]),
            "the same measurement twice must not trigger another layout pass"
        );
    }

    #[test]
    fn a_fixed_list_learns_nothing_from_measuring() {
        let mut lists = VirtualLists::default();
        lists.sync(&list(100, ItemExtent::Fixed(20)));
        assert!(!lists.record(&[MeasuredItem { list: id(), index: 0, extent: 999 }]));
    }

    #[test]
    fn growing_a_list_keeps_what_it_measured() {
        let mut lists = VirtualLists::default();
        lists.sync(&list(100, ItemExtent::Estimated(20)));
        lists.record(&[MeasuredItem { list: id(), index: 0, extent: 60 }]);
        lists.sync(&list(200, ItemExtent::Estimated(20)));
        assert_eq!(lists.extents()[&id()].count(), 200);
        assert_eq!(lists.extents()[&id()].offset_of(1), 60, "the measured row is still 60 long");
    }

    #[test]
    fn changing_the_extent_policy_starts_the_measurements_over() {
        let mut lists = VirtualLists::default();
        lists.sync(&list(100, ItemExtent::Estimated(20)));
        lists.record(&[MeasuredItem { list: id(), index: 0, extent: 60 }]);
        lists.sync(&list(100, ItemExtent::Fixed(30)));
        assert_eq!(lists.extents()[&id()].offset_of(1), 30);
    }

    #[test]
    fn a_removed_list_stops_being_tracked() {
        let mut lists = VirtualLists::default();
        lists.sync(&list(100, ItemExtent::Fixed(20)));
        let empty = TreeSnapshot::from_node(&Node::label("nothing", "")).expect("a valid tree");
        lists.sync(&empty);
        assert!(lists.is_empty());
        assert!(lists.extents().is_empty());
    }

    #[test]
    fn an_anchor_puts_the_same_item_back_under_the_same_pixel() {
        let mut lists = VirtualLists::default();
        lists.sync(&list(100, ItemExtent::Fixed(20)));
        // Scrolled to row 5, with 3 px of it above the viewport.
        lists.capture_anchors(
            |_| ScrollOffset::new(0, 103),
            |_, index| Some(NodeId::from_key(&format!("row-{index}"))),
        );
        // Ten rows were inserted above it, so it is row 15 now.
        let resolved = lists.resolve_anchors(|_| Some(15));
        assert_eq!(resolved, vec![(id(), ScrollOffset::new(0, 303))]);
        assert!(lists.resolve_anchors(|_| Some(15)).is_empty(), "an anchor is used once");
    }
}
