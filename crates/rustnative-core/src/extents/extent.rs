//! Where each item in a virtual list starts, and how long the whole list
//! is.
//!
//! A virtual list knows how many items it has but has only ever *seen* the
//! handful it realized, so two questions have to be answerable for an item
//! that was never measured: where does item `n` begin, and which item is at
//! offset `y`? [`ExtentCache`] answers both.
//!
//! # Two shapes, because two costs
//!
//! A list of uniformly sized items needs no storage at all: every answer is
//! a multiplication or a division. A list of estimated items is the
//! estimate times the item count, corrected by what was measured, so it
//! stores only the measurements: a sparse sum tree over the item indices
//! whose nodes exist only on the paths to measured items. Recording a
//! measurement, summing a prefix, and finding the item at an offset are
//! `O(log n)`; memory, building a cache, and changing the item count cost
//! nothing per *unmeasured* item, so a list of a hundred million items
//! costs what its realized items cost (L3-F43).
//!
//! # Memory
//!
//! A tree node is 32 bytes (two `usize` child indices and an `i128` sum).
//! Recording one item creates at most one node per level of the tree —
//! `log2` of the item count rounded up, so 24 for ten million items and
//! 64 at most — and items measured near each other share all but the last
//! few levels. A list's realized items are a contiguous window, so `m`
//! measured items cost at most about `32 × (2m + log2 n)` bytes (a window's
//! paths share all but their lowest levels): a few kilobytes for

//! a screenful, whatever the item count. The worst case, items measured far
//! apart, is `32 × log2 n` bytes each (under 1 KiB for ten million items).
//! A node whose difference returns to zero (an item re-measured at the
//! estimate) is not freed when it happens; nodes are freed only when the
//! list shrinks, which drops the items past the new end and compacts the
//! tree.
//!
//! # Saturation
//!
//! Extents are summed exactly (in `i128`) and returned as `u64`, saturating
//! at 2^53 pixels: the integers a browser's numbers and a GTK adjustment hold
//! exactly. Every item of a list shorter than that — 375 trillion rows of 24
//! pixels — can be scrolled to on every host
//! ([`LayoutResult::origin`](crate::LayoutResult::origin)).

// Index and width arithmetic runs in `u128`/`i128`, which hold every
// `usize` index and every exact sum; each cast back is range-checked or
// clamped first (`saturate`).
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "sums are kept in a wider type and each cast back is range-checked or clamped first (`saturate`), as said above"
)]

use super::{ItemExtent, ScrollAnchor};
use crate::geometry::MAX_LENGTH;
use crate::identity::NodeId;

/// Where every item in one virtual list starts.
///
/// Built from the list's [`ItemExtent`] policy and refined by
/// [`record`](Self::record) as the backend measures the items it realizes.
///
/// # Example
///
/// ```
/// use rustnative_core::{ExtentCache, ItemExtent};
///
/// // 100,000 rows, estimated at 24 px until measured.
/// let mut extents = ExtentCache::new(100_000, ItemExtent::Estimated(24));
/// assert_eq!(extents.offset_of(10), 240);
///
/// // The backend realized row 0 and it came out taller than estimated.
/// extents.record(0, 40);
/// assert_eq!(extents.offset_of(10), 40 + 9 * 24, "only the measured row changed");
/// assert_eq!(extents.index_at(40), 1, "row 1 now starts where row 0 ends");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtentCache {
    kind: Kind,
    /// Where the list was last known to be scrolled, along its axis.
    offset: u64,
    /// The item to hold still across the render in flight, if one was
    /// captured (see [`VirtualLists::capture_anchors`]).
    ///
    /// [`VirtualLists::capture_anchors`]: crate::VirtualLists::capture_anchors
    anchor: Option<ScrollAnchor>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    /// Every item is exactly `extent` long, so nothing is stored per item.
    Uniform { count: usize, extent: u32 },
    /// Items start at `estimate` and are corrected as they are measured.
    Measured { estimate: u32, count: usize, tree: Sparse },
}

