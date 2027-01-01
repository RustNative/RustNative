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
    Alignment, ContentSize, HOST_LENGTH, Margin, Overflow, Rect, ResolvedContainerStyle,
    ScrollOffset, Size, SizeMode, Spanning, follow_content, origin_near, place_from, size_tracks,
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
    /// How far each container scrolls along each axis: what its content is
    /// longer by than itself. Nothing for one that does not scroll
    /// ([`Overflow::Scroll`]), however long its content: a host that keeps
    /// each offset [within](ScrollOffset::within) this has none where nothing
    /// scrolls, and starts from the start when it scrolls again.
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
        snapshot.direction_of(base, id)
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
    /// assert_eq!(first.x + first.width, 200 - SizeMode::px(RowStyle::new().padding.start));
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
            sizes: RefCell::new(std::mem::take(&mut cache.sizes)),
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
                    pass.sizes.borrow_mut().take(at);
                }
                current = snapshot.get(at).and_then(|node| node.parent);
            }
        }
        pass.layout_node(root, root_rect, &mut cache.result);
        cache.sizes = pass.sizes.into_inner();
        cache.parents = pass.parents.into_inner();
        cache.lists = pass.lists.into_inner();
        cache.visited = pass.visited.into_inner();
        &cache.result
    }
}

/// A node's box heights at the last few box widths asked about (newest
/// first): a pass asks a node at one or two widths, so a few slots answer a
/// pass, and a cache kept across a window resized through hundreds of widths
/// stays bounded.
#[derive(Debug, Clone, Copy, Default)]
struct Heights([Option<(Option<i32>, i32)>; 3]);

impl Heights {
    fn at(&self, width: Option<i32>) -> Option<i32> {
        self.0.iter().flatten().find(|(asked, _)| *asked == width).map(|(_, height)| *height)
    }

    fn remember(&mut self, width: Option<i32>, height: i32) {
        self.0 = [Some((width, height)), self.0[0], self.0[1]];
    }

    /// Whether `height` still says each of these, asked at every width.
    fn hold(&self, height: impl Fn(Option<i32>) -> i32) -> bool {
        // Each its own question: all are asked, so all are cached again.
        self.0.iter().flatten().filter(|(asked, was)| height(*asked) != *was).count() == 0
    }
}

/// What one node measures, which only it and what is in it decide.
#[derive(Debug, Clone, Copy, Default)]
struct NodeSizes {
    /// Its natural box width.
    width: Option<i32>,
    /// Its natural box heights, by the box width asked about.
    heights: Heights,
    /// The least box width it can do with ([`Pass::least_width`]).
    least_width: Option<i32>,
    /// The least box heights it can do with ([`Pass::least_height`]).
    least_heights: Heights,
}

/// Each node's sizes. They are kept and forgotten together: a pass that kept
/// the natural ones alone measured the least ones of a whole window again.
#[derive(Debug, Clone, Default)]
struct Sizes(HashMap<NodeId, NodeSizes>);

impl Sizes {
    fn of(&self, id: NodeId) -> NodeSizes {
        self.0.get(&id).copied().unwrap_or_default()
    }

    fn entry(&mut self, id: NodeId) -> &mut NodeSizes {
        self.0.entry(id).or_default()
    }

    /// Forgets `id`'s sizes: it, or something in it, changed.
    fn take(&mut self, id: NodeId) -> NodeSizes {
        self.0.remove(&id).unwrap_or_default()
    }
}

