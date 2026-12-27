//! The platform-independent layout pass.
//!
//! Layout runs as a separate phase after reconciliation (see
//! `crate::reconcile`), consuming a [`crate::reconcile::TreeSnapshot`] and
//! producing absolute-within-parent rectangles, clip regions, content sizes,
//! and scroll ranges. A platform backend applies the result to native
//! objects; nothing in this module talks to a platform.
//!
//! # Overflow safety
//!
//! Every arithmetic operation in this module is saturating rather than
//! wrapping or panicking. An application can put arbitrarily large values
//! into `LayoutStyle`/`Constraints` (deliberately or through a bug), and a
//! production layout engine must degrade to a clamped, still-rectangular
//! geometry rather than let a single pathological node crash the whole
//! layout pass — see the standards audit's P1.19 finding, "integer-overflow
//! hazards".
//!
//! # A note on this module's `i32`/`u32` casts
//!
//! This module works in `i32` internally (negative intermediate values —
//! e.g. "how much space is left after subtracting margins" before it's
//! floored at zero — are a normal, meaningful part of the arithmetic) but
//! exchanges `u32` at its [`crate::layout::Size`] boundary. Every
//! `as u32`/`as i32` cast in this file is preceded by an explicit
//! `.max(0)`/`.min(i32::MAX as _)` that establishes the value is in range
//! for the target type — an invariant this module's own tests
//! (`extreme_constraints_do_not_panic_or_produce_negative_geometry`) check
//! directly, but that `clippy::cast_sign_loss`/`cast_possible_wrap`/
//! `cast_possible_truncation` cannot see through a `.max(0)` call to prove
//! statically. Allowed at the module level rather than per cast site, since
//! re-litigating the same already-tested invariant at every one of this
//! module's several dozen casts would be pure noise, not added safety.
#![expect(
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    reason = "every cast is preceded by a `.max(0)`/`.min` establishing its range, as the module docs say"
)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use super::measure::{DefaultIntrinsicMeasurer, IntrinsicMeasurer};
use crate::extents::{Axis, ExtentCache, ItemExtent, VirtualListStyle};
use crate::geometry::{
    Alignment, Constraints, ContentSize, EdgeInsets, HOST_LENGTH, Overflow, Rect,
    ResolvedContainerStyle, ScrollOffset, Size, SizeMode, origin_near, place_from,
};
use crate::identity::NodeId;
use crate::node::NodeKind;
use crate::reconcile::{TreeDiff, TreeNode, TreeOp, TreeSnapshot, only_text_can_move, tally};

/// Whether the most recent tree diff requires a full relayout.
///
/// Currently a coarse on/off flag; see [`crate::reconcile::TreeDiff`] for the
/// change-classification (layout-affecting vs. paint-only vs.
/// accessibility-only) that decides when `full` is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LayoutInvalidation {
    /// Whether every node's geometry must be recomputed from scratch.
    pub full: bool,
}

impl LayoutInvalidation {
    /// No relayout is required.
    #[must_use]
    pub const fn none() -> Self {
        Self { full: false }
    }
    /// A full relayout is required.
    #[must_use]
    pub const fn full() -> Self {
        Self { full: true }
    }
}

/// The complete output of one layout pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LayoutResult {
    /// Every node's rectangle, in its native parent's local coordinate
    /// space (children never inherit an ancestor's absolute position; see
    /// the module-level coordinate-space contract this mirrors from the
    /// original single-file design). An item of a virtual list is placed
    /// from its list's [`Self::origin`].
    pub rects: HashMap<NodeId, Rect>,
    /// Clip regions for containers whose overflow is not `Visible`.
    pub clips: HashMap<NodeId, Rect>,
    /// Each container's *unscrolled* content size — this must never be
    /// affected by the container's current scroll offset, or scrolling
    /// would feed back into its own available range.
    pub content_sizes: HashMap<NodeId, ContentSize>,
    /// `content_size - viewport_size` (floored at zero) for every
    /// container, i.e. how far it can scroll along each axis.
    pub scroll_ranges: HashMap<NodeId, ContentSize>,
    /// Where each virtual list's items are placed from (see
    /// [`Self::origin`]).
    pub origins: HashMap<NodeId, ScrollOffset>,
    /// What each realized virtual-list item actually measured, for a
    /// backend to feed back into that list's [`ExtentCache`] (see
    /// [`MeasuredItem`]).
    ///
    /// Empty unless the tree contains a virtual list whose items are
    /// [`ItemExtent::Estimated`]: a list that states its item size has
    /// nothing to learn from measuring one.
    pub measured_items: Vec<MeasuredItem>,
}

impl LayoutResult {
    /// Each node's effective layout direction: its own override, else its
    /// parent's, with the window root taking `base`.
    #[must_use]
    pub fn directions(
        snapshot: &TreeSnapshot,
        base: super::LayoutDirection,
    ) -> HashMap<NodeId, super::LayoutDirection> {
        let mut directions = HashMap::new();
        for node in snapshot.ordered_nodes() {
            let inherited =
                node.parent.and_then(|parent| directions.get(&parent).copied()).unwrap_or(base);
            directions.insert(node.id, node.layout.direction.unwrap_or(inherited));
        }
        directions
    }

    /// The place in `id`'s content that its children's rectangles count
    /// from: the start of the content, except in a virtual list scrolled so
    /// far that a coordinate from there would not be exact on every host.
    ///
    /// A container scrolled to `offset` shows its children moved by
    /// [`offset.shift(origin)`](ScrollOffset::shift), or by
    /// [`offset.physical_shift(origin, direction)`](ScrollOffset::physical_shift)
    /// where they are at [`Self::physical_rects`]. The origin is near where
    /// the list is scrolled and follows it a step at a time, whatever items
    /// are realized, and the children's rectangles move with it: a child
    /// whose list's origin moved has not itself moved.
    #[must_use]
    pub fn origin(&self, id: NodeId) -> ScrollOffset {
        self.origins.get(&id).copied().unwrap_or_default()
    }

    /// `id`'s effective layout direction, as [`Self::directions`] has it,
    /// found by walking up from the node.
    #[must_use]
    pub fn direction_of(
        snapshot: &TreeSnapshot,
        base: super::LayoutDirection,
        id: NodeId,
    ) -> super::LayoutDirection {
        let mut current = snapshot.get(id);
        while let Some(node) = current {
            if let Some(own) = node.layout.direction {
                return own;
            }
            current = node.parent.and_then(|parent| snapshot.get(parent));
        }
        base
    }

    /// The size of the native view that holds `id`'s children, for a host
    /// that scrolls one inside another and starts it at `origin`: the
    /// content that follows, which for a long virtual list is only as much
    /// as leaves room to scroll until the origin moves again.
    #[must_use]
    pub fn host_size(&self, id: NodeId, origin: ScrollOffset) -> Size {
        let content = self.content_sizes.get(&id).copied().unwrap_or_default();
        let limit = if self.origins.contains_key(&id) { HOST_LENGTH } else { i32::MAX as u64 };
        let length = |total: u64, from: u64| total.saturating_sub(from).min(limit) as u32;
        Size::new(length(content.width, origin.x), length(content.height, origin.y))
    }

    /// How far right of its [`Self::physical_rect`] a host that scrolls one
    /// view inside another places each child of the container `id`, laid out
    /// in `direction`. Right to left, content that is wider than the
    /// container runs out of it to the left, where such a view shows
    /// nothing: the view is [`Self::host_size`] wide, and the content starts
    /// at its right end. Zero from left to right.
    #[must_use]
    pub fn host_inset(&self, id: NodeId, direction: super::LayoutDirection) -> i32 {
        if !direction.is_rtl() {
            return 0;
        }
        let shown = self.rects.get(&id).map_or(0, |rect| rect.size().width);
        let width = self.host_size(id, self.origin(id)).width;
        i32::try_from(width.saturating_sub(shown)).unwrap_or(i32::MAX)
    }

    /// [`Self::physical_rects`] for one node, without visiting the rest of
    /// the tree: its parent's direction is found by walking up from the
    /// parent (L3-F30).
    #[must_use]
    pub fn physical_rect(
        &self,
        snapshot: &TreeSnapshot,
        base: super::LayoutDirection,
        id: NodeId,
    ) -> Option<Rect> {
        let rect = *self.rects.get(&id)?;
        let Some(parent) = snapshot.get(id).and_then(|node| node.parent) else {
            return Some(rect);
        };
        if Self::direction_of(snapshot, base, parent).is_rtl() {
            return Some(self.mirrored(parent, rect));
        }
        Some(rect)
    }

    /// `rect`, a child of `parent`, reflected within its parent's own width:
    /// what the parent shows at offset zero is its content's start, so
    /// content wider than the parent runs out of it at the left. The width
    /// of the content takes no part, and neither does the origin.
    fn mirrored(&self, parent: NodeId, mut rect: Rect) -> Rect {
        let Some(parent_rect) = self.rects.get(&parent) else { return rect };
        let far = i64::from(rect.x) + i64::from(rect.width);
        rect.x = (i64::from(parent_rect.width) - far)
            .clamp(i32::MIN.into(), i64::from(i32::MAX) - i64::from(rect.size().width))
            as i32;
        rect
    }

    /// The rectangles as a host *without* its own mirroring must place
    /// them: every child of a right-to-left container reflected about the
    /// middle of that container, so start is on the right. Scrolled, they
    /// move by [`ScrollOffset::physical_shift`].
    ///
    /// [`Self::rects`] are logical — start is always the left edge of the
    /// parent — which is what a host that mirrors for itself (Windows'
    /// `WS_EX_LAYOUTRTL`, a browser's `dir="rtl"`) wants: handing it
    /// mirrored rectangles would mirror twice. A host that does not (the
    /// headless backend, a terminal) applies this instead. One layout
    /// model, and the mirroring is applied exactly once, by whichever layer
    /// owns it (`PLAN.md` Milestone 39).
    ///
    /// ```
    /// use rustnative_core::{
    ///     LayoutDirection, LayoutEngine, LayoutResult, LayoutStyle, Node, NodeId, RowStyle, Size,
    ///     SizeMode, TreeSnapshot,
    /// };
    ///
    /// let fixed = LayoutStyle::new().width(SizeMode::Fixed(40));
    /// let row = Node::row_with_layout(
    ///     "row",
    ///     [Node::label_with_layout("first", "1", fixed), Node::label_with_layout("second", "2", fixed)],
    ///     LayoutStyle::new(),
    ///     RowStyle::new().gap(0),
    /// );
    /// let snapshot = TreeSnapshot::from_node(&row)?;
    /// let result = LayoutEngine::new().layout_result_with(
    ///     &snapshot,
    ///     Size::new(200, 50),
    ///     &rustnative_core::DefaultIntrinsicMeasurer,
    ///     &Default::default(),
    /// );
    /// let physical = result.physical_rects(&snapshot, LayoutDirection::Rtl);
    /// // In right-to-left, the first child sits at the right edge.
    /// let first = physical[&NodeId::from_key("first")];
    /// assert_eq!(first.x + first.width, 200 - RowStyle::new().padding.start);
    ///
    /// // The same row in markup:
    /// let markup = rustnative_core::rsx! {
    ///     <Row key="row" gap=0>
    ///         <Label key="first" text="1" width={SizeMode::Fixed(40)} />
    ///         <Label key="second" text="2" width={SizeMode::Fixed(40)} />
    ///     </Row>
    /// };
    /// assert_eq!(markup, row);
    /// # Ok::<(), rustnative_core::TreeError>(())
    /// ```
    #[must_use]
    pub fn physical_rects(
        &self,
        snapshot: &TreeSnapshot,
        base: super::LayoutDirection,
    ) -> HashMap<NodeId, Rect> {
        let directions = Self::directions(snapshot, base);
        let mut physical = self.rects.clone();
        for node in snapshot.ordered_nodes() {
            let Some(parent) = node.parent else { continue };
            if !directions.get(&parent).is_some_and(|direction| direction.is_rtl()) {
                continue;
            }
            if let Some(rect) = physical.get_mut(&node.id) {
                *rect = self.mirrored(parent, *rect);
            }
        }
        physical
    }
}