/// A sum tree over item indices `0..width`, `width` a power of two, that
/// holds each measured item's difference from the estimate. Node `0` is the
/// root; a missing child (index `0`, which no child can be) is a range in
/// which nothing was measured.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sparse {
    width: u128,
    nodes: Vec<SumNode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct SumNode {
    children: [usize; 2],
    /// The sum of `measured - estimate` over the node's range.
    delta: i128,
}

impl Sparse {
    fn new(count: usize) -> Self {
        let mut tree = Self { width: 1, nodes: vec![SumNode::default()] };
        tree.grow_to(count);
        tree
    }

    /// Widens the range to hold `count` items: the old root becomes the
    /// left half of a new one, so nothing measured moves.
    fn grow_to(&mut self, count: usize) {
        while self.width < count as u128 {
            let old = self.nodes[0];
            let moved = self.push(old);
            self.nodes[0] = SumNode { children: [moved, 0], delta: old.delta };
            self.width *= 2;
        }
    }

    fn push(&mut self, node: SumNode) -> usize {
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    /// The measured difference at `index`, or `0` where none was recorded.
    fn delta_at(&self, index: usize) -> i128 {
        let (mut node, mut low, mut width) = (0usize, 0u128, self.width);
        while width > 1 {
            width /= 2;
            let side = usize::from(index as u128 >= low + width);
            low += width * side as u128;
            node = self.nodes[node].children[side];
            if node == 0 {
                return 0;
            }
        }
        self.nodes[node].delta
    }

    /// Adds `change` to `index`'s difference, creating its path.
    fn add(&mut self, index: usize, change: i128) {
        let (mut node, mut low, mut width) = (0usize, 0u128, self.width);
        self.nodes[0].delta += change;
        while width > 1 {
            width /= 2;
            let side = usize::from(index as u128 >= low + width);
            low += width * side as u128;
            let mut child = self.nodes[node].children[side];
            if child == 0 {
                child = self.push(SumNode::default());
                self.nodes[node].children[side] = child;
            }
            node = child;
            self.nodes[node].delta += change;
        }
    }

    /// The sum of the first `count` items' extents.
    fn prefix(&self, estimate: u32, count: usize) -> i128 {
        let count = count as u128;
        let mut sum = i128::from(estimate) * count as i128;
        let (mut node, mut width, mut left) = (0usize, self.width, count);
        // Walk down, adding every whole left subtree the prefix covers.
        loop {
            let SumNode { children, delta } = self.nodes[node];
            if left == width {
                return sum + delta;
            }
            if left == 0 || width == 1 {
                return sum;
            }
            width /= 2;
            if left > width {
                sum += self.delta_of(children[0]);
                left -= width;
                node = children[1];
            } else {
                node = children[0];
            }
            if node == 0 {
                return sum;
            }
        }
    }

    fn delta_of(&self, node: usize) -> i128 {
        if node == 0 { 0 } else { self.nodes[node].delta }
    }

    /// The first index whose end lies past `offset`: zero-length items
    /// are skipped, and an offset past everything gives `width`.
    fn search(&self, estimate: u32, offset: u128) -> u128 {
        let estimate = i128::from(estimate);
        // A range with nothing measured in it: every item is the estimate.
        let uniform = |low: u128, width: u128, remaining: i128| {
            if estimate == 0 {
                low + width
            } else {
                low + ((remaining / estimate) as u128).min(width)
            }
        };
        let (mut node, mut low, mut width, mut remaining) =
            (0usize, 0u128, self.width, offset as i128);
        loop {
            let SumNode { children, delta } = self.nodes[node];
            if width == 1 {
                return if estimate + delta <= remaining { low + 1 } else { low };
            }
            width /= 2;
            let left_total = estimate * width as i128 + self.delta_of(children[0]);
            let next = if left_total <= remaining {
                remaining -= left_total;
                low += width;
                children[1]
            } else {
                children[0]
            };
            if next == 0 {
                return uniform(low, width, remaining);
            }
            node = next;
        }
    }

    /// Forgets every measurement at or after `from`, keeping only the
    /// nodes still on a measured path.
    fn clear_from(&mut self, from: usize) {
        /// Clears `node`'s range from `from` on, returning the difference
        /// it removed.
        fn clear(nodes: &mut [SumNode], node: usize, width: u128, from: u128) -> i128 {
            let entry = nodes[node];
            if from == 0 {
                nodes[node] = SumNode::default();
                return entry.delta;
            }
            if width == 1 {
                return 0;
            }
            let half = width / 2;
            let [left, right] = entry.children;
            let mut removed = 0;
            if right != 0 {
                removed += clear(nodes, right, half, from.saturating_sub(half));
            }
            if from < half && left != 0 {
                removed += clear(nodes, left, half, from);
            }
            nodes[node].delta -= removed;
            removed
        }
        clear(&mut self.nodes, 0, self.width, from as u128);
        // Copy out the nodes that still carry a measurement.
        let mut kept = Self { width: self.width, nodes: vec![SumNode::default()] };
        let mut pending = vec![(0, 0)];
        while let Some((old, new)) = pending.pop() {
            let SumNode { children, delta } = self.nodes[old];
            kept.nodes[new].delta = delta;
            for (side, child) in children.into_iter().enumerate() {
                if child != 0 && self.nodes[child] != SumNode::default() {
                    let copy = kept.push(SumNode::default());
                    kept.nodes[new].children[side] = copy;
                    pending.push((child, copy));
                }
            }
        }
        *self = kept;
    }
}

impl ExtentCache {
    /// A cache for `count` items sized by `extent`.
    #[must_use]
    pub fn new(count: usize, extent: ItemExtent) -> Self {
        let kind = match extent {
            ItemExtent::Fixed(extent) => Kind::Uniform { count, extent },
            ItemExtent::Estimated(estimate) => {
                Kind::Measured { estimate, count, tree: Sparse::new(count) }
            }
        };
        Self { kind, offset: 0, anchor: None }
    }