/// What a layout keeps between passes so the next one redoes only what
/// changed (see [`LayoutEngine::relayout`]).
#[derive(Debug, Clone, Default)]
pub struct LayoutCache {
    result: LayoutResult,
    sizes: Sizes,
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
                    self.sizes.take(node.id);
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
                self.sizes.take(at);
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
    sizes: RefCell<Sizes>,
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
        let range = match overflow {
            Overflow::Scroll => content_size.beyond(rect.size()),
            Overflow::Visible | Overflow::Clip => ContentSize::default(),
        };
        result.scroll_ranges.insert(node.id, range);
    }

    /// What a column always gives up at its end edge for the host's scroll
    /// bar ([`IntrinsicMeasurer::scroll_gutter`]).
    fn scroll_gutter(&self, node: &TreeNode) -> i32 {
        if node.scrolls_down() { SizeMode::px(self.measurer.scroll_gutter()) } else { 0 }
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
        let gutter = SizeMode::px(self.measurer.scroll_gutter());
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
        // What lies across tracks that do not follow it needs no measuring.
        let follow = |tracks: &[super::Track], start, span, given: Option<i32>| {
            span == 1 || follow_content(tracks, start, span, given.is_none())
        };
        let mut across = Vec::new();
        for (child, placement) in children.iter().zip(placements) {
            let (start, span) = (placement.column, placement.column_span);
            if follow(&grid.columns, start, span, width) {
                let wanted =
                    self.natural_width(child).saturating_add(child.layout.margin.horizontal());
                across.push(Spanning { start, span, wanted });
            }
        }
        let gap = SizeMode::px(grid.gap);
        let widths = size_tracks(&grid.columns, columns, across, gap, width);
        let mut down = Vec::new();
        for (child, placement) in children.iter().zip(placements) {
            let (start, span) = (placement.row, placement.row_span);
            if follow(&grid.rows, start, span, height) {
                let available = track_span(&widths, gap, placement.column, placement.column_span)
                    .saturating_sub(child.layout.margin.horizontal())
                    .max(0);
                let width =
                    child.layout.constraints.clamp_width(grid_box(child.layout.width, available));
                let wanted = self
                    .natural_height(child, Some(width))
                    .saturating_add(child.layout.margin.vertical());
                down.push(Spanning { start, span, wanted });
            }
        }
        let heights = size_tracks(&grid.rows, rows, down, gap, height);
        (widths, heights)
    }

    /// A grid's natural `(width, height)`, its rows measured at `width`.
    fn grid_natural(&self, node: &TreeNode, width: Option<i32>) -> (i32, i32) {
        let Some(grid) = &node.grid else { return (0, 0) };
        let children = self.visible_children(node.id);
        let (placements, rows) = Self::grid_cells(grid, &children);
        let padding = Margin::from(grid.padding);
        let inner = width.map(|width| width.saturating_sub(padding.horizontal()).max(0));
        let (widths, heights) = self.grid_tracks(grid, &children, &placements, rows, inner, None);
        let gap = SizeMode::px(grid.gap);
        (
            track_span(&widths, gap, 0, widths.len()).saturating_add(padding.horizontal()),
            track_span(&heights, gap, 0, heights.len()).saturating_add(padding.vertical()),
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
        let padding = Margin::from(grid.padding);
        let content = inner_rect(rect, padding);
        let (placements, rows) = Self::grid_cells(grid, children);
        let (widths, heights) = self.grid_tracks(
            grid,
            children,
            &placements,
            rows,
            Some(content.width),
            Some(content.height),
        );
        let gap = SizeMode::px(grid.gap);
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
            let child_rect = Rect::new(
                inner.x,
                inner.y,
                constrained(
                    child,
                    Axis::Horizontal,
                    grid_box(child.layout.width, inner.width),
                    inner.width,
                ),
                constrained(
                    child,
                    Axis::Vertical,
                    grid_box(child.layout.height, inner.height),
                    inner.height,
                ),
            );
            self.layout_node(child, child_rect, result);
        }
        Size::new(
            u32::try_from(
                track_span(&widths, gap, 0, widths.len()).saturating_add(padding.horizontal()),
            )
            .unwrap_or(0),
            u32::try_from(
                track_span(&heights, gap, 0, heights.len()).saturating_add(padding.vertical()),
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
            let free = height.saturating_sub(used);
            if free < 0 && !style.scrolls {
                let leasts = children
                    .iter()
                    .zip(&plan)
                    .map(|(child, (width, _))| self.least_height(child, *width))
                    .collect::<Vec<_>>();
                give_way(plan.iter_mut().map(|(_, height)| height), &leasts, free.saturating_neg());
            }
            share(
                children,
                plan.iter_mut().map(|(_, height)| height),
                free,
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
        let free = width.saturating_sub(used);
        if free < 0 && !style.scrolls {
            let leasts = children.iter().map(|child| self.least_width(child)).collect::<Vec<_>>();
            give_way(widths.iter_mut(), &leasts, free.saturating_neg());
        }
        share(
            children,
            widths.iter_mut(),
            free,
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
    /// parent too small to hold it, and the container overflows instead; a
    /// virtual list's does not, see [`Self::least_height`]).
    fn cross_size(
        child: &TreeNode,
        axis: Axis,
        alignment: Alignment,
        available: i32,
        natural: impl FnOnce() -> i32,
    ) -> i32 {
        let mode = match axis {
            Axis::Horizontal => child.layout.width,
            Axis::Vertical => child.layout.height,
        };
        let size = match (alignment, mode) {
            (Alignment::Stretch, SizeMode::Auto) | (_, SizeMode::Fill) => available,
            (_, SizeMode::Auto) => natural(),
            (_, SizeMode::Fixed(value)) => SizeMode::px(value),
        };
        let available = available.max(0);
        constrained(child, axis, size.max(0).min(available), available)
    }

    fn layout_column(
        &self,
        rect: Rect,
        children: &[&TreeNode],
        style: ResolvedContainerStyle,
        result: &mut LayoutResult,
    ) -> Size {
        let ResolvedContainerStyle { padding, gap, align_items, .. } = style;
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
        let ResolvedContainerStyle { padding, gap, align_items, .. } = style;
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
        let was = self.sizes.borrow_mut().take(node.id);
        let same_width = was.width.is_none_or(|width| self.natural_width(node) == width);
        let same_heights = was.heights.hold(|width| self.natural_height(node, width));
        // Text as wide as it was can have a longer word. (A leaf's least
        // height is its natural one.)
        let same_least = was.least_width.is_none_or(|least| self.least_width(node) == least);
        same_width && same_heights && same_least
    }

    /// A node's natural box width: its `Fixed` width if it states one,
    /// else what its content measures, within its constraints.
    fn natural_width(&self, node: &TreeNode) -> i32 {
        if let Some(width) = self.sizes.borrow().of(node.id).width {
            return width;
        }
        tally(1);
        let width = match node.layout.width {
            SizeMode::Fixed(value) => SizeMode::px(value),
            SizeMode::Auto | SizeMode::Fill => self.content_width(node),
        };
        let width = node.layout.constraints.clamp_width(width);
        self.sizes.borrow_mut().entry(node.id).width = Some(width);
        width
    }

    /// A node's natural box height when its box is `width` wide (`None`:
    /// as wide as it likes): its `Fixed` height if it states one, else what
    /// its content measures, within its constraints.
    fn natural_height(&self, node: &TreeNode, width: Option<i32>) -> i32 {
        if let Some(height) = self.sizes.borrow().of(node.id).heights.at(width) {
            return height;
        }
        tally(1);
        let height = match node.layout.height {
            SizeMode::Fixed(value) => SizeMode::px(value),
            SizeMode::Auto | SizeMode::Fill => self.content_height(node, width),
        };
        let height = node.layout.constraints.clamp_height(height);
        self.sizes.borrow_mut().entry(node.id).heights.remember(width, height);
        height
    }

    /// The least box width `node` can do with in a row too narrow for its
    /// children: that of its widest word where its text wraps, nothing for
    /// a container that scrolls sideways, what its children can do with for
    /// any other row or column, and its natural width otherwise.
    fn least_width(&self, node: &TreeNode) -> i32 {
        let natural = self.natural_width(node);
        if matches!(node.layout.width, SizeMode::Fixed(_)) {
            return natural;
        }
        if is_list_along(node, Axis::Horizontal) {
            return 0;
        }
        if let Some(least) = self.sizes.borrow().of(node.id).least_width {
            return least;
        }
        tally(1);
        let sum = |style: ResolvedContainerStyle, along: bool| {
            let children = self.visible_children(node.id);
            let widths = children.iter().map(|child| {
                self.least_width(child).saturating_add(child.layout.margin.horizontal())
            });
            let content = if along {
                widths.fold(gaps(style.gap, children.len()), i32::saturating_add)
            } else {
                widths.max().unwrap_or(0).saturating_add(self.scroll_gutter(node))
            };
            content.saturating_add(style.padding.horizontal())
        };
        let least = match node.kind {
            NodeKind::Label => {
                let text = node.shown_text();
                self.widest_word(node, text.as_deref().unwrap_or_default()).map_or(
                    natural,
                    // Not from `natural`, which the node's own limits cut.
                    |word| word.saturating_add(leaf_padding(node).horizontal()),
                )
            }
            NodeKind::Control => {
                let text = node.control.as_ref().and_then(crate::Control::wrapping_text);
                let text = text.unwrap_or_default();
                self.widest_word(node, text).map_or(natural, |word| {
                    let mark = self.content_width(node).saturating_sub(self.text_width(node, text));
                    word.saturating_add(mark.max(0))
                })
            }
            NodeKind::Row => {
                let style = ResolvedContainerStyle::from(node.row_style.unwrap_or_default());
                if style.scrolls { 0 } else { sum(style, true) }
            }
            NodeKind::Column if node.grid.is_none() && node.virtualization.is_none() => {
                sum(node.column_style.unwrap_or_default().into(), false)
            }
            _ => natural,
        };
        let least = node.layout.constraints.clamp_width(least).min(natural);
        self.sizes.borrow_mut().entry(node.id).least_width = Some(least);
        least
    }

    /// How wide the widest word of `text` is in `node`'s font, or `None`
    /// where it has no word. One call to the measurer, however many words:
    /// they are measured a word to a line.
    fn widest_word(&self, node: &TreeNode, text: &str) -> Option<i32> {
        let words = one_word_a_line(text, self.measurer.breaks_inside_words());
        (!words.is_empty()).then(|| self.text_width(node, &words))
    }

    /// How wide `text` is where nothing but its own line breaks breaks it, in
    /// `node`'s font.
    fn text_width(&self, node: &TreeNode, text: &str) -> i32 {
        let typography = node.visual_style.properties().typography_override();
        self.measurer.measure_styled(NodeKind::Label, Some(text), None, typography).width as i32
    }

    /// The natural size of `node`'s control within `max_width`, in the
    /// node's font.
    fn control_size(&self, node: &TreeNode, max_width: Option<i32>) -> Size {
        let typography = node.visual_style.properties().typography_override();
        node.control.as_ref().map_or(Size::new(0, 0), |control| {
            self.measurer.measure_control(control, max_width, typography)
        })
    }

    /// The least box height `node` can do with, `width` wide, in a column
    /// too low for its children: nothing for one that scrolls down, what its
    /// children can do with for a row or column that does not scroll, and its
    /// natural height otherwise. Only what scrolls along an axis gives way
    /// along it: a row that scrolls sideways keeps its height.
    ///
    /// A virtual list gives up a least height too. It states one to be seen
    /// at all in a parent as high as its content; held to it in a lower
    /// parent, its last items could be scrolled to by nobody.
    fn least_height(&self, node: &TreeNode, width: i32) -> i32 {
        let natural = self.natural_height(node, Some(width));
        if is_leaf(node.kind) || matches!(node.layout.height, SizeMode::Fixed(_)) {
            return natural;
        }
        if is_list_along(node, Axis::Vertical) {
            return 0;
        }
        if let Some(least) = self.sizes.borrow().of(node.id).least_heights.at(Some(width)) {
            return least;
        }
        tally(1);
        let least = match node.kind {
            // A list, a column, or a grid.
            NodeKind::Column if node.scrolls_down() => 0,
            NodeKind::Row
                if node.row_style.is_some_and(|style| style.overflow == Overflow::Scroll) =>
            {
                natural
            }
            NodeKind::Column | NodeKind::Row
                if node.grid.is_none() && node.virtualization.is_none() =>
            {
                self.flow_height(node, width, |child, width| self.least_height(child, width))
            }
            _ => natural,
        };
        let least = node.layout.constraints.clamp_height(least).min(natural);
        self.sizes.borrow_mut().entry(node.id).least_heights.remember(Some(width), least);
        least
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
            NodeKind::Control => self.control_size(node, None).width as i32,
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
                let style = ResolvedContainerStyle::from(node.column_style.unwrap_or_default());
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
                let style = ResolvedContainerStyle::from(node.row_style.unwrap_or_default());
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
            NodeKind::Control => self.control_size(node, width).height as i32,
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
                let width = width.unwrap_or_else(|| self.natural_width(node));
                self.flow_height(node, width, |child, width| {
                    self.natural_height(child, Some(width))
                })
            }
        }
    }

    /// How high a row or a column `width` wide is around children each as
    /// high as `height` says at its width: the one the very plan placement
    /// will use gives it.
    fn flow_height(
        &self,
        node: &TreeNode,
        width: i32,
        height: impl Fn(&TreeNode, i32) -> i32,
    ) -> i32 {
        let (style, is_row): (ResolvedContainerStyle, bool) = match node.kind {
            NodeKind::Row => (node.row_style.unwrap_or_default().into(), true),
            _ => (node.column_style.unwrap_or_default().into(), false),
        };
        let children = self.visible_children(node.id);
        let inner = width
            .saturating_sub(style.padding.horizontal())
            .saturating_sub(self.scroll_gutter(node))
            .max(0);
        let outer = |child: &TreeNode, width: i32| {
            height(child, width).saturating_add(child.layout.margin.vertical())
        };
        let content = if is_row {
            let widths = self.row_plan(&children, inner, style);
            children.iter().zip(widths).map(|(child, width)| outer(child, width)).max().unwrap_or(0)
        } else {
            let plan = self.column_plan(&children, inner, None, style);
            children
                .iter()
                .zip(plan)
                .map(|(child, (width, _))| outer(child, width))
                .fold(gaps(style.gap, children.len()), i32::saturating_add)
        };
        content.saturating_add(style.padding.vertical())
    }
}

/// The most characters without a space between them that text is kept wide
/// enough for, where its host can break it between any two.
const LONGEST_RUN: usize = 12;

/// The words of `text`, a word to a line: what cannot be broken when it
/// wraps, on a host that breaks inside words or on one that does not
/// ([`IntrinsicMeasurer::breaks_inside_words`]). Of what can, as much as
/// text is kept wide enough for.
fn one_word_a_line(text: &str, breaks_inside_words: bool) -> String {
    let mut lines = String::with_capacity(text.len());
    // How many characters the line has, and whether it can be broken.
    let (mut run, mut breakable) = (0, breaks_inside_words);
    for character in text.chars() {
        // A no-break space is part of the word it is in.
        let space =
            character.is_whitespace() && !matches!(character, '\u{a0}' | '\u{2007}' | '\u{202f}');
        let may_break = breaks_inside_words || is_written_without_spaces(character);
        if space || may_break != breakable {
            run = 0;
        }
        breakable = may_break;
        if space {
            continue;
        }
        if run == 0 && !lines.is_empty() {
            lines.push('\n');
        }
        run += 1;
        if !may_break || run <= LONGEST_RUN {
            lines.push(character);
        }
    }
    lines
}

/// Whether `character` is of a script that puts no spaces between its
/// words and that a host which breaks no word breaks all the same: Chinese
/// and Japanese, Thai and Burmese. Windows is that host, and `DrawTextW`
/// draws Lao, Khmer, Tibetan, half-width katakana and full-width letters in
/// one line however narrow it is: they are words like any other, or their
/// end is cut off.
const fn is_written_without_spaces(character: char) -> bool {
    matches!(
        character,
        '\u{e00}'..='\u{e7f}'
            | '\u{1000}'..='\u{109f}'
            | '\u{2e80}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{3ffff}'
    )
}

/// Whether `node` is a virtual list of no fixed length that runs along
/// `axis`.
fn is_list_along(node: &TreeNode, axis: Axis) -> bool {
    let length = match axis {
        Axis::Horizontal => node.layout.width,
        Axis::Vertical => node.layout.height,
    };
    node.virtualization.is_some_and(|list| list.axis == axis)
        && !matches!(length, SizeMode::Fixed(_))
}

/// `size` along `axis` as `child`'s constraints have it: within `available`
/// for a virtual list along it, whatever least length it states.
fn constrained(child: &TreeNode, axis: Axis, size: i32, available: i32) -> i32 {
    let constraints = child.layout.constraints;
    let size = match axis {
        Axis::Horizontal => constraints.clamp_width(size),
        Axis::Vertical => constraints.clamp_height(size),
    };
    if is_list_along(child, axis) { size.min(available) } else { size }
}

/// Takes `over` from `sizes`, the largest first, none to less than its own
/// of `leasts`: the small ones stay whole, and those that are cut end as
/// large as each other. What nobody can give is left, and overflows.
fn give_way<'s>(sizes: impl Iterator<Item = &'s mut i32>, leasts: &[i32], over: i32) {
    let sizes = sizes.zip(leasts).collect::<Vec<_>>();
    let cut = |size: i32, least: i32, level: i32| size.min(level.max(least));
    let total = |level: i32| -> i64 {
        sizes.iter().map(|(size, least)| i64::from(cut(**size, **least, level))).sum()
    };
    let target = total(i32::MAX) - i64::from(over);
    // The highest level at which they fit.
    let (mut level, mut above) = (0, i32::MAX);
    while level < above {
        let middle = level + (above - level) / 2 + 1;
        if total(middle) <= target {
            level = middle;
        } else {
            above = middle - 1;
        }
    }
    // Fewer pixels than there are sizes to cut: one more each would not fit.
    let mut left = target - total(level);
    for (size, least) in sizes {
        let mut given = cut(*size, *least, level);
        if left > 0 && given == level && given < *size {
            given += 1;
            left -= 1;
        }
        *size = given;
    }
}

/// Hands `free` space out to the `Fill` children among `children` — an
/// equal share each, the remainder to the first — on top of the sizes
/// `sizes` already holds for every child, `Fixed` ones included. Nothing is
/// taken away when `free` is negative: that is for [`give_way`], and in a
/// container that scrolls its scroll range is for it.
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
    gap.saturating_mul(child_gap_count(count))
}