/// One realized virtual-list item's measured extent along its list's axis.
///
/// Layout places items at the offsets the list's [`ExtentCache`] currently
/// implies, and reports what each one measured. A backend records those
/// measurements and lays out again if any of them moved an offset — one
/// extra pass, after which the cache and the measurements agree and the
/// pass is idempotent. This is what "incremental measurement" means here:
/// a list of a hundred thousand items learns the size of the twenty it
/// realized, not of the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeasuredItem {
    /// The virtual list the item belongs to.
    pub list: NodeId,
    /// Which item of that list it realizes.
    pub index: usize,
    /// How long its slot measured along the list's axis: its box plus its
    /// margin on that axis, which is what the list's offsets sum.
    pub extent: u32,
}

/// Computes absolute-within-parent geometry for a [`TreeSnapshot`]; see
/// the module-level documentation for the full contract.
///
/// # Example
///
/// ```
/// use rustnative_core::{
///     Constraints, LayoutEngine, LayoutStyle, Node, NodeId, Size, SizeMode, TreeSnapshot,
/// };
///
/// let tree = Node::column(
///     "root",
///     [
///         Node::label_with_layout(
///             "header",
///             "Header",
///             LayoutStyle::new().height(SizeMode::Fixed(40)),
///         ),
///         Node::label_with_layout(
///             "body",
///             "Body",
///             LayoutStyle::new()
///                 .width(SizeMode::Fill)
///                 .constraints(Constraints::new().with_min_width(120)),
///         ),
///     ],
/// );
///
/// let snapshot = TreeSnapshot::from_node(&tree)?;
/// let rects = LayoutEngine::new().layout(&snapshot, Size::new(320, 240));
///
/// let header = rects[&NodeId::from_key("header")];
/// assert_eq!(header.height, 40, "a fixed height is honored exactly");
///
/// // A declared minimum is honored even where it would not fit, which is
/// // what makes a scrollable container possible.
/// let narrow = LayoutEngine::new().layout(&snapshot, Size::new(20, 240));
/// assert!(narrow[&NodeId::from_key("body")].width >= 120);
///
/// // The same tree in markup:
/// let markup = rustnative_core::rsx! {
///     <Column key="root">
///         <Label key="header" text="Header" height={SizeMode::Fixed(40)} />
///         <Label key="body" text="Body" width={SizeMode::Fill} constraints={Constraints::new().with_min_width(120)} />
///     </Column>
/// };
/// assert_eq!(markup, tree);
/// # Ok::<(), rustnative_core::TreeError>(())
/// ```
#[derive(Debug, Default)]
pub struct LayoutEngine;

impl LayoutEngine {
    /// Creates a layout engine.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Lays out `snapshot` within `size` using the default intrinsic-size
    /// measurer, returning each node's rectangle.
    #[must_use]
    pub fn layout(&self, snapshot: &TreeSnapshot, size: Size) -> HashMap<NodeId, Rect> {
        self.layout_with(snapshot, size, &DefaultIntrinsicMeasurer)
    }

    /// Lays out `snapshot` within `size` using `measurer` for any node
    /// whose size depends on measuring its own content (e.g. `Auto`-sized
    /// text), returning each node's rectangle. See
    /// [`Self::layout_result_with`] for the complete [`LayoutResult`]
    /// (clip regions, content sizes, and scroll ranges as well).
    pub fn layout_with<M: IntrinsicMeasurer>(
        &self,
        snapshot: &TreeSnapshot,
        size: Size,
        measurer: &M,
    ) -> HashMap<NodeId, Rect> {
        self.layout_result_with(snapshot, size, measurer, &HashMap::new()).rects
    }

    /// Runs a full layout pass.
    ///
    /// `extents` supplies each virtual list's [`ExtentCache`] — what the
    /// backend has measured about that list's items so far — keyed by the
    /// list's node. A list with no entry (or one whose cache disagrees with
    /// the item count the tree now declares) is laid out from the estimate
    /// its [`VirtualListStyle`] states, so a core-only caller needs to
    /// supply nothing.
    ///
    /// A scroll offset is a viewport transform a backend applies when
    /// placing native objects, not an input to how much content there is or
    /// how large it naturally wants to be (see
    /// [`LayoutResult::content_sizes`]). It decides one thing, where a
    /// virtual list's children count from ([`LayoutResult::origin`]), and
    /// [`VirtualLists`](crate::VirtualLists) keeps it with the extents for
    /// that. A list with no entry counts from its start.
    pub fn layout_result_with<M: IntrinsicMeasurer>(
        &self,
        snapshot: &TreeSnapshot,
        size: Size,
        measurer: &M,
        extents: &HashMap<NodeId, ExtentCache>,
    ) -> LayoutResult {
        let mut cache = LayoutCache::default();
        self.relayout(&mut cache, snapshot, size, measurer, extents, None);
        cache.result
    }

    /// Lays `snapshot` out again, redoing only what `diff` — the operations
    /// that brought the snapshot to its current state since `cache` last
    /// laid it out — can have moved (L3-F30).
    ///
    /// The result is what [`Self::layout_result_with`] would give (a
    /// property test checks it against that over random edits). Natural
    /// sizes are remembered across passes and forgotten only for the nodes
    /// an operation touched and their ancestors; a subtree off those paths
    /// whose rectangle did not move keeps its geometry without being
    /// visited. Virtual lists are always laid out again, since what their
    /// items measured can change between passes without the tree changing.
    ///
    /// `diff: None` lays everything out from scratch, as does a first pass.
    /// A cache belongs to one measurer: a host whose text metrics change
    /// (a text-scale setting) calls [`LayoutCache::clear`].
    ///
    /// ```
    /// use rustnative_core::{
    ///     DefaultIntrinsicMeasurer, LayoutCache, LayoutEngine, Node, NodeId, Size, TreeSnapshot,
    /// };
    ///
    /// // single-syntax: the example is about laying out again, not about writing a tree.
    /// let view = |text: &str| Node::column("root", [Node::label("a", text), Node::label("b", "b")]);
    /// let engine = LayoutEngine::new();
    /// let mut snapshot = TreeSnapshot::from_node(&view("short"))?;
    /// let mut cache = LayoutCache::default();
    /// let size = Size::new(200, 300);
    /// engine.relayout(&mut cache, &snapshot, size, &DefaultIntrinsicMeasurer, &Default::default(), None);
    ///
    /// let diff = snapshot.update(&view("a much longer line that wraps"), None)?;
    /// let incremental = engine
    ///     .relayout(&mut cache, &snapshot, size, &DefaultIntrinsicMeasurer, &Default::default(), Some(&diff))
    ///     .clone();
    /// let full = engine.layout_result_with(&snapshot, size, &DefaultIntrinsicMeasurer, &Default::default());
    /// assert_eq!(incremental, full);
    /// # Ok::<(), rustnative_core::TreeError>(())
    /// ```
    pub fn relayout<'c, M: IntrinsicMeasurer>(
        &self,
        cache: &'c mut LayoutCache,
        snapshot: &TreeSnapshot,
        size: Size,
        measurer: &M,
        extents: &HashMap<NodeId, ExtentCache>,
        diff: Option<&TreeDiff>,
    ) -> &'c LayoutResult {
        // The cache answers only for the snapshot it knows and the measurer
        // it measured with: a diff must lead from that snapshot to this one
        // (no diff: the tree did not change since, or every diff was
        // absorbed), or everything is laid out again.
        if let Some(diff) = diff {
            cache.absorb(snapshot, diff);
        }
        let revision = measurer.revision();
        let follows = cache.generation == Some(snapshot.generation());
        let incremental = cache.laid_out && follows && cache.measured_with == Some(revision);
        if !incremental {
            cache.clear();
        }
        cache.result.measured_items.clear();
        cache.visited = std::mem::take(&mut cache.removed);
        let path = std::mem::take(&mut cache.pending);
        // A virtual list and everything above it is always visited (its
        // items may have measured differently since the last pass).
        let mut keep = HashSet::new();
        for list in &cache.lists {
            let mut current = Some(*list);
            while let Some(id) = current {
                if !keep.insert(id) {
                    break;
                }
                current = snapshot.get(id).and_then(|node| node.parent);
            }
        }
        cache.laid_out = true;
        cache.generation = Some(snapshot.generation());
        cache.measured_with = Some(revision);
        let Some(root) = snapshot.root() else {
            return &cache.result;
        };

        let root_rect = Rect::new(
            0,
            0,
            size.width.min(i32::MAX as u32) as i32,
            size.height.min(i32::MAX as u32) as i32,
        );

        let recheck = std::mem::take(&mut cache.recheck);
        let mut pass = Pass {
            snapshot,
            measurer,
            extents,
            widths: RefCell::new(std::mem::take(&mut cache.widths)),
            heights: RefCell::new(std::mem::take(&mut cache.heights)),
            parents: RefCell::new(std::mem::take(&mut cache.parents)),
            lists: RefCell::new(std::mem::take(&mut cache.lists)),
            visited: RefCell::new(std::mem::take(&mut cache.visited)),
            everything: !incremental,
            path,
            keep,
        };
        // A leaf that measures as it did keeps its place, and so does
        // everything around it: neither it nor its siblings are visited.
        for id in recheck {
            let Some(node) = snapshot.get(id) else { continue };
            if pass.measures_as_before(node) {
                continue;
            }
            let mut current = Some(id);
            while let Some(at) = current {
                tally(1);
                if !pass.path.insert(at) {
                    break;
                }
                if at != id {
                    pass.widths.borrow_mut().remove(&at);
                    pass.heights.borrow_mut().remove(&at);
                }
                current = snapshot.get(at).and_then(|node| node.parent);
            }
        }
        pass.layout_node(root, root_rect, &mut cache.result);
        cache.widths = pass.widths.into_inner();
        cache.heights = pass.heights.into_inner();
        cache.parents = pass.parents.into_inner();
        cache.lists = pass.lists.into_inner();
        cache.visited = pass.visited.into_inner();
        &cache.result
    }
}

/// Each node's natural box heights at the last few box widths asked about
/// (newest first): a pass asks a node at one or two widths, so a few
/// slots answer a pass, and a cache kept across a window resized through
/// hundreds of widths stays bounded.
type Heights = HashMap<NodeId, [Option<(Option<i32>, i32)>; 3]>;