    /// Records that the list is scrolled to `offset`, and which item is to
    /// stay where it is on the screen across the next layout.
    pub(crate) fn scrolled_to(&mut self, offset: u64, anchor: Option<ScrollAnchor>) {
        self.offset = offset;
        self.anchor = anchor;
    }

    /// Gives up the anchor, if one is held.
    pub(crate) fn take_anchor(&mut self) -> Option<ScrollAnchor> {
        self.anchor.take()
    }

    /// Where the list will be scrolled once it is laid out: at its anchored
    /// item, wherever `index_of` says that is now, or where it was. Never
    /// past the end of the items.
    pub(crate) fn scrolled(&self, index_of: impl Fn(NodeId) -> Option<usize>) -> u64 {
        let anchored = self.anchor.and_then(|anchor| anchor.resolve(self, index_of));
        anchored.unwrap_or(self.offset).min(self.total())
    }

    /// How many items this cache covers.
    #[must_use]
    pub fn count(&self) -> usize {
        match &self.kind {
            Kind::Uniform { count, .. } | Kind::Measured { count, .. } => *count,
        }
    }

    /// Grows or shrinks the cache to `count` items, keeping what has
    /// already been measured about the items that remain.
    ///
    /// New items start at the estimate, exactly as they would have in a
    /// freshly built cache; this is what makes appending to a list cheap
    /// rather than a full remeasure.
    pub fn set_count(&mut self, count: usize) {
        match &mut self.kind {
            Kind::Uniform { count: current, .. } => *current = count,
            Kind::Measured { count: current, tree, .. } => {
                if count < *current {
                    tree.clear_from(count);
                }
                tree.grow_to(count);
                *current = count;
            }
        }
    }