/// The length of `count` tracks from `start`, with the gaps between them.
fn track_span(sizes: &[i32], gap: i32, start: usize, count: usize) -> i32 {
    let end = start.saturating_add(count).min(sizes.len());
    sizes[start.min(end)..end]
        .iter()
        .copied()
        .fold(gaps(gap, end - start.min(end)), i32::saturating_add)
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
fn leaf_padding(node: &TreeNode) -> Margin {
    node.visual_style.properties().padding_override().unwrap_or_default().into()
}

/// What `edges` leave of `rect`: a box's padding, or a cell's margin.
fn inner_rect(rect: Rect, edges: Margin) -> Rect {
    Rect::new(
        rect.x.saturating_add(edges.start),
        rect.y.saturating_add(edges.top),
        rect.width.saturating_sub(edges.horizontal()).max(0),
        rect.height.saturating_sub(edges.vertical()).max(0),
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
    use crate::geometry::EdgeInsets;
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
    struct Barred(u32);

    impl IntrinsicMeasurer for Barred {
        fn measure(&self, kind: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size {
            DefaultIntrinsicMeasurer.measure(kind, text, max_width)
        }

        fn scroll_gutter(&self) -> u32 {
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
        let laid_out = |height: u32, measurer: &Barred| {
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

    // Found in U51c: a host kept the offset of a container that no longer
    // scrolled, for it had a range all the same.
    #[test]
    fn only_a_container_that_scrolls_has_a_range() {
        let ranges = [Overflow::Scroll, Overflow::Visible, Overflow::Clip].map(|overflow| {
            let size = LayoutStyle::new().width(SizeMode::Fixed(90)).height(SizeMode::Fixed(90));
            let tall = Node::label_with_layout("tall", "", size);
            let style = ColumnStyle::new().padding(EdgeInsets::all(0)).overflow(overflow);
            let root = Node::column_with_layout("root", [tall], LayoutStyle::new(), style);
            let output = LayoutEngine::new().layout_result_with(
                &snapshot_of(&root),
                Size::new(50, 60),
                &DefaultIntrinsicMeasurer,
                &HashMap::new(),
            );
            let root = NodeId::from_key("root");
            assert_eq!(output.content_sizes[&root].height, 90, "{overflow:?}");
            output.scroll_ranges[&root]
        });
        let none = ContentSize::default();
        assert_eq!(ranges, [ContentSize::new(ranges[0].width, 30), none, none]);
    }

    /// A row that scrolls down, around `children`, at least `height` high.
    fn tall_row(key: String, height: u32, children: Vec<Node>) -> Node {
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
                tall_row(format!("row-{level}"), 1_000 - level.unsigned_abs() * 10, vec![inside])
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
        assert_eq!(list.height, 400 - SizeMode::px(ColumnStyle::new().padding.vertical()));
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
        let margin = Margin { top: 5, end: 0, bottom: 7, start: 0 };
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

    // Review of core: the diff said a changed padding moves nothing, so a
    // host kept the box measured with the old one.
    #[test]
    fn a_leaf_whose_padding_alone_changes_is_laid_out_again() {
        let theme = crate::style::Theme::default();
        let view = |padding: u32| {
            let style = crate::style::VisualStyle::new().padding(EdgeInsets::all(padding));
            let own_width = LayoutStyle::new().width(SizeMode::Auto);
            Node::row(
                "root",
                [Node::label_with_layout("badge", "badge", own_width).with_style(style)],
            )
        };
        let mut snapshot = TreeSnapshot::default();
        let _first = snapshot.update(&view(2), Some(&theme)).unwrap();
        let before = LayoutEngine::new().layout(&snapshot, Size::new(400, 100));
        let diff = snapshot.update(&view(8), Some(&theme)).unwrap();
        let after = LayoutEngine::new().layout(&snapshot, Size::new(400, 100));
        let badge = NodeId::from_key("badge");
        assert_eq!(after[&badge].width, before[&badge].width + 12);
        assert!(diff.invalidates_layout(), "what changed its size asks for layout");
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

    // A50: the most an inset or a gap holds is twice what layout counts to.
    #[test]
    fn a_padding_or_a_gap_past_the_largest_length_is_the_largest() {
        let laid_out = |most: u32| {
            let padding = EdgeInsets::all(most);
            let child = |key: &str| {
                let style = crate::style::VisualStyle::new().padding(padding);
                Node::label(format!("{key}-label"), "text").with_style(style)
            };
            let fixed = LayoutStyle::new().height(SizeMode::Fixed(40));
            let auto = crate::layout::Track::Auto;
            let grid = crate::GridStyle::new([auto, auto]).gap(most).padding(padding);
            let tree = Node::column(
                "root",
                [
                    Node::column_with_layout(
                        "column",
                        [child("column"), Node::label("below", "text")],
                        fixed,
                        ColumnStyle::new().gap(most).padding(padding),
                    ),
                    Node::row_with_layout(
                        "row",
                        [child("row"), Node::label("beside", "text")],
                        fixed,
                        crate::layout::RowStyle::new().gap(most).padding(padding),
                    ),
                    Node::grid(
                        "grid",
                        grid,
                        LayoutStyle::new(),
                        [child("grid"), Node::label("next", "text")],
                    ),
                ],
            );
            LayoutEngine::new().layout(&snapshot_of(&tree), Size::new(400, 300))
        };
        let rects = laid_out(u32::MAX);
        assert_eq!(rects.len(), 10);
        assert_eq!(rects, laid_out(i32::MAX.unsigned_abs()));
        assert!(rects.values().all(|rect| rect.width >= 0 && rect.height >= 0 && rect.x >= 0));
    }

    // L3-RP7: a margin is space outside a node's box, counted once.
    #[test]
    fn a_margin_moves_a_child_and_does_not_grow_it() {
        let margin = Margin::all(10);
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

    fn rects_of(node: &Node, width: u32, height: u32) -> HashMap<NodeId, Rect> {
        LayoutEngine::new().layout(&snapshot_of(node), Size::new(width, height))
    }

    fn bare_row(key: &str, children: Vec<Node>, overflow: Overflow) -> Node {
        let style = crate::layout::RowStyle::new().padding(EdgeInsets::all(0)).gap(0);
        Node::row_with_layout(key, children, LayoutStyle::new(), style.overflow(overflow))
    }

    // A2: what a node can do with is part of what it measures. Text as wide
    // as it was, with a longer word, kept the row around it as it was.
    #[test]
    fn a_longer_word_in_text_as_wide_as_it_was_lays_its_row_out_again() {
        let row = |note: &str| {
            let children = vec![Node::label("note", note), Node::button("open", "Open")];
            bare_row("row", children, Overflow::Clip)
        };
        let engine = LayoutEngine::new();
        let mut cache = LayoutCache::default();
        let mut snapshot = snapshot_of(&row("one two six"));
        let (size, none) = (Size::new(80, 400), HashMap::new());
        let measurer = &DefaultIntrinsicMeasurer;
        engine.relayout(&mut cache, &snapshot, size, measurer, &none, None);
        let before = cache.result().rects[&NodeId::from_key("note")];
        let diff = snapshot.update(&row("one twosix!"), None).unwrap();
        let after = engine.relayout(&mut cache, &snapshot, size, measurer, &none, Some(&diff));
        assert_ne!(after.rects[&NodeId::from_key("note")], before);
        assert_eq!(*after, engine.layout_result_with(&snapshot, size, measurer, &none));
    }

    // A2: the least sizes of a whole window were measured again on every
    // pass over a column too low for it.
    #[test]
    fn an_edit_in_a_column_too_low_for_it_measures_nothing_beside_it() {
        let groups = if cfg!(miri) { 10 } else { 100 };
        let view = |more: bool| {
            let group = |n: usize| {
                let labels = (0..10).map(|i| Node::label(format!("{n}-{i}"), "text"));
                let extra = (more && n == 0).then(|| Node::label("extra", "extra"));
                Node::column(format!("group-{n}"), labels.chain(extra))
            };
            Node::column("root", (0..groups).map(group))
        };
        let engine = LayoutEngine::new();
        let mut cache = LayoutCache::default();
        let mut snapshot = snapshot_of(&view(false));
        let (size, none) = (Size::new(400, 300), HashMap::new());
        let measurer = &DefaultIntrinsicMeasurer;
        engine.relayout(&mut cache, &snapshot, size, measurer, &none, None);
        let diff = snapshot.update(&view(true), None).unwrap();
        cache.absorb(&snapshot, &diff);
        let known = cache.sizes.0.values().filter(|sizes| sizes.least_heights.0[0].is_some());
        assert_eq!(known.count(), groups - 1, "of every group but the one edited");
    }

    // A2 (U38): a row's children kept their natural widths whatever the row
    // had, and the last of them was past its end.
    #[test]
    fn text_in_a_row_too_narrow_for_it_gives_way_the_longest_first() {
        let row = |overflow| {
            let children = vec![
                Node::label("name", "Name"),                    // 32
                Node::label("note", "one two three four five"), // 184
                Node::checkbox("done", "one two three", false), // 128
                Node::button("open", "Open"),                   // 56
            ];
            bare_row("row", children, overflow)
        };
        let widths = |width: u32, overflow| {
            let rects = rects_of(&row(overflow), width, 400);
            ["name", "note", "done", "open"].map(|key| rects[&NodeId::from_key(key)].width)
        };
        assert_eq!(widths(400, Overflow::Clip), [32, 184, 128, 56], "all fit");
        assert_eq!(widths(360, Overflow::Clip), [32, 144, 128, 56]);
        assert_eq!(widths(301, Overflow::Clip), [32, 107, 106, 56], "to the last pixel");
        // No word is broken: `three` is 40, and 64 beside its box.
        assert_eq!(widths(100, Overflow::Clip), [32, 40, 64, 56]);
        assert_eq!(widths(100, Overflow::Scroll), [32, 184, 128, 56], "scrolled to instead");
        let rects = rects_of(&row(Overflow::Clip), 301, 400);
        assert!(rects[&NodeId::from_key("open")].x + 56 <= 301);
    }

    // A2: nor does it matter how deep the text is.
    #[test]
    fn a_column_of_text_in_a_row_gives_way_to_no_less_than_its_button() {
        let column = Node::column_with_layout(
            "column",
            [Node::label("text", "a b ".repeat(50)), Node::button("wide", "twelve chars")],
            LayoutStyle::new(),
            ColumnStyle::new().padding(EdgeInsets::all(0)),
        );
        let row = bare_row("row", vec![column, Node::button("open", "Open")], Overflow::Clip);
        let width = |of: u32| rects_of(&row, of, 400)[&NodeId::from_key("column")].width;
        assert_eq!(width(300), 244);
        assert_eq!(width(100), 120, "twelve characters and the button's own 24");
    }

    // U51c review 1: the least was taken from a width that `max_width` had
    // cut, and was nothing: one letter a line.
    #[test]
    fn text_with_limits_of_its_own_gives_way_to_no_less_than_its_longest_word() {
        let text = ["word"; 20].join(" ");
        let limits = Constraints::new();
        let widths = |limits, first: &dyn Fn(LayoutStyle) -> Node| {
            let button = LayoutStyle::new().width(SizeMode::Fixed(150));
            let children = vec![
                first(LayoutStyle::new().constraints(limits)),
                Node::button_with_layout("open", "Open", button),
            ];
            let rects = rects_of(&bare_row("row", children, Overflow::Clip), 150, 4_000);
            ["text", "open"].map(|key| rects[&NodeId::from_key(key)].width)
        };
        let label = |layout| Node::label_with_layout("text", text.clone(), layout);
        assert_eq!(widths(limits, &label), [32, 150]);
        assert_eq!(widths(limits.with_max_width(100), &label), [32, 150]);
        assert_eq!(widths(limits.with_max_width(20), &label), [20, 150], "it states less");
        assert_eq!(widths(limits.with_min_width(60), &label), [60, 150]);
        assert_eq!(widths(limits.with_min_width(900), &label), [900, 150], "wider than its text");
        let mark = |layout| {
            let control = crate::Control::Checkbox { label: text.clone(), checked: false };
            Node::control_with_layout("text", control, layout)
        };
        assert_eq!(widths(limits.with_max_width(100), &mark), [24 + 32, 150], "and its box");
    }

    /// A Chinese character and a `W` are 16 wide, and any other 8; twice
    /// that in a font of 20 or more. Text fills each line of 32, words or not.
    #[derive(Default)]
    struct Glyphs {
        /// Says it breaks no word, as Windows does.
        whole_words: bool,
        calls: std::cell::Cell<usize>,
    }

    impl IntrinsicMeasurer for Glyphs {
        fn measure(&self, _: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size {
            self.calls.set(self.calls.get() + 1);
            let wide = |c: char| if c > '\u{2e7f}' || c == 'W' { 16 } else { 8 };
            let lines = text.unwrap_or_default().split('\n');
            let widths = lines.map(|line| line.chars().map(wide).sum::<u32>().max(1));
            let widths = widths.collect::<Vec<_>>();
            let natural = widths.iter().copied().max().unwrap_or(1);
            let within = max_width.map_or(natural, |width| natural.min(width.max(1) as u32));
            Size::new(within, widths.iter().map(|width| width.div_ceil(within) * 32).sum())
        }

        fn breaks_inside_words(&self) -> bool {
            !self.whole_words
        }

        fn measure_styled(
            &self,
            kind: NodeKind,
            text: Option<&str>,
            max_width: Option<i32>,
            typography: Option<&crate::Typography>,
        ) -> Size {
            let size = self.measure(kind, text, max_width);
            Size::new(
                size.width * if typography.is_some_and(|font| font.size >= 20) { 2 } else { 1 },
                size.height,
            )
        }
    }

    fn rects_in_glyphs(node: &Node, width: u32, glyphs: &Glyphs) -> HashMap<NodeId, Rect> {
        let measured = HashMap::new();
        let size = Size::new(width, 400);
        // With a theme, which is what gives a node the font it names.
        let snapshot = TreeSnapshot::from_node_with_theme(node, &crate::Theme::default()).unwrap();
        LayoutEngine::new().layout_result_with(&snapshot, size, glyphs, &measured).rects
    }

    /// How wide `text` is in a row with no room for it, beside a button, and
    /// how many calls to `glyphs` the row took.
    fn squeezed(text: &str, glyphs: &Glyphs) -> [i32; 2] {
        let bare = ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0);
        let label = Node::label("text", text);
        let mark = Node::checkbox("text", text, false);
        let [label, mark] = [label, mark].map(|text| {
            let open = Node::button("open", "a long enough caption");
            let row = bare_row("row", vec![text, open], Overflow::Clip);
            // In a column, as the root is as high as the window.
            let root = Node::column_with_layout("root", [row], LayoutStyle::new(), bare);
            rects_in_glyphs(&root, 40, glyphs)[&NodeId::from_key("text")].width
        });
        [label, mark - 24]
    }

    // U51c second review 3: the word of the most characters was taken for the
    // widest, and a longer one was cut off where the host breaks no word.
    #[test]
    fn text_that_wraps_is_kept_as_wide_as_its_widest_word() {
        let (breaks, whole) =
            (Glyphs::default(), Glyphs { whole_words: true, ..Glyphs::default() });
        for (text, broken, unbroken) in [
            ("漢字漢字漢字 abcdefg", 6 * 16, 6 * 16),
            ("WWWWWWWW iiiiiiiiii", 8 * 16, 8 * 16),
            ("Donaudampfschifffahrt ahoi", 12 * 8, 21 * 8),
            // A word goes on over a no-break space.
            ("10\u{a0}000\u{a0}km away", 9 * 8, 9 * 8),
            ("1\u{202f}000\u{2007}km\tis\nfar", 8 * 8, 8 * 8),
            // Every host breaks these scripts, written without spaces,
            (&"漢字".repeat(20), 12 * 16, 12 * 16),
            (&"สวัสดี".repeat(20), 12 * 8, 12 * 8),
            (&format!("{}abc", "漢字".repeat(20)), 12 * 16, 12 * 16),
            (&"မြန်မာ".repeat(20), 12 * 8, 12 * 8),
            // and Windows none of these.
            (&"ລາວ".repeat(20), 12 * 8, 60 * 8),
            (&"ខ្មែរ".repeat(20), 12 * 8, 100 * 8),
            (&"བོད".repeat(20), 12 * 8, 60 * 8),
            (&"ｶﾅ".repeat(20), 12 * 16, 40 * 16),
            (&"ＡＢ".repeat(20), 12 * 16, 40 * 16),
            (&"！￥".repeat(20), 12 * 16, 40 * 16),
        ] {
            assert_eq!(squeezed(text, &breaks), [broken; 2], "{text}, where words are broken");
            assert_eq!(squeezed(text, &whole), [unbroken; 2], "{text}, where they are not");
        }
        // And it costs no more for a text of many words.
        let calls = |words: usize| {
            let glyphs = Glyphs::default();
            squeezed(&"word ".repeat(words), &glyphs);
            glyphs.calls.get()
        };
        assert_eq!(calls(if cfg!(miri) { 20 } else { 500 }), calls(2));
    }

    // U51c review 7: a control was measured in the default font and drawn in
    // its own.
    #[test]
    fn a_control_is_measured_in_the_font_it_is_drawn_in() {
        let large = crate::Typography { size: 28, ..crate::Typography::default() };
        let font = crate::VisualStyle::new().typography(large);
        let plain = Node::checkbox("mark", "one two", false);
        let width = |mark: &Node| {
            let row = bare_row("row", vec![mark.clone()], Overflow::Scroll);
            // Narrower than either, as a control fills what there is.
            rects_in_glyphs(&row, 40, &Glyphs::default())[&NodeId::from_key("mark")].width
        };
        assert_eq!(width(&plain), 24 + 7 * 8);
        assert_eq!(width(&plain.with_style(font)), 24 + 2 * 7 * 8);
    }

    // A2: a control's text is as high as it is at the control's width.
    #[test]
    fn a_checkbox_narrower_than_its_label_is_higher() {
        let tree = Node::column_with_layout(
            "root",
            [
                Node::checkbox("agree", "I agree to every one of the terms", false),
                Node::label("next", "next"),
            ],
            LayoutStyle::new(),
            ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0),
        );
        let next = |width| rects_of(&tree, width, 400)[&NodeId::from_key("next")].y;
        assert_eq!(next(24 + 33 * 8), 32);
        assert_eq!(next(24 + 17 * 8), 64);
    }

    // A3 (U46): a list with a least height was that high in a parent lower
    // than it, and its end was past the parent's.
    #[test]
    fn what_scrolls_is_no_higher_than_what_its_parents_leave_it() {
        let least = Constraints::new().with_min_height(260);
        let style = VirtualListStyle::new(100, ItemExtent::Fixed(26));
        let layout = LayoutStyle::new().height(SizeMode::Fill).constraints(least);
        let list = Node::virtual_list_with_layout("inner", style, layout, []);
        let labels = (0..20).map(|index| Node::label(format!("label-{index}"), "text"));
        let scrolling = Node::column_with_layout(
            "inner",
            labels,
            LayoutStyle::new(),
            ColumnStyle::new().overflow(Overflow::Scroll),
        );
        let bare = ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0);
        for (inner, natural) in [(list, 260), (scrolling, 20 * 32 + 19 * 12 + 48)] {
            let page = |overflow| {
                let header = Node::label("header", "Header");
                let table = Node::column_with_layout(
                    "table",
                    [header, inner.clone()],
                    LayoutStyle::new(),
                    bare,
                );
                let footer = Node::button("footer", "Footer");
                let style = bare.overflow(overflow);
                Node::column_with_layout("root", [table, footer], LayoutStyle::new(), style)
            };
            let heights = |overflow| {
                let rects = rects_of(&page(overflow), 300, 200);
                let footer = rects[&NodeId::from_key("footer")];
                (rects[&NodeId::from_key("inner")].height, footer.y + footer.height)
            };
            assert_eq!(heights(Overflow::Clip), (200 - 64, 200));
            assert_eq!(heights(Overflow::Scroll), (natural, natural + 64), "the page scrolls");
            // Beside something, in a row.
            let row = bare_row("root", vec![inner.clone()], Overflow::Clip);
            assert_eq!(rects_of(&row, 300, 200)[&NodeId::from_key("inner")].height, 200);
        }
    }

    // U51c review 8: a row that scrolls sideways gave up its height, which it
    // does not scroll along; a grid that scrolls down gives way as a list does.
    #[test]
    fn only_what_scrolls_along_an_axis_gives_way_along_it() {
        let bare = ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0);
        let heights = |inner: Node| {
            let footer = Node::button("footer", "Footer");
            let page = Node::column_with_layout("root", [inner, footer], LayoutStyle::new(), bare);
            let rects = rects_of(&page, 300, 200);
            ["inner", "footer"].map(|key| rects[&NodeId::from_key(key)].height)
        };
        let labels = || (0..20).map(|index| Node::label(format!("label-{index}"), "text"));
        let scrolling = bare.overflow(Overflow::Scroll);
        let list = Node::column_with_layout("list", labels(), LayoutStyle::new(), scrolling);
        // The row holds a list that could be lower, and is not made so.
        assert_eq!(heights(bare_row("inner", vec![list.clone()], Overflow::Scroll)), [640, 32]);
        assert_eq!(heights(bare_row("inner", vec![list], Overflow::Clip)), [168, 32]);
        let grid = |overflow| {
            let tracks = crate::GridStyle::new([crate::Track::Fixed(80)]);
            let mut grid = Node::grid("inner", tracks, LayoutStyle::new(), labels());
            grid.with_container_fields(|_, _, _, of| *of = overflow);
            grid
        };
        assert_eq!(heights(grid(Overflow::Scroll)), [168, 32]);
        assert!(heights(grid(Overflow::Clip))[0] >= 640, "it cannot be scrolled to its end");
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
                    .constraints(Constraints::new().with_max_width(u32::MAX)),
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