/// What a layout keeps between passes so the next one redoes only what
/// changed (see [`LayoutEngine::relayout`]).
#[derive(Debug, Clone, Default)]
pub struct LayoutCache {
    result: LayoutResult,
    /// Each node's natural box width.
    widths: HashMap<NodeId, i32>,
    /// Each node's natural box heights, by the box width asked about.
    heights: Heights,
    /// Each laid-out node's parent, for forgetting what sits above a node
    /// that moved or went.
    parents: HashMap<NodeId, Option<NodeId>>,
    /// The virtual lists in the tree.
    lists: HashSet<NodeId>,
    laid_out: bool,
    /// The generation of the snapshot last laid out.
    generation: Option<u64>,
    /// The revision of the measurer last measured with.
    measured_with: Option<u64>,
    /// The nodes the last pass laid out, or that went: everything whose
    /// geometry may differ from the pass before.
    visited: HashSet<NodeId>,
    /// What absorbed diffs changed and the next pass must lay out: the
    /// touched nodes and their ancestors, and the nodes removed.
    pending: HashSet<NodeId>,
    removed: HashSet<NodeId>,
    /// The leaves absorbed diffs changed in nothing but maybe their text:
    /// measured again first, and laid out with what sits above them only
    /// if they measure differently.
    recheck: Vec<NodeId>,
}

impl LayoutCache {
    /// The last pass's result.
    #[must_use]
    pub fn result(&self) -> &LayoutResult {
        &self.result
    }

    /// The nodes whose geometry the last pass may have changed: each one it
    /// laid out (rather than kept), and each one an operation removed. A
    /// backend applies these and leaves every other native object where it
    /// is; after a full pass it is every node.
    #[must_use]
    pub fn changed(&self) -> &HashSet<NodeId> {
        &self.visited
    }

    /// Takes in what `diff` — the operations that just brought `snapshot`
    /// to its state, from the snapshot this cache last knew — can have
    /// moved, for the next [`LayoutEngine::relayout`] to lay out. A host
    /// absorbs every diff as it applies it, whether or not it lays out
    /// then, and passes no diff to `relayout`.
    ///
    /// A diff that does not lead from the snapshot this cache knows is a
    /// caller's mistake: loud in a debug build, and otherwise the cache
    /// starts over, so the next pass lays everything out.
    pub fn absorb(&mut self, snapshot: &TreeSnapshot, diff: &TreeDiff) {
        if !self.laid_out {
            return;
        }
        let (from, to) = diff.generations();
        let follows = self.generation == Some(from) && to == snapshot.generation();
        debug_assert!(
            follows,
            "a diff that does not lead from the snapshot this layout cache knows"
        );
        if !follows {
            self.clear();
            return;
        }
        let mut path = std::mem::take(&mut self.pending);
        self.forget(snapshot, diff, &mut path);
        self.pending = path;
        self.generation = Some(to);
    }

    /// Forgets everything, so the next pass lays out from scratch.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Forgets the natural sizes `diff` can have changed — every node an
    /// operation touched, and each one's ancestors — and the geometry of
    /// the nodes it removed, adding all of those ancestors to `path`.
    fn forget(&mut self, snapshot: &TreeSnapshot, diff: &TreeDiff, path: &mut HashSet<NodeId>) {
        let mut touched = Vec::new();
        for operation in diff.operations() {
            match operation {
                TreeOp::Update(node)
                    if is_leaf(node.kind)
                        && diff
                            .previous(node.id)
                            .is_some_and(|previous| only_text_can_move(previous, node)) =>
                {
                    self.recheck.push(node.id);
                }
                TreeOp::Insert(node) | TreeOp::Update(node) => {
                    touched.push(node.id);
                    if node.virtualization.is_some() {
                        self.lists.insert(node.id);
                    } else {
                        self.lists.remove(&node.id);
                    }
                }
                TreeOp::Move { id, .. } => {
                    touched.push(*id);
                    // Its old parent lost a child.
                    if let Some(Some(old)) = self.parents.get(id) {
                        touched.push(*old);
                    }
                }
                TreeOp::Remove(node) => {
                    if let Some(parent) = node.parent {
                        touched.push(parent);
                    }
                    self.lists.remove(&node.id);
                    self.widths.remove(&node.id);
                    self.heights.remove(&node.id);
                    self.parents.remove(&node.id);
                    self.result.rects.remove(&node.id);
                    self.result.clips.remove(&node.id);
                    self.result.content_sizes.remove(&node.id);
                    self.result.scroll_ranges.remove(&node.id);
                    self.result.origins.remove(&node.id);
                    self.removed.insert(node.id);
                    self.pending.remove(&node.id);
                }
            }
        }
        for id in touched {
            // Up through the new tree where the node is in it, else through
            // where it was.
            let mut current = Some(id);
            while let Some(at) = current {
                tally(1);
                if !path.insert(at) {
                    break;
                }
                self.widths.remove(&at);
                self.heights.remove(&at);
                current = match snapshot.get(at) {
                    Some(node) => node.parent,
                    None => self.parents.get(&at).copied().flatten(),
                };
            }
        }
    }
}

/// Whether nodes of `kind` have no children to lay out.
const fn is_leaf(kind: NodeKind) -> bool {
    !matches!(kind, NodeKind::Column | NodeKind::Row)
}

/// One layout pass: its inputs, and what it has already measured.
///
/// # Planning and placement are one computation
///
/// A container's natural size and its placement of children both come from
/// the same plan ([`Pass::column_plan`], [`Pass::row_plan`]): each child's
/// box size along both axes, with `Fixed`, `Auto`, and `Fill` resolved the
/// same way and the space a `Fill` child shares computed after every
/// sibling's own size — a fixed one included — is taken out (L3-RP7). A
/// container measured at a width therefore asks its children for exactly the
/// widths it later places them at, so measuring and placing can never
/// disagree, and the memo below answers the second asking (L3-F27).
///
/// Sizes here are a node's *box*; its margin is space outside the box,
/// added once by whoever sums siblings.
struct Pass<'a, M> {
    snapshot: &'a TreeSnapshot,
    measurer: &'a M,
    extents: &'a HashMap<NodeId, ExtentCache>,
    /// Each node's natural box width.
    widths: RefCell<HashMap<NodeId, i32>>,
    /// Each node's natural box heights, by the box width asked about.
    heights: RefCell<Heights>,
    /// Each node's parent, recorded as it is laid out.
    parents: RefCell<HashMap<NodeId, Option<NodeId>>>,
    /// The virtual lists met.
    lists: RefCell<HashSet<NodeId>>,
    /// The nodes laid out (not kept) this pass.
    visited: RefCell<HashSet<NodeId>>,
    /// Whether every node is laid out (a first or full pass), rather than
    /// only what `path` and `keep` name and what moved.
    everything: bool,
    /// The nodes something changed in or under.
    path: HashSet<NodeId>,
    /// The virtual lists and their ancestors.
    keep: HashSet<NodeId>,
}