    /// Records item `index`'s measured extent, reporting whether it changed
    /// anything.
    ///
    /// A cache built from [`ItemExtent::Fixed`] ignores measurements: the
    /// application stated the size, and a control that rounded itself to a
    /// different one must not silently move every item after it.
    pub fn record(&mut self, index: usize, extent: u32) -> bool {
        let Kind::Measured { estimate, count, tree } = &mut self.kind else {
            return false;
        };
        if index >= *count {
            return false;
        }
        let current = i128::from(*estimate) + tree.delta_at(index);
        let change = i128::from(extent) - current;
        if change == 0 {
            return false;
        }
        tree.add(index, change);
        true
    }

    /// Where item `index` starts, measured from the first item.
    ///
    /// An index past the end returns [`Self::total`], which is where a
    /// hypothetical item after the last one would begin.
    #[must_use]
    pub fn offset_of(&self, index: usize) -> u64 {
        match &self.kind {
            Kind::Uniform { count, extent } => {
                saturate(i128::from(*extent) * index.min(*count) as i128)
            }
            Kind::Measured { estimate, count, tree } => {
                saturate(tree.prefix(*estimate, index.min(*count)))
            }
        }
    }

    /// How long item `index` is, or `0` for an index past the end.
    #[must_use]
    pub fn extent_of(&self, index: usize) -> u32 {
        match &self.kind {
            Kind::Uniform { count, extent } => {
                if index < *count {
                    *extent
                } else {
                    0
                }
            }
            Kind::Measured { estimate, count, tree } => {
                if index < *count {
                    // What was recorded for it, or the estimate: a `u32`.
                    let extent = i128::from(*estimate) + tree.delta_at(index);
                    u32::try_from(extent).unwrap_or_default()
                } else {
                    0
                }
            }
        }
    }

    /// The item containing `offset`, clamped to the last item.
    ///
    /// Items of zero extent are skipped rather than returned: an offset
    /// landing exactly where a zero-length item "is" belongs to the next
    /// item that actually occupies space.
    #[must_use]
    pub fn index_at(&self, offset: u64) -> usize {
        let count = self.count();
        if count == 0 {
            return 0;
        }
        let index = match &self.kind {
            Kind::Uniform { extent, .. } => offset
                .checked_div(u64::from(*extent))
                .map_or(0, |index| usize::try_from(index).unwrap_or(usize::MAX)),
            Kind::Measured { estimate, tree, .. } => {
                usize::try_from(tree.search(*estimate, u128::from(offset))).unwrap_or(usize::MAX)
            }
        };
        index.min(count - 1)
    }

    /// The total length of every item together.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.offset_of(self.count())
    }
}