impl<'a, M: IntrinsicMeasurer> Pass<'a, M> {
    /// The children that take part in flow: every one that is not hidden.
    fn visible_children(&self, parent: NodeId) -> Vec<&'a TreeNode> {
        self.snapshot.children_of(parent).filter(|child| !child.hidden).collect()
    }

    fn layout_node(&self, node: &TreeNode, rect: Rect, result: &mut LayoutResult) {
        // Nothing in or under it changed and it did not move: its
        // subtree's geometry from the last pass stands.
        if !self.everything
            && !self.path.contains(&node.id)
            && !self.keep.contains(&node.id)
            && result.rects.get(&node.id) == Some(&rect)
        {
            return;
        }
        tally(1);
        self.parents.borrow_mut().insert(node.id, node.parent);
        self.visited.borrow_mut().insert(node.id);
        if node.virtualization.is_some() {
            self.lists.borrow_mut().insert(node.id);
        }
        if !self.everything {
            result.clips.remove(&node.id);
            result.content_sizes.remove(&node.id);
            result.scroll_ranges.remove(&node.id);
            result.origins.remove(&node.id);
        }
        // Rectangles are always expressed in the coordinate space of the
        // node's native parent. Descendants therefore start from (0, 0)
        // inside their own native container instead of inheriting the
        // parent's absolute position.
        result.rects.insert(node.id, rect);
        let content_rect = Rect::new(0, 0, rect.width, rect.height);

        // Hidden children keep their native objects and component state but
        // give up their space: they are laid out at zero size, apart from
        // the flow their visible siblings share.
        let (hidden, children): (Vec<_>, Vec<_>) =
            self.snapshot.children_of(node.id).partition(|child| child.hidden);
        for child in hidden {
            self.layout_node(child, Rect::new(0, 0, 0, 0), result);
        }

        let (overflow, content_size) = match node.kind {
            NodeKind::Column => {
                let style = node.column_style.unwrap_or_default();
                let gutter = self.scroll_gutter(node);
                let content_rect =
                    Rect::new(0, 0, rect.width.saturating_sub(gutter).max(0), rect.height);
                let mut content_size: ContentSize = if let Some(grid) = &node.grid {
                    self.layout_grid(content_rect, &children, grid, result).into()
                } else if let Some(virtualization) = node.virtualization {
                    self.layout_virtual(
                        node,
                        content_rect,
                        &children,
                        virtualization,
                        style.align_items,
                        result,
                    )
                } else {
                    self.layout_column(content_rect, &children, style.into(), result).into()
                };
                let given_up = rect.width.saturating_sub(content_rect.width).max(0);
                content_size.width = content_size.width.saturating_add(given_up as u64);
                (style.overflow, content_size)
            }
            NodeKind::Row => {
                let style = node.row_style.unwrap_or_default();
                let content_size = if let Some(virtualization) = node.virtualization {
                    self.layout_virtual(
                        node,
                        content_rect,
                        &children,
                        virtualization,
                        style.align_items,
                        result,
                    )
                } else {
                    let gutter = self.row_gutter(node, content_rect, &children, style.into());
                    let beside = rect.width.saturating_sub(gutter).max(0);
                    let mut content_size = self.layout_row(
                        Rect::new(0, 0, beside, rect.height),
                        &children,
                        style.into(),
                        result,
                    );
                    let given_up = rect.width.saturating_sub(beside).max(0);
                    content_size.width = content_size.width.saturating_add(given_up as u32);
                    content_size.into()
                };
                (style.overflow, content_size)
            }
            NodeKind::Label
            | NodeKind::Button
            | NodeKind::TextInput
            | NodeKind::TabBar
            | NodeKind::Control
            | NodeKind::Canvas
            | NodeKind::Surface => return,
        };
        if !matches!(overflow, Overflow::Visible) {
            result.clips.insert(node.id, Rect::new(0, 0, rect.width, rect.height));
        }
        result.content_sizes.insert(node.id, content_size);
        result.scroll_ranges.insert(
            node.id,
            ContentSize::new(
                content_size.width.saturating_sub(rect.size().width.into()),
                content_size.height.saturating_sub(rect.size().height.into()),
            ),
        );
    }

    /// What a column always gives up at its end edge for the host's scroll
    /// bar ([`IntrinsicMeasurer::scroll_gutter`]).
    fn scroll_gutter(&self, node: &TreeNode) -> i32 {
        if node.scrolls_down() { self.measurer.scroll_gutter().max(0) } else { 0 }
    }

    /// What a row gives up at its end edge for the host's scroll bar, by
    /// how low its content would reach without one. Decided from what the
    /// children measure, before any is placed: placing them twice would
    /// double the work at every row inside another.
    fn row_gutter(
        &self,
        node: &TreeNode,
        rect: Rect,
        children: &[&TreeNode],
        style: ResolvedContainerStyle,
    ) -> i32 {
        let gutter = self.measurer.scroll_gutter().max(0);
        if gutter == 0 || !node.keeps_scroll_gutter(ContentSize::new(0, 1)) {
            return 0;
        }
        let boxes = self.row_boxes(rect, children, style);
        let bottom = i64::from(row_bottom(children, &boxes, style));
        if bottom > i64::from(rect.size().height) { gutter } else { 0 }
    }

    /// Where each visible child of a grid goes, and how many rows there
    /// are.
    fn grid_cells(
        grid: &super::GridStyle,
        children: &[&TreeNode],
    ) -> (Vec<super::GridPlacement>, usize) {
        let columns = grid.columns.len().max(1);
        let placements = crate::geometry::place(
            columns,
            &children.iter().map(|child| child.layout.grid).collect::<Vec<_>>(),
        );
        let rows = placements
            .iter()
            .map(|placement| placement.row + placement.row_span)
            .max()
            .unwrap_or(0)
            .max(grid.rows.len());
        (placements, rows)
    }

    /// The tracks' sizes: columns from the children's natural widths within
    /// `width` (none when measuring), then rows from their heights at those
    /// widths within `height`.
    fn grid_tracks(
        &self,
        grid: &super::GridStyle,
        children: &[&TreeNode],
        placements: &[super::GridPlacement],
        rows: usize,
        width: Option<i32>,
        height: Option<i32>,
    ) -> (Vec<i32>, Vec<i32>) {
        let columns = grid.columns.len().max(1);
        let mut natural_widths = vec![0; columns];
        for (child, placement) in children.iter().zip(placements) {
            if placement.column_span == 1 {
                let wanted =
                    self.natural_width(child).saturating_add(child.layout.margin.horizontal());
                natural_widths[placement.column] = natural_widths[placement.column].max(wanted);
            }
        }
        let widths =
            crate::geometry::size_tracks(&grid.columns, columns, &natural_widths, grid.gap, width);
        let mut natural_heights = vec![0; rows];
        for (child, placement) in children.iter().zip(placements) {
            if placement.row_span == 1 {
                let available =
                    track_span(&widths, grid.gap, placement.column, placement.column_span)
                        .saturating_sub(child.layout.margin.horizontal())
                        .max(0);
                let width =
                    child.layout.constraints.clamp_width(grid_box(child.layout.width, available));
                let wanted = self
                    .natural_height(child, Some(width))
                    .saturating_add(child.layout.margin.vertical());
                natural_heights[placement.row] = natural_heights[placement.row].max(wanted);
            }
        }
        let heights =
            crate::geometry::size_tracks(&grid.rows, rows, &natural_heights, grid.gap, height);
        (widths, heights)
    }

    /// A grid's natural `(width, height)`, its rows measured at `width`.
    fn grid_natural(&self, node: &TreeNode, width: Option<i32>) -> (i32, i32) {
        let Some(grid) = &node.grid else { return (0, 0) };
        let children = self.visible_children(node.id);
        let (placements, rows) = Self::grid_cells(grid, &children);
        let inner = width.map(|width| width.saturating_sub(grid.padding.horizontal()).max(0));
        let (widths, heights) = self.grid_tracks(grid, &children, &placements, rows, inner, None);
        (
            track_span(&widths, grid.gap, 0, widths.len())
                .saturating_add(grid.padding.horizontal()),
            track_span(&heights, grid.gap, 0, heights.len())
                .saturating_add(grid.padding.vertical()),
        )
    }

    /// Lays a grid's visible children out in its cells (`C18-1`).
    fn layout_grid(
        &self,
        rect: Rect,
        children: &[&TreeNode],
        grid: &super::GridStyle,
        result: &mut LayoutResult,
    ) -> Size {
        let content = inner_rect(rect, grid.padding);
        let (placements, rows) = Self::grid_cells(grid, children);
        let (widths, heights) = self.grid_tracks(
            grid,
            children,
            &placements,
            rows,
            Some(content.width),
            Some(content.height),
        );
        let gap = grid.gap.max(0);
        let starts = |sizes: &[i32], origin: i32| {
            let mut at = origin;
            sizes
                .iter()
                .map(|size| {
                    let start = at;
                    at = at.saturating_add(*size).saturating_add(gap);
                    start
                })
                .collect::<Vec<_>>()
        };
        let (xs, ys) = (starts(&widths, content.x), starts(&heights, content.y));
        for (child, placement) in children.iter().zip(&placements) {
            let cell = Rect::new(
                xs.get(placement.column).copied().unwrap_or(content.x),
                ys.get(placement.row).copied().unwrap_or(content.y),
                track_span(&widths, gap, placement.column, placement.column_span),
                track_span(&heights, gap, placement.row, placement.row_span),
            );
            let inner = inner_rect(cell, child.layout.margin);
            let constraints = child.layout.constraints;
            let child_rect = Rect::new(
                inner.x,
                inner.y,
                constraints.clamp_width(grid_box(child.layout.width, inner.width)),
                constraints.clamp_height(grid_box(child.layout.height, inner.height)),
            );
            self.layout_node(child, child_rect, result);
        }
        Size::new(
            u32::try_from(
                track_span(&widths, gap, 0, widths.len()).saturating_add(grid.padding.horizontal()),
            )
            .unwrap_or(0),
            u32::try_from(
                track_span(&heights, gap, 0, heights.len()).saturating_add(grid.padding.vertical()),
            )
            .unwrap_or(0),
        )
    }

    /// Each child's box `(width, height)` in a column whose content box is
    /// `width` wide and, when placing rather than measuring, `height` tall.
    fn column_plan(
        &self,
        children: &[&TreeNode],
        width: i32,
        height: Option<i32>,
        style: ResolvedContainerStyle,
    ) -> Vec<(i32, i32)> {
        let mut plan = children
            .iter()
            .map(|child| {
                let available = width.saturating_sub(child.layout.margin.horizontal()).max(0);
                let alignment = child.layout.align_self.unwrap_or(style.align_items);
                let box_width =
                    Self::cross_size(child, Axis::Horizontal, alignment, available, || {
                        self.natural_width(child)
                    });
                (box_width, self.natural_height(child, Some(box_width)))
            })
            .collect::<Vec<_>>();
        if let Some(height) = height {
            let used = children
                .iter()
                .zip(&plan)
                .map(|(child, (_, height))| height.saturating_add(child.layout.margin.vertical()))
                .fold(gaps(style.gap, children.len()), i32::saturating_add);
            share(
                children,
                plan.iter_mut().map(|(_, height)| height),
                height.saturating_sub(used),
                |child| child.layout.height,
                |child, size| child.layout.constraints.clamp_height(size),
            );
        }
        plan
    }

    /// Each child's box width in a row whose content box is `width` wide.
    fn row_plan(
        &self,
        children: &[&TreeNode],
        width: i32,
        style: ResolvedContainerStyle,
    ) -> Vec<i32> {
        let mut widths = children.iter().map(|child| self.natural_width(child)).collect::<Vec<_>>();
        let used = children
            .iter()
            .zip(&widths)
            .map(|(child, width)| width.saturating_add(child.layout.margin.horizontal()))
            .fold(gaps(style.gap, children.len()), i32::saturating_add);
        share(
            children,
            widths.iter_mut(),
            width.saturating_sub(used),
            |child| child.layout.width,
            |child, size| child.layout.constraints.clamp_width(size),
        );
        widths
    }

    /// A row child's box height for its planned `width`, within `available`
    /// when placing.
    fn row_child_height(
        &self,
        child: &TreeNode,
        width: i32,
        available: Option<i32>,
        align_items: Alignment,
    ) -> i32 {
        let natural = || self.natural_height(child, Some(width));
        let Some(available) = available else { return natural() };
        let alignment = child.layout.align_self.unwrap_or(align_items);
        Self::cross_size(child, Axis::Vertical, alignment, available, natural)
    }

    /// A child's box size across its container's axis: what `Stretch`,
    /// `Fill`, `Auto`, or `Fixed` gives it within `available`, capped there
    /// before the constraints apply (so a declared minimum survives a
    /// parent too small to hold it, and the container overflows instead).
    fn cross_size(
        child: &TreeNode,
        axis: Axis,
        alignment: Alignment,
        available: i32,
        natural: impl FnOnce() -> i32,
    ) -> i32 {
        let (mode, clamp): (_, fn(Constraints, i32) -> i32) = match axis {
            Axis::Horizontal => (child.layout.width, Constraints::clamp_width),
            Axis::Vertical => (child.layout.height, Constraints::clamp_height),
        };
        let size = match (alignment, mode) {
            (Alignment::Stretch, SizeMode::Auto) | (_, SizeMode::Fill) => available,
            (_, SizeMode::Auto) => natural(),
            (_, SizeMode::Fixed(value)) => SizeMode::px(value),
        };
        clamp(child.layout.constraints, size.max(0).min(available.max(0)))
    }

    fn layout_column(
        &self,
        rect: Rect,
        children: &[&TreeNode],
        style: ResolvedContainerStyle,
        result: &mut LayoutResult,
    ) -> Size {
        let ResolvedContainerStyle { padding, gap, align_items } = style;
        let content = inner_rect(rect, padding);
        if children.is_empty() {
            return Size::new(padding.horizontal().max(0) as u32, padding.vertical().max(0) as u32);
        }
        let plan = self.column_plan(children, content.width, Some(content.height), style);

        let mut y = content.y;
        let mut natural_width = rect.width;
        for (index, (child, &(width, height))) in children.iter().zip(&plan).enumerate() {
            let margin = child.layout.margin;
            y = y.saturating_add(margin.top);
            let available_width = content.width.saturating_sub(margin.horizontal()).max(0);
            let alignment = child.layout.align_self.unwrap_or(align_items);
            let x = aligned_start(content.x, margin.start, available_width, width, alignment);
            self.layout_node(child, Rect::new(x, y, width, height), result);
            natural_width = natural_width.max(x.saturating_add(width).saturating_add(margin.end));

            y = y.saturating_add(height).saturating_add(margin.bottom);
            if index + 1 < children.len() {
                y = y.saturating_add(gap.max(0));
            }
        }

        // Content size must be computed from the unscrolled layout. Scrolling
        // changes the viewport position of children; it must never change the
        // size of the content itself or the available scroll range.
        let natural_height = y.saturating_add(padding.bottom).max(rect.height);
        Size::new(natural_width.max(0) as u32, natural_height.max(0) as u32)
    }

    fn layout_row(
        &self,
        rect: Rect,
        children: &[&TreeNode],
        style: ResolvedContainerStyle,
        result: &mut LayoutResult,
    ) -> Size {
        let padding = style.padding;
        let boxes = self.row_boxes(rect, children, style);
        let bottom = row_bottom(children, &boxes, style);
        let (Some(last), Some(last_box)) = (children.last(), boxes.last()) else {
            return Size::new(padding.horizontal().max(0) as u32, bottom.max(0) as u32);
        };
        // As with Column, measure the unscrolled content first. The scroll
        // offset is a viewport transform and must not feed back into the
        // intrinsic content size.
        let natural_width = last_box
            .x
            .saturating_add(last_box.width)
            .saturating_add(last.layout.margin.end)
            .saturating_add(padding.end)
            .max(rect.width);
        for (child, placed) in children.iter().zip(&boxes) {
            self.layout_node(child, *placed, result);
        }
        Size::new(natural_width.max(0) as u32, bottom.max(rect.height).max(0) as u32)
    }

    /// Where a row at `rect` puts each of its children: measured, and
    /// nothing placed.
    fn row_boxes(
        &self,
        rect: Rect,
        children: &[&TreeNode],
        style: ResolvedContainerStyle,
    ) -> Vec<Rect> {
        let ResolvedContainerStyle { padding, gap, align_items } = style;
        let content = inner_rect(rect, padding);
        let mut x = content.x;
        self.row_plan(children, content.width, style)
            .into_iter()
            .zip(children)
            .map(|(width, child)| {
                let margin = child.layout.margin;
                let available = content.height.saturating_sub(margin.vertical()).max(0);
                let height = self.row_child_height(child, width, Some(available), align_items);
                let alignment = child.layout.align_self.unwrap_or(align_items);
                let y = aligned_start(content.y, margin.top, available, height, alignment);
                let placed = Rect::new(x.saturating_add(margin.start), y, width, height);
                x = placed
                    .x
                    .saturating_add(width)
                    .saturating_add(margin.end)
                    .saturating_add(gap.max(0));
                placed
            })
            .collect()
    }

    /// Lays out a virtual list: every realized child at the offset its item
    /// index implies, and a content size covering *every* item, realized or
    /// not.
    ///
    /// That content size is the whole point. It is what gives the container
    /// a scroll range covering the full list, so scrolling a hundred
    /// thousand items works with twenty of them realized — see
    /// [`crate::virtualization`].
    ///
    /// Container padding and gap are deliberately not applied here; see
    /// that module for why.
    fn layout_virtual(
        &self,
        node: &TreeNode,
        rect: Rect,
        children: &[&TreeNode],
        style: VirtualListStyle,
        align_items: Alignment,
        result: &mut LayoutResult,
    ) -> ContentSize {
        // The backend's cache when it has one for this list and it still
        // describes a list of this length; otherwise what the style states,
        // so a core-only caller (or a list whose item count just changed)
        // is laid out from the estimate rather than from stale offsets.
        // Building that fallback costs nothing per item.
        let fallback;
        let cache = match self.extents.get(&node.id) {
            Some(cache) if cache.count() == style.item_count => cache,
            _ => {
                fallback = style.extents();
                &fallback
            }
        };

        // An item that did not say which index it realizes is taken to be at
        // its position among its realized siblings, which is what a small,
        // fully realized list looks like.
        let index_of = |child: &TreeNode| child.item_index.unwrap_or(child.index);
        // From near where the list is scrolled, never from an item: any of
        // them may be one kept realized far from the rest.
        let index_of_id =
            |id| children.iter().find(|child| child.id == id).map(|child| index_of(child));
        let scrolled = self.extents.get(&node.id).map_or(0, |held| held.scrolled(index_of_id));
        let origin = origin_near(scrolled.min(cache.total()));
        result.origins.insert(
            node.id,
            match style.axis {
                Axis::Vertical => ScrollOffset::new(0, origin),
                Axis::Horizontal => ScrollOffset::new(origin, 0),
            },
        );

        let mut cross_end = 0;
        for child in children {
            let index = index_of(child);
            let margin = child.layout.margin;
            let main_start = place_from(origin, cache.offset_of(index));
            let alignment = child.layout.align_self.unwrap_or(align_items);
            let child_rect = match style.axis {
                Axis::Vertical => {
                    let available = rect.width.saturating_sub(margin.horizontal()).max(0);
                    let width =
                        Self::cross_size(child, Axis::Horizontal, alignment, available, || {
                            self.natural_width(child)
                        });
                    let height =
                        self.item_extent(child, style.extent, Some(width), result, node.id, index);
                    let x = aligned_start(rect.x, margin.start, available, width, alignment);
                    cross_end = cross_end.max(x.saturating_add(width));
                    let y = rect.y.saturating_add(main_start).saturating_add(margin.top);
                    Rect::new(x, y, width, height)
                }
                Axis::Horizontal => {
                    let available = rect.height.saturating_sub(margin.vertical()).max(0);
                    let width = self.item_extent(child, style.extent, None, result, node.id, index);
                    let height =
                        Self::cross_size(child, Axis::Vertical, alignment, available, || {
                            self.natural_height(child, Some(width))
                        });
                    let y = aligned_start(rect.y, margin.top, available, height, alignment);
                    cross_end = cross_end.max(y.saturating_add(height));
                    let x = rect.x.saturating_add(main_start).saturating_add(margin.start);
                    Rect::new(x, y, width, height)
                }
            };
            self.layout_node(child, child_rect, result);
        }

        // Every item, not just the realized ones: this is what the
        // container scrolls over.
        let total = cache.total();
        match style.axis {
            Axis::Vertical => ContentSize::new(
                cross_end.max(rect.width).max(0) as u64,
                total.max(rect.size().height.into()),
            ),
            Axis::Horizontal => ContentSize::new(
                total.max(rect.size().width.into()),
                cross_end.max(rect.height).max(0) as u64,
            ),
        }
    }

    /// How long one virtual-list item's box is along the list's axis,
    /// recording what it measured when the list's items are estimated
    /// rather than fixed. `width` is the item's box width in a vertical
    /// list.
    ///
    /// An item's slot — what the cache offsets sum — is its box plus its
    /// margin along the axis, exactly as an ordinary column or row spaces
    /// its children, so a margin moves an item and the items after it and
    /// never grows the box.
    fn item_extent(
        &self,
        child: &TreeNode,
        policy: ItemExtent,
        width: Option<i32>,
        result: &mut LayoutResult,
        list: NodeId,
        index: usize,
    ) -> i32 {
        let (margins, clamp): (_, fn(super::Constraints, i32) -> i32) = match width {
            Some(_) => (child.layout.margin.vertical(), super::Constraints::clamp_height),
            None => (child.layout.margin.horizontal(), super::Constraints::clamp_width),
        };
        match policy {
            // The application stated the slot; nothing is measured, and an
            // item that would rather be another size is given what is left
            // of the slot after its margin.
            ItemExtent::Fixed(extent) => {
                clamp(child.layout.constraints, SizeMode::px(extent).saturating_sub(margins).max(0))
            }
            ItemExtent::Estimated(_) => {
                // An item's natural size along the axis — its own `Fixed`
                // size if it declares one, exactly as in an ordinary column
                // or row; `Fill` has nothing to fill in a list whose length
                // is the sum of its items, so it measures like `Auto`.
                let natural = match width {
                    Some(width) => self.natural_height(child, Some(width)),
                    None => self.natural_width(child),
                }
                .max(0);
                let slot = natural.saturating_add(margins).max(0);
                result.measured_items.push(MeasuredItem { list, index, extent: slot as u32 });
                // Drawn at what it measured rather than at the estimate the
                // cache still holds, so an item is never clipped by an
                // estimate that was too small; the cache catches up on the
                // pass the backend runs after recording this.
                natural
            }
        }
    }

    /// Whether `node` measures again as it last did, at each width it was
    /// asked about (its cached sizes replaced by the new ones). One never
    /// measured placed nothing by its size.
    fn measures_as_before(&self, node: &TreeNode) -> bool {
        let width = self.widths.borrow_mut().remove(&node.id);
        let heights = self.heights.borrow_mut().remove(&node.id);
        let same_width = width.is_none_or(|width| self.natural_width(node) == width);
        // Each its own question: all are asked, so all are cached again.
        let same_heights = heights
            .iter()
            .flatten()
            .flatten()
            .map(|(asked, height)| self.natural_height(node, *asked) == *height)
            .filter(|same| !same)
            .count()
            == 0;
        same_width && same_heights
    }

    /// A node's natural box width: its `Fixed` width if it states one,
    /// else what its content measures, within its constraints.
    fn natural_width(&self, node: &TreeNode) -> i32 {
        if let Some(&width) = self.widths.borrow().get(&node.id) {
            return width;
        }
        tally(1);
        let width = match node.layout.width {
            SizeMode::Fixed(value) => SizeMode::px(value),
            SizeMode::Auto | SizeMode::Fill => self.content_width(node),
        };
        let width = node.layout.constraints.clamp_width(width);
        self.widths.borrow_mut().insert(node.id, width);
        width
    }

    /// A node's natural box height when its box is `width` wide (`None`:
    /// as wide as it likes): its `Fixed` height if it states one, else what
    /// its content measures, within its constraints.
    fn natural_height(&self, node: &TreeNode, width: Option<i32>) -> i32 {
        let known = self.heights.borrow().get(&node.id).and_then(|known| {
            known.iter().flatten().find(|(asked, _)| *asked == width).map(|(_, height)| *height)
        });
        if let Some(height) = known {
            return height;
        }
        tally(1);
        let height = match node.layout.height {
            SizeMode::Fixed(value) => SizeMode::px(value),
            SizeMode::Auto | SizeMode::Fill => self.content_height(node, width),
        };
        let height = node.layout.constraints.clamp_height(height);
        let mut heights = self.heights.borrow_mut();
        let slots = heights.entry(node.id).or_default();
        *slots = [Some((width, height)), slots[0], slots[1]];
        height
    }

    fn content_width(&self, node: &TreeNode) -> i32 {
        if node.virtualization.is_some() {
            // A virtual list is sized by its parent, not by its items (see
            // `content_height`).
            return 0;
        }
        match node.kind {
            NodeKind::TabBar if node.tabs.is_some() => (self.tabs_size(node, None).width as i32)
                .saturating_add(leaf_padding(node).horizontal()),
            NodeKind::Label | NodeKind::Button | NodeKind::TextInput | NodeKind::TabBar => (self
                .measurer
                .measure_styled(
                    node.kind,
                    node.shown_text().as_deref(),
                    None,
                    node.visual_style.properties().typography_override(),
                )
                .width
                as i32)
                .saturating_add(leaf_padding(node).horizontal()),
            NodeKind::Control => node
                .control
                .as_ref()
                .map_or(0, |control| self.measurer.measure_control(control).width as i32),
            // A foreign object has the size its factory reports.
            NodeKind::Surface if node.foreign.is_some() => {
                self.measurer.measure_foreign(node.foreign.as_deref().unwrap_or_default()).width
                    as i32
            }
            // A picture has no natural size: it is as big as layout makes
            // it, so it must be given one.
            NodeKind::Canvas | NodeKind::Surface => 0,
            NodeKind::Column if node.grid.is_some() => {
                self.grid_natural(node, None).0.saturating_add(self.scroll_gutter(node))
            }
            NodeKind::Column => {
                let style = node.column_style.unwrap_or_default();
                let edges = style.padding.horizontal().saturating_add(self.scroll_gutter(node));
                edges.saturating_add(
                    self.visible_children(node.id)
                        .iter()
                        .map(|child| {
                            self.natural_width(child)
                                .saturating_add(child.layout.margin.horizontal())
                        })
                        .max()
                        .unwrap_or(0),
                )
            }
            NodeKind::Row => {
                let style = node.row_style.unwrap_or_default();
                let children = self.visible_children(node.id);
                children
                    .iter()
                    .map(|child| {
                        self.natural_width(child).saturating_add(child.layout.margin.horizontal())
                    })
                    .fold(gaps(style.gap, children.len()), i32::saturating_add)
                    .saturating_add(style.padding.horizontal())
            }
        }
    }

    /// The size of a tab bar's tabs, measured from its labels.
    fn tabs_size(&self, node: &TreeNode, max_width: Option<i32>) -> Size {
        self.measurer.measure_tabs(
            node.tabs.as_ref().map_or(&[], |tabs| tabs.labels()),
            max_width,
            node.visual_style.properties().typography_override(),
        )
    }

    fn content_height(&self, node: &TreeNode, width: Option<i32>) -> i32 {
        if node.virtualization.is_some() {
            // A virtual list does not want to be as tall as its content —
            // being *shorter* than its content is the entire point, and
            // asking for the sum of a hundred thousand items would size the
            // window to the data. It takes whatever it is given (`Fill` or
            // a fixed size); its content length reaches the backend through
            // `LayoutResult::content_sizes`, which is what it scrolls over.
            return 0;
        }
        match node.kind {
            NodeKind::TabBar if node.tabs.is_some() => {
                let padding = leaf_padding(node);
                let inner = width.map(|width| width.saturating_sub(padding.horizontal()));
                (self.tabs_size(node, inner).height as i32).saturating_add(padding.vertical())
            }
            NodeKind::Label | NodeKind::Button | NodeKind::TextInput | NodeKind::TabBar => {
                let padding = leaf_padding(node);
                (self
                    .measurer
                    .measure_styled(
                        node.kind,
                        node.shown_text().as_deref(),
                        width.map(|width| width.saturating_sub(padding.horizontal())),
                        node.visual_style.properties().typography_override(),
                    )
                    .height as i32)
                    .saturating_add(padding.vertical())
            }
            NodeKind::Control => node
                .control
                .as_ref()
                .map_or(0, |control| self.measurer.measure_control(control).height as i32),
            NodeKind::Surface if node.foreign.is_some() => {
                self.measurer.measure_foreign(node.foreign.as_deref().unwrap_or_default()).height
                    as i32
            }
            NodeKind::Canvas | NodeKind::Surface => 0,
            NodeKind::Column if node.grid.is_some() => {
                let gutter = self.scroll_gutter(node);
                self.grid_natural(node, width.map(|width| width.saturating_sub(gutter).max(0))).1
            }
            NodeKind::Column | NodeKind::Row => {
                // Measured with the very plan placement will use, at the
                // width this container will have.
                let width = width.unwrap_or_else(|| self.natural_width(node));
                let (style, is_row): (ResolvedContainerStyle, bool) = match node.kind {
                    NodeKind::Row => (node.row_style.unwrap_or_default().into(), true),
                    _ => (node.column_style.unwrap_or_default().into(), false),
                };
                let children = self.visible_children(node.id);
                let inner = width
                    .saturating_sub(style.padding.horizontal())
                    .saturating_sub(self.scroll_gutter(node))
                    .max(0);
                let content = if is_row {
                    self.row_plan(&children, inner, style)
                        .into_iter()
                        .zip(&children)
                        .map(|(width, child)| {
                            self.row_child_height(child, width, None, style.align_items)
                                .saturating_add(child.layout.margin.vertical())
                        })
                        .max()
                        .unwrap_or(0)
                } else {
                    self.column_plan(&children, inner, None, style)
                        .into_iter()
                        .zip(&children)
                        .map(|((_, height), child)| {
                            height.saturating_add(child.layout.margin.vertical())
                        })
                        .fold(gaps(style.gap, children.len()), i32::saturating_add)
                };
                content.saturating_add(style.padding.vertical())
            }
        }
    }
}

/// Hands `free` space out to the `Fill` children among `children` — an
/// equal share each, the remainder to the first — on top of the sizes
/// `sizes` already holds for every child, `Fixed` ones included. Nothing is
/// taken away when `free` is negative: a container whose children do not
/// fit overflows, which is what its scroll range is for.
fn share<'s>(
    children: &[&TreeNode],
    sizes: impl Iterator<Item = &'s mut i32>,
    free: i32,
    mode: impl Fn(&TreeNode) -> SizeMode,
    clamp: impl Fn(&TreeNode, i32) -> i32,
) {
    let fill = children.iter().filter(|child| matches!(mode(child), SizeMode::Fill)).count();
    if fill == 0 || free <= 0 {
        return;
    }
    let fill = fill.min(i32::MAX as usize) as i32;
    let (each, mut remainder) = (free / fill, free % fill);
    for (child, size) in children.iter().zip(sizes) {
        if matches!(mode(child), SizeMode::Fill) {
            *size = clamp(child, size.saturating_add(each).saturating_add(remainder));
            remainder = 0;
        }
    }
}

/// The lowest edge of a row's children at `boxes`, margins included: its
/// padding when it has none.
fn row_bottom(children: &[&TreeNode], boxes: &[Rect], style: ResolvedContainerStyle) -> i32 {
    children
        .iter()
        .zip(boxes)
        .map(|(child, placed)| {
            placed.y.saturating_add(placed.height).saturating_add(child.layout.margin.bottom)
        })
        .max()
        .unwrap_or_else(|| style.padding.vertical())
}