/// Saturates an exact sum of extents into the offsets this module exposes.
fn saturate(value: i128) -> u64 {
    value.clamp(0, i128::from(MAX_LENGTH)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixed_list_needs_no_storage_and_answers_by_arithmetic() {
        let extents = ExtentCache::new(1_000_000, ItemExtent::Fixed(20));
        assert_eq!(extents.offset_of(999_999), 19_999_980);
        assert_eq!(extents.index_at(19_999_980), 999_999);
        assert_eq!(extents.total(), 20_000_000);
    }

    #[test]
    fn a_fixed_list_ignores_measurements() {
        let mut extents = ExtentCache::new(10, ItemExtent::Fixed(20));
        assert!(!extents.record(3, 45), "the application stated this size");
        assert_eq!(extents.offset_of(4), 80);
    }

    #[test]
    fn measurements_move_every_later_item_and_nothing_before_it() {
        let mut extents = ExtentCache::new(5, ItemExtent::Estimated(10));
        assert!(extents.record(2, 30));
        assert_eq!(extents.offset_of(0), 0);
        assert_eq!(extents.offset_of(2), 20, "items before the measured one do not move");
        assert_eq!(extents.offset_of(3), 50, "items after it shift by the difference");
        assert_eq!(extents.total(), 70);
    }

    #[test]
    fn recording_the_same_extent_twice_reports_no_change() {
        let mut extents = ExtentCache::new(3, ItemExtent::Estimated(10));
        assert!(extents.record(1, 12));
        assert!(!extents.record(1, 12), "nothing to recompute");
    }

    #[test]
    fn an_offset_inside_an_item_resolves_to_that_item() {
        let mut extents = ExtentCache::new(4, ItemExtent::Estimated(10));
        extents.record(1, 50);
        assert_eq!(extents.index_at(0), 0);
        assert_eq!(extents.index_at(9), 0);
        assert_eq!(extents.index_at(10), 1, "exactly on the boundary is the later item");
        assert_eq!(extents.index_at(59), 1);
        assert_eq!(extents.index_at(60), 2);
    }

    #[test]
    fn an_offset_past_the_end_clamps_to_the_last_item() {
        let extents = ExtentCache::new(3, ItemExtent::Estimated(10));
        assert_eq!(extents.index_at(u64::MAX), 2);
    }

    #[test]
    fn an_empty_list_has_no_extent_and_no_items() {
        let extents = ExtentCache::new(0, ItemExtent::Estimated(10));
        assert_eq!(extents.total(), 0);
        assert_eq!(extents.index_at(0), 0);
        assert_eq!(extents.offset_of(5), 0);
    }

    #[test]
    fn growing_keeps_what_was_already_measured() {
        let mut extents = ExtentCache::new(3, ItemExtent::Estimated(10));
        extents.record(0, 25);
        extents.set_count(6);
        assert_eq!(extents.count(), 6);
        assert_eq!(extents.offset_of(1), 25, "the measured first item is still 25 long");
        assert_eq!(extents.total(), 25 + 5 * 10);
    }

    #[test]
    fn shrinking_drops_the_items_that_are_gone() {
        let mut extents = ExtentCache::new(6, ItemExtent::Estimated(10));
        extents.record(5, 99);
        extents.set_count(3);
        assert_eq!(extents.total(), 30);
    }

    #[test]
    fn zero_extent_items_do_not_swallow_an_offset() {
        let mut extents = ExtentCache::new(4, ItemExtent::Estimated(10));
        extents.record(1, 0);
        extents.record(2, 0);
        assert_eq!(extents.index_at(10), 3, "the first item that occupies offset 10");
    }

    // L3-F43: an estimated list stores only what it measured, so its cost
    // does not depend on how many items it has.
    #[test]
    fn an_estimated_list_of_any_length_stores_only_its_measurements() {
        let mut extents = ExtentCache::new(usize::MAX, ItemExtent::Estimated(24));
        assert_eq!(extents.offset_of(1_000_000_000), 24_000_000_000);
        assert_eq!(extents.index_at(24_000_000_000), 1_000_000_000);
        assert!(extents.record(usize::MAX - 1, 10));
        assert_eq!(extents.extent_of(usize::MAX - 1), 10);
        assert_eq!(extents.index_at(48), 2);
        extents.set_count(10);
        assert!(extents.record(3, 50));
        assert_eq!(extents.offset_of(4), 3 * 24 + 50);
        assert_eq!(extents.total(), 9 * 24 + 50);
        assert_eq!(extents.index_at(3 * 24 + 49), 3);
        assert_eq!(extents.index_at(3 * 24 + 50), 4);
        extents.set_count(3);
        extents.set_count(10);
        assert_eq!(extents.extent_of(3), 24, "a dropped measurement does not come back");
    }

    #[test]
    fn a_pathological_list_saturates_instead_of_wrapping() {
        let extents = ExtentCache::new(usize::MAX, ItemExtent::Fixed(u32::MAX));
        assert_eq!(extents.total(), MAX_LENGTH);
    }

    // L3-F43: past 2^31 and 2^32 pixels, to the last item and back.
    #[test]
    fn every_item_of_a_long_list_has_its_own_offset() {
        for extent in [ItemExtent::Fixed(24), ItemExtent::Estimated(24)] {
            let extents = ExtentCache::new(200_000_000, extent);
            for index in [89_478_485, 89_478_486, 178_956_971, 199_999_999] {
                assert_eq!(extents.offset_of(index), index as u64 * 24);
                assert_eq!(extents.index_at(index as u64 * 24 + 23), index);
            }
            assert_eq!(extents.total(), 4_800_000_000);
        }
    }
}