/// The total gap between `count` siblings.
fn gaps(gap: i32, count: usize) -> i32 {
    gap.max(0).saturating_mul(child_gap_count(count))
}

/// The length of `count` tracks from `start`, with the gaps between them.
fn track_span(sizes: &[i32], gap: i32, start: usize, count: usize) -> i32 {
    let end = start.saturating_add(count).min(sizes.len());
    sizes[start.min(end)..end]
        .iter()
        .copied()
        .fold(gap.max(0).saturating_mul(child_gap_count(end - start.min(end))), i32::saturating_add)
}

/// A grid child's box size along one axis of a cell `available` long,
/// before its constraints: its fixed size capped at the cell, or the cell.
fn grid_box(mode: SizeMode, available: i32) -> i32 {
    match mode {
        SizeMode::Fixed(value) => SizeMode::px(value).min(available),
        SizeMode::Auto | SizeMode::Fill => available,
    }
}

/// `count - 1` gaps between `count` siblings, saturated at zero and clamped
/// into `i32` range so a pathologically large sibling count cannot overflow
/// the later `saturating_mul` by itself producing a wrapped *negative* count.
fn child_gap_count(sibling_count: usize) -> i32 {
    sibling_count.saturating_sub(1).min(i32::MAX as usize) as i32
}

/// A text leaf's own padding (its visual style's): the host insets its text
/// by it inside the leaf's box, so the box is measured with it.
fn leaf_padding(node: &TreeNode) -> EdgeInsets {
    node.visual_style.properties().padding_override().unwrap_or_default()
}

fn inner_rect(rect: Rect, padding: EdgeInsets) -> Rect {
    Rect::new(
        rect.x.saturating_add(padding.start),
        rect.y.saturating_add(padding.top),
        rect.width.saturating_sub(padding.horizontal()).max(0),
        rect.height.saturating_sub(padding.vertical()).max(0),
    )
}

fn aligned_start(
    origin: i32,
    margin_start: i32,
    available: i32,
    size: i32,
    alignment: Alignment,
) -> i32 {
    let remaining = available.saturating_sub(size).max(0);
    origin.saturating_add(margin_start).saturating_add(match alignment {
        Alignment::Start | Alignment::Stretch => 0,
        Alignment::Center => remaining / 2,
        Alignment::End => remaining,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{ColumnStyle, Constraints, LayoutStyle};
    use crate::node::Node;

    fn snapshot_of(node: &Node) -> TreeSnapshot {
        TreeSnapshot::from_node(node).expect("test tree must have unique ids")
    }

    fn virtual_rows(extent: ItemExtent, rows: std::ops::Range<usize>, height: u32) -> Node {
        Node::column(
            "root",
            [Node::virtual_list(
                "list",
                VirtualListStyle::new(100_000, extent),
                rows.map(|index| {
                    Node::column_with_layout(
                        format!("row-{index}"),
                        [],
                        LayoutStyle::new().height(SizeMode::Fixed(height)),
                        ColumnStyle::new(),
                    )
                    .with_item_index(index)
                }),
            )],
        )
    }

    /// A host that draws a scroll bar this wide inside the container.
    struct Barred(i32);

    impl IntrinsicMeasurer for Barred {
        fn measure(&self, kind: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size {
            DefaultIntrinsicMeasurer.measure(kind, text, max_width)
        }

        fn scroll_gutter(&self) -> i32 {
            self.0
        }
    }

    // L6-F62: the TUI drew its scroll bar over the content's last column.
    #[test]
    fn a_column_that_scrolls_down_lays_its_content_out_beside_the_bar() {
        let wide = || {
            Node::column_with_layout(
                "child",
                [],
                LayoutStyle::new().height(SizeMode::Fixed(20)),
                ColumnStyle::new(),
            )
        };
        let bare = ColumnStyle::new().padding(EdgeInsets::all(0));
        let scrolling = bare.overflow(Overflow::Scroll);
        let laid_out = |tree: &Node, measurer: &Barred| {
            let output = LayoutEngine::new().layout_result_with(
                &snapshot_of(tree),
                Size::new(300, 400),
                measurer,
                &HashMap::new(),
            );
            let content = output.content_sizes[&NodeId::from_key("root")].width;
            (output.rects[&NodeId::from_key("child")].width, content)
        };
        let column = |style| Node::column_with_layout("root", [wide()], LayoutStyle::new(), style);
        assert_eq!(laid_out(&column(scrolling), &Barred(8)), (292, 300), "no sideways range");
        assert_eq!(laid_out(&column(bare), &Barred(8)).0, 300, "it does not scroll");
        assert_eq!(laid_out(&column(scrolling), &Barred(0)).0, 300, "no bar");

        let list = virtual_rows(ItemExtent::Fixed(20), 0..1, 20);
        let rects = |measurer: &Barred| {
            LayoutEngine::new()
                .layout_result_with(
                    &snapshot_of(&list),
                    Size::new(300, 400),
                    measurer,
                    &HashMap::new(),
                )
                .rects
        };
        let row = NodeId::from_key("row-0");
        assert_eq!(rects(&Barred(8))[&row].width, rects(&Barred(0))[&row].width - 8);
    }

    // U45 review, R11: a row whose content is higher than it scrolls down
    // too, and had no bar.
    #[test]
    fn a_row_gives_up_the_bars_width_only_while_it_scrolls_down() {
        let laid_out = |height: i32, measurer: &Barred| {
            let child = Node::column_with_layout(
                "child",
                [],
                // A row caps its children at its own height, but for a minimum.
                LayoutStyle::new()
                    .width(SizeMode::Fill)
                    .constraints(Constraints::new().with_min_height(height)),
                ColumnStyle::new(),
            );
            let row = Node::row_with_layout(
                "root",
                [child],
                LayoutStyle::new(),
                crate::layout::RowStyle::new()
                    .padding(EdgeInsets::all(0))
                    .overflow(Overflow::Scroll),
            );
            let output = LayoutEngine::new().layout_result_with(
                &snapshot_of(&row),
                Size::new(300, 400),
                measurer,
                &HashMap::new(),
            );
            let range = output.scroll_ranges[&NodeId::from_key("root")];
            (output.rects[&NodeId::from_key("child")].width, range)
        };
        assert_eq!(laid_out(500, &Barred(8)), (292, ContentSize::new(0, 100)), "beside the bar");
        assert_eq!(
            laid_out(400, &Barred(8)),
            (300, ContentSize::new(0, 0)),
            "nothing to scroll to"
        );
        assert_eq!(laid_out(500, &Barred(0)), (300, ContentSize::new(0, 100)), "no bar");
    }

    /// A row that scrolls down, around `children`, at least `height` high.
    fn tall_row(key: String, height: i32, children: Vec<Node>) -> Node {
        Node::row_with_layout(
            key,
            children,
            LayoutStyle::new()
                .width(SizeMode::Fill)
                .constraints(Constraints::new().with_min_height(height)),
            crate::layout::RowStyle::new().padding(EdgeInsets::all(0)).overflow(Overflow::Scroll),
        )
    }

    // U45 re-review 1, N2: a row that scrolls down placed its content twice,
    // so rows inside each other cost twice as much at every level.
    #[test]
    fn rows_that_scroll_down_inside_each_other_are_each_placed_once() {
        use crate::reconcile::WORK;
        let work = |depth: i32| {
            // Each is higher than the one around it.
            let tree = (0..depth).fold(Node::label("leaf", "leaf"), |inside, level| {
                tall_row(format!("row-{level}"), 1_000 - level * 10, vec![inside])
            });
            let snapshot = snapshot_of(&tree);
            WORK.with(|work| work.set(0));
            let (size, extents) = (Size::new(800, 400), HashMap::new());
            let output =
                LayoutEngine::new().layout_result_with(&snapshot, size, &Barred(8), &extents);
            let innermost = output.rects[&NodeId::from_key("row-0")].width;
            assert_eq!(innermost, 800 - 8 * (depth - 1), "each beside the bar of the one around");
            WORK.with(std::cell::Cell::get)
        };
        let (shallow, deep) = (work(8), work(16));
        assert!(deep <= 4 * shallow, "{shallow} steps at 8 deep, {deep} at 16");
    }

    // U45 re-review 1, N2: the first placing moved every child, so one
    // change under such a row laid out all of it.
    #[test]
    fn one_change_in_a_row_that_scrolls_down_leaves_its_siblings_alone() {
        use crate::reconcile::WORK;
        let work = |siblings: usize| {
            // The last one changes its height, so that none of the others moves.
            let view = |last: u32| {
                let labels = (0..siblings).map(|index| {
                    Node::label_with_layout(
                        format!("label-{index}"),
                        "same",
                        LayoutStyle::new()
                            .width(SizeMode::Fill)
                            .height(SizeMode::Fixed(if index + 1 == siblings { last } else { 20 })),
                    )
                });
                let fill = LayoutStyle::new()
                    .width(SizeMode::Fill)
                    .constraints(Constraints::new().with_min_height(9_000));
                let list = Node::column_with_layout("list", labels, fill, ColumnStyle::new());
                tall_row("row".to_owned(), 0, vec![list])
            };
            let mut snapshot = snapshot_of(&view(20));
            let (engine, size, extents) =
                (LayoutEngine::new(), Size::new(800, 400), HashMap::new());
            let mut cache = LayoutCache::default();
            engine.relayout(&mut cache, &snapshot, size, &Barred(8), &extents, None);
            let diff = snapshot.update(&view(30), None).expect("unique ids");
            WORK.with(|work| work.set(0));
            engine.relayout(&mut cache, &snapshot, size, &Barred(8), &extents, Some(&diff));
            let work = WORK.with(std::cell::Cell::get);
            let list = cache.result().rects[&NodeId::from_key("list")];
            assert_eq!(list.width, 792, "beside the bar");
            work
        };
        let (few, many) = (work(10), work(100));
        assert!(many < few + 20, "{few} steps among 10 siblings, {many} among 100");
    }

    #[test]
    fn a_virtual_list_places_each_item_at_its_index_offset_and_scrolls_over_all_of_them() {
        let tree = virtual_rows(ItemExtent::Fixed(20), 500..505, 20);
        let output = LayoutEngine::new().layout_result_with(
            &snapshot_of(&tree),
            Size::new(300, 400),
            &DefaultIntrinsicMeasurer,
            &HashMap::new(),
        );
        let list = NodeId::from_key("list");
        for index in 500_i32..505 {
            let rect = output.rects[&NodeId::from_key(&format!("row-{index}"))];
            assert_eq!(rect.y, index * 20, "row {index} sits at its offset");
            assert_eq!(rect.height, 20);
        }
        assert_eq!(output.content_sizes[&list].height, 2_000_000, "all 100,000 rows, not 5");
        assert!(output.measured_items.is_empty(), "fixed rows are never measured");
    }

    /// A billion fixed rows of 20 pixels, of which `rows` are realized.
    fn endless(axis: Axis, rows: impl IntoIterator<Item = usize>) -> TreeSnapshot {
        let side = LayoutStyle::new().width(SizeMode::Fixed(20)).height(SizeMode::Fixed(20));
        let rows = rows.into_iter().map(|index| {
            Node::label_with_layout(format!("row-{index}"), "row", side).with_item_index(index)
        });
        let style = VirtualListStyle::new(1_000_000_000, ItemExtent::Fixed(20)).axis(axis);
        snapshot_of(&Node::column("root", [Node::virtual_list("list", style, rows)]))
    }

    /// `endless` rows laid out with the list scrolled to `offset`.
    fn laid_out(snapshot: &TreeSnapshot, offset: u64) -> LayoutResult {
        let mut held = ExtentCache::new(1_000_000_000, ItemExtent::Fixed(20));
        held.scrolled_to(offset, None);
        let extents = HashMap::from([(NodeId::from_key("list"), held)]);
        let size = Size::new(300, 400);
        LayoutEngine::new().layout_result_with(snapshot, size, &DefaultIntrinsicMeasurer, &extents)
    }

    // L3-F43: past 2^31 pixels every row was at `i32::MAX`.
    #[test]
    fn a_row_past_two_to_the_31_pixels_is_drawn_exactly_where_it_is_scrolled_to() {
        let list = NodeId::from_key("list");
        for first in [107_374_180_usize, 214_748_365, 999_999_980] {
            let offset = ScrollOffset::new(0, first as u64 * 20 + 3);
            let output = laid_out(&endless(Axis::Vertical, first..first + 20), offset.y);
            assert_eq!(output.content_sizes[&list].height, 20_000_000_000);
            let shift = offset.shift(output.origin(list));
            for row in 0..20_i32 {
                let key = format!("row-{}", first + row as usize);
                let rect = output.rects[&NodeId::from_key(&key)];
                assert_eq!(rect.y + shift.y, row * 20 - 3, "{key}");
                assert!(rect.y * 4 < 1 << 24, "exact in an `f32` at four times the density");
            }
            // A host's own view around them reaches a step further each way,
            // or to the end.
            let (view, first) = (output.host_size(list, output.origin(list)), -shift.y);
            let end = output.origin(list).y + u64::from(view.height);
            assert!(first >= (1 << 20) - 400 && view.height <= 1 << 22);
            assert!(end == 20_000_000_000 || end >= offset.y + (1 << 20));
        }
    }

    // Review of U20c, P2-1: the origin came from the middle child, which is
    // the kept one where a single row is visible before it.
    #[test]
    fn a_row_kept_realized_far_away_does_not_take_the_others_with_it() {
        let far = 1 << 29;
        for (rows, kept, held) in [
            (vec![500_000_000, 999_999_999], 999_999_999, far),
            (vec![0, 500_000_000], 0, -far),
            (vec![0, 1, 2, 500_000_000], 0, -far),
        ] {
            let offset = ScrollOffset::new(0, 500_000_000 * 20 + 3);
            let output = laid_out(&endless(Axis::Vertical, rows.clone()), offset.y);
            let y = |row: usize| output.rects[&NodeId::from_key(&format!("row-{row}"))].y;
            let shift = offset.shift(output.origin(NodeId::from_key("list")));
            assert_eq!(y(500_000_000) + shift.y, -3, "{rows:?}");
            assert_eq!(y(kept), held, "held far outside any viewport");
        }
    }

    #[test]
    fn a_sideways_list_counts_from_its_origin_too() {
        let output =
            laid_out(&endless(Axis::Horizontal, 900_000_000..900_000_003), 900_000_000 * 20);
        let list = NodeId::from_key("list");
        let shift = ScrollOffset::new(900_000_000 * 20, 0).shift(output.origin(list));
        assert_eq!(output.rects[&NodeId::from_key("row-900000002")].x + shift.x, 40);
        assert_eq!(output.scroll_ranges[&list].height, 0);
    }

    // The first item of a mirrored list was at the far left of all of its
    // content, and past 2^31 pixels nowhere.
    #[test]
    fn a_sideways_list_from_right_to_left_is_the_mirror_image_of_one_from_left_to_right() {
        use crate::layout::LayoutDirection::{Ltr, Rtl};
        let list = NodeId::from_key("list");
        for first in [0_usize, 200, 900_000_000] {
            let snapshot = endless(Axis::Horizontal, first..first + 3);
            let offset = ScrollOffset::new(first as u64 * 20 + 3, 0);
            let output = laid_out(&snapshot, offset.x);
            let width = output.rects[&list].width;
            for row in 0..3_i32 {
                let id = NodeId::from_key(&format!("row-{}", first + row as usize));
                let at = |direction| {
                    let rect = output.physical_rect(&snapshot, direction, id).expect("laid out");
                    rect.x + offset.physical_shift(output.origin(list), direction).x
                };
                assert_eq!(at(Ltr), row * 20 - 3);
                assert_eq!(at(Rtl), width - (row * 20 - 3) - 20, "item {row} from {first}");
            }
            // A host's own view: the same place from its left end, which
            // no child it can show is left of.
            let inset = output.host_inset(list, Rtl);
            let view = output.host_size(list, output.origin(list)).width;
            assert_eq!(i64::from(inset), i64::from(view) - i64::from(width));
            assert_eq!(output.host_inset(list, Ltr), 0);
        }
    }

    #[test]
    fn a_virtual_list_is_sized_by_its_parent_not_by_its_items() {
        // Five realized rows would be 100 px tall; a hundred thousand would
        // be two million. The list gets neither: it fills what is left.
        let tree = virtual_rows(ItemExtent::Fixed(20), 0..5, 20);
        let rects = LayoutEngine::new().layout(&snapshot_of(&tree), Size::new(300, 400));
        let list = rects[&NodeId::from_key("list")];
        assert_eq!(list.height, 400 - ColumnStyle::new().padding.vertical());
    }

    #[test]
    fn estimated_items_report_what_they_measured() {
        let tree = virtual_rows(ItemExtent::Estimated(20), 0..3, 45);
        let output = LayoutEngine::new().layout_result_with(
            &snapshot_of(&tree),
            Size::new(300, 400),
            &DefaultIntrinsicMeasurer,
            &HashMap::new(),
        );
        let list = NodeId::from_key("list");
        assert_eq!(
            output.measured_items,
            (0..3).map(|index| MeasuredItem { list, index, extent: 45 }).collect::<Vec<_>>()
        );
        // Placed from the estimate this pass; the backend records the
        // measurements and lays out again.
        assert_eq!(output.rects[&NodeId::from_key("row-1")].y, 20);

        let mut cache = ExtentCache::new(100_000, ItemExtent::Estimated(20));
        for item in &output.measured_items {
            cache.record(item.index, item.extent);
        }
        let settled = LayoutEngine::new().layout_result_with(
            &snapshot_of(&tree),
            Size::new(300, 400),
            &DefaultIntrinsicMeasurer,
            &HashMap::from([(list, cache)]),
        );
        assert_eq!(settled.rects[&NodeId::from_key("row-1")].y, 45, "the second pass has settled");
        assert_eq!(settled.rects[&NodeId::from_key("row-2")].y, 90);
    }

    // Review round 1: a virtual list spaces its items by their margins as
    // an ordinary column does — the margin is in the slot, not the box.
    #[test]
    fn a_virtual_items_margin_is_counted_in_its_slot_not_its_box() {
        let margin = EdgeInsets { top: 5, end: 0, bottom: 7, start: 0 };
        let rows = |extent: ItemExtent| {
            Node::column(
                "root",
                [Node::virtual_list(
                    "list",
                    VirtualListStyle::new(10, extent),
                    (0..3).map(move |index| {
                        Node::column_with_layout(
                            format!("row-{index}"),
                            [],
                            LayoutStyle::new().height(SizeMode::Fixed(20)).margin(margin),
                            ColumnStyle::new(),
                        )
                        .with_item_index(index)
                    }),
                )],
            )
        };
        let list = NodeId::from_key("list");
        let estimated = rows(ItemExtent::Estimated(10));
        let first = LayoutEngine::new().layout_result_with(
            &snapshot_of(&estimated),
            Size::new(300, 400),
            &DefaultIntrinsicMeasurer,
            &HashMap::new(),
        );
        assert!(first.measured_items.iter().all(|item| item.extent == 32), "box 20 + margin 12");
        let mut cache = ExtentCache::new(10, ItemExtent::Estimated(10));
        for item in &first.measured_items {
            cache.record(item.index, item.extent);
        }
        let settled = LayoutEngine::new().layout_result_with(
            &snapshot_of(&estimated),
            Size::new(300, 400),
            &DefaultIntrinsicMeasurer,
            &HashMap::from([(list, cache)]),
        );
        for index in 0..3 {
            let rect = settled.rects[&NodeId::from_key(&format!("row-{index}"))];
            assert_eq!((rect.y, rect.height), (index * 32 + 5, 20), "row {index}");
        }

        let fixed = LayoutEngine::new()
            .layout(&snapshot_of(&rows(ItemExtent::Fixed(32))), Size::new(300, 400));
        let second = fixed[&NodeId::from_key("row-1")];
        assert_eq!((second.y, second.height), (32 + 5, 20), "a fixed slot holds box and margin");
    }

    #[test]
    fn layout_respects_fixed_height_and_gap() {
        let tree = Node::column(
            "root",
            [
                Node::label_with_layout("a", "a", LayoutStyle::new().height(SizeMode::Fixed(10))),
                Node::label_with_layout("b", "b", LayoutStyle::new().height(SizeMode::Fixed(20))),
            ],
        );
        let snapshot = snapshot_of(&tree);
        let engine = LayoutEngine::new();
        let rects = engine.layout(&snapshot, Size::new(200, 200));
        let a = rects[&NodeId::from_key("a")];
        let b = rects[&NodeId::from_key("b")];
        assert_eq!(a.height, 10);
        assert_eq!(b.height, 20);
        assert!(b.y > a.y);
    }

    #[test]
    fn nested_layout_coordinates_are_relative_to_parent() {
        let tree = Node::column(
            "root",
            [Node::column_with_layout(
                "inner",
                [Node::label("leaf", "leaf")],
                LayoutStyle::new(),
                ColumnStyle::new().padding(EdgeInsets::all(5)),
            )],
        );
        let snapshot = snapshot_of(&tree);
        let engine = LayoutEngine::new();
        let rects = engine.layout(&snapshot, Size::new(200, 200));
        let leaf = rects[&NodeId::from_key("leaf")];
        // Relative to `inner`'s own content rect, not the root's.
        assert_eq!(leaf.x, 5);
        assert_eq!(leaf.y, 5);
    }

    #[test]
    fn a_leafs_padding_is_measured_into_its_box() {
        let tree = Node::row(
            "root",
            [
                Node::label("plain", "badge"),
                Node::label("padded", "badge").with_style(
                    crate::style::VisualStyle::new().padding(EdgeInsets {
                        top: 2,
                        end: 8,
                        bottom: 2,
                        start: 8,
                    }),
                ),
            ],
        );
        let snapshot =
            TreeSnapshot::from_node_with_theme(&tree, &crate::style::Theme::default()).unwrap();
        let rects = LayoutEngine::new().layout(&snapshot, Size::new(400, 100));
        let plain = rects[&NodeId::from_key("plain")];
        let padded = rects[&NodeId::from_key("padded")];
        assert_eq!(padded.width, plain.width + 16);
    }

    // L3-RP7: a fixed child's size is taken out of the space a `Fill`
    // sibling shares, and counts toward its container's natural size.
    #[test]
    fn a_fixed_child_takes_its_space_from_a_filling_sibling_in_a_row() {
        let tree = Node::row_with_layout(
            "root",
            [
                Node::button_with_layout(
                    "fixed",
                    "Go",
                    LayoutStyle::new().width(SizeMode::Fixed(300)),
                ),
                Node::label_with_layout("fill", "rest", LayoutStyle::new().width(SizeMode::Fill)),
            ],
            LayoutStyle::new(),
            crate::layout::RowStyle::new().padding(EdgeInsets::all(0)).gap(0),
        );
        let rects = LayoutEngine::new().layout(&snapshot_of(&tree), Size::new(400, 100));
        let fill = rects[&NodeId::from_key("fill")];
        assert_eq!(fill.x, 300);
        assert_eq!(fill.x + fill.width, 400, "the filling label ends at the row's edge");
    }

    #[test]
    fn a_fixed_header_takes_its_space_from_a_filling_body_in_a_column() {
        let tree = Node::column_with_layout(
            "root",
            [
                Node::label_with_layout(
                    "header",
                    "h",
                    LayoutStyle::new().height(SizeMode::Fixed(200)),
                ),
                Node::label_with_layout("body", "b", LayoutStyle::new().height(SizeMode::Fill)),
            ],
            LayoutStyle::new(),
            ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0),
        );
        let rects = LayoutEngine::new().layout(&snapshot_of(&tree), Size::new(200, 300));
        let body = rects[&NodeId::from_key("body")];
        assert_eq!(body.y, 200);
        assert_eq!(body.y + body.height, 300, "the filling body ends at the column's edge");
    }

    #[test]
    fn an_auto_column_is_as_tall_as_the_fixed_child_it_holds() {
        let canvas = Node::canvas(
            "canvas",
            crate::graphics::DrawList::new(),
            LayoutStyle::new().height(SizeMode::Fixed(100)),
        );
        let tree = Node::column(
            "root",
            [
                Node::column_with_layout(
                    "holder",
                    [canvas],
                    LayoutStyle::new(),
                    ColumnStyle::new().padding(EdgeInsets::all(0)),
                ),
                Node::label("next", "next"),
            ],
        );
        let rects = LayoutEngine::new().layout(&snapshot_of(&tree), Size::new(300, 600));
        let holder = rects[&NodeId::from_key("holder")];
        let next = rects[&NodeId::from_key("next")];
        assert_eq!(holder.height, 100);
        assert!(next.y >= holder.y + holder.height, "the next label sits below the canvas");
    }

    // L3-RP7: a margin is space outside a node's box, counted once.
    #[test]
    fn a_margin_moves_a_child_and_does_not_grow_it() {
        let margin = EdgeInsets::all(10);
        let tree = Node::row_with_layout(
            "root",
            [
                Node::label_with_layout(
                    "auto",
                    "abc",
                    LayoutStyle::new().width(SizeMode::Auto).margin(margin),
                ),
                Node::label_with_layout("plain", "abc", LayoutStyle::new().width(SizeMode::Auto)),
            ],
            LayoutStyle::new(),
            crate::layout::RowStyle::new()
                .padding(EdgeInsets::all(0))
                .gap(0)
                .align_items(Alignment::Start),
        );
        let rects = LayoutEngine::new().layout(&snapshot_of(&tree), Size::new(400, 100));
        let auto = rects[&NodeId::from_key("auto")];
        let plain = rects[&NodeId::from_key("plain")];
        assert_eq!(auto.width, plain.width);
        assert_eq!(auto.height, plain.height);
        assert_eq!(plain.x, auto.x + auto.width + 10);
    }

    /// Counts every call into the measurer.
    #[derive(Default)]
    struct Counting(std::cell::Cell<usize>);

    impl IntrinsicMeasurer for Counting {
        fn measure(&self, kind: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size {
            self.0.set(self.0.get() + 1);
            DefaultIntrinsicMeasurer.measure(kind, text, max_width)
        }
    }

    // L3-F27: a leaf is measured a bounded number of times per pass, however
    // deep it sits.
    #[test]
    fn a_deep_tree_measures_each_leaf_a_bounded_number_of_times() {
        let mut node = Node::row("leaf-row", (0..4).map(|i| Node::label(format!("l{i}"), "word")));
        for depth in 0..20 {
            node = if depth % 2 == 0 {
                Node::column(format!("c{depth}"), [node, Node::label(format!("x{depth}"), "w")])
            } else {
                Node::row(format!("r{depth}"), [node, Node::label(format!("x{depth}"), "w")])
            };
        }
        let snapshot = snapshot_of(&node);
        let leaves = snapshot.ordered_nodes().iter().filter(|n| n.kind == NodeKind::Label).count();
        let counting = Counting::default();
        let _ = LayoutEngine::new().layout_with(&snapshot, Size::new(800, 600), &counting);
        assert!(
            counting.0.get() <= 4 * leaves,
            "{} measure calls for {leaves} leaves",
            counting.0.get()
        );
    }

    #[test]
    fn extreme_constraints_do_not_panic_or_produce_negative_geometry() {
        let tree = Node::column(
            "root",
            [Node::label_with_layout(
                "huge",
                "x".repeat(10_000),
                LayoutStyle::new()
                    .width(SizeMode::Fixed(u32::MAX))
                    .height(SizeMode::Fixed(u32::MAX))
                    .constraints(Constraints::new().with_max_width(i32::MAX)),
            )],
        );
        let snapshot = snapshot_of(&tree);
        let engine = LayoutEngine::new();
        let rects = engine.layout(&snapshot, Size::new(u32::MAX, u32::MAX));
        let huge = rects[&NodeId::from_key("huge")];
        assert!(huge.width >= 0);
        assert!(huge.height >= 0);
    }
}
