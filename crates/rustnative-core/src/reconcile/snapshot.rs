//! An immutable, indexed snapshot of one rendered [`crate::Node`] tree.
//!
//! [`TreeSnapshot`] is what [`super::diff::TreeDiff`] compares two of, and
//! what [`crate::layout::LayoutEngine`] and a platform backend read
//! structure from. It pre-computes a children index and a depth index at
//! construction time specifically so that later operations —
//! `children_of`, `ordered_nodes`, depth lookups during diffing — are O(1)/
//! O(children) instead of rescanning every node in the tree, which is what
//! the standards audit's P1.11 finding ("avoidable O(n²) work") flags.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::extents::{Axis, VirtualListStyle};
use crate::geometry::{ColumnStyle, ContentSize, LayoutDirection, LayoutStyle, Overflow, RowStyle};
use crate::graphics::DrawList;
use crate::identity::NodeId;
use crate::input::{InputInterest, Scalar};
use crate::node::NodeTransition;
use crate::node::{Children, Node, NodeKind, Tabs, TreeError};
use crate::semantics::AccessibilityInfo;
#[cfg(test)]
use crate::style::VisualStyle;
use crate::style::{ControlState, ResolvedStyle, StyleOverride, Theme};

/// A resolved, backend-facing view of one node.
///
/// Fields are public and read directly by every platform backend (this is
/// the primary contract `rustnative-windows`, and any future backend, reads
/// structure from). Unlike types such as [`crate::style::VisualStyle`],
/// encapsulating this behind accessor methods would not protect any
/// invariant — nothing outside `crate::reconcile` ever constructs or
/// mutates a `TreeNode` — it would only add call-site indirection for a
/// type whose whole purpose is to be read, so this crate makes a deliberate
/// exception to the "prefer private fields" default here (see the
/// standards audit's P1.21, "a good boundary... not... one file per
/// concern").
#[derive(Clone, PartialEq, Eq)]
pub struct TreeNode {
    /// The node's identity.
    pub id: NodeId,
    /// The node's kind.
    pub kind: NodeKind,
    /// The node's parent, or `None` for the tree's root.
    pub parent: Option<NodeId>,
    /// The node's index among its siblings, in declarative order.
    pub index: usize,
    /// The node's text content, for `Label`/`Button`/`TextInput` nodes;
    /// `None` for containers. A [`Self::masked`] field's is the secret
    /// itself, for the native field that holds it and nothing else: what
    /// draws, measures or describes the node reads [`Self::shown_text`].
    pub text: Option<String>,
    /// Whether [`Self::text`] is a secret (see [`crate::Node::masked`]).
    pub masked: bool,
    /// The node's layout style.
    pub layout: LayoutStyle,
    /// The node's column style, if it is a `Column`.
    pub column_style: Option<ColumnStyle>,
    /// The node's row style, if it is a `Row`.
    pub row_style: Option<RowStyle>,
    /// The node's accessibility metadata.
    pub accessibility: AccessibilityInfo,
    /// The unresolved visual override, exactly as the application authored
    /// it. Kept alongside the theme-resolved `visual_style` below so a
    /// platform backend can re-resolve a single node's style against a
    /// live-only interaction state (hover/press/focus) without losing the
    /// application's own customization.
    ///
    /// The two are distinct *types*, not two fields of the same type, so
    /// that reaching for the wrong one is a compile error rather than a
    /// control painted with every themed property missing — see
    /// [`crate::style::StyleOverride`] and the standards audit's P2.28
    /// finding.
    pub style_override: StyleOverride,
    /// The fully theme-resolved style: [`Self::style_override`] merged onto
    /// the active [`Theme`]'s default for this node's kind, in this node's
    /// `Normal`/`Disabled` state (see
    /// [`TreeSnapshot::from_node_with_theme`]). A backend applies *this*
    /// field for an ordinary render; it re-derives a fresh value from
    /// `style_override` only when synchronizing a transient interaction
    /// state (hover/press/focus) that a declarative rerender never observes.
    pub visual_style: ResolvedStyle,
    /// Whether the node is disabled, by its own flag or by a container it is
    /// in: a person cannot use it either way, so every host shows it so.
    pub disabled: bool,
    /// Which advanced input the node wants delivered (see
    /// [`crate::InputInterest`]).
    pub input: InputInterest,
    /// The node's opacity, `0.0` to `1.0`.
    pub opacity: Scalar,
    /// How this node's properties move when they change (see
    /// [`crate::animation`]).
    pub transitions: Vec<NodeTransition>,
    /// Which item of its virtual list this node realizes, if it is inside
    /// one (see [`crate::Node::with_item_index`]).
    pub item_index: Option<usize>,
    /// This node's virtual-list declaration, if it is one (see
    /// [`crate::Node::virtual_list`]).
    pub virtualization: Option<VirtualListStyle>,
    /// What this node draws, if it is a canvas (see
    /// [`crate::Node::canvas`]). Shared with the node tree, not copied.
    pub draw_list: Option<DrawList>,
    /// This node's tabs, if it is a tab bar (see [`crate::Node::tab_bar`]).
    pub tabs: Option<Tabs>,
    /// This node's control, if it is one (see [`crate::Node::control`]).
    pub control: Option<crate::control::Control>,
    /// This node's grid tracks, if it is a grid (see [`crate::Node::grid`]).
    pub grid: Option<crate::geometry::GridStyle>,
    /// Whether this node is hidden (see [`crate::Node::hidden`]). Only the
    /// node's own flag: a node inside a hidden container is hidden too,
    /// which [`TreeSnapshot::is_effectively_hidden`] answers.
    pub hidden: bool,
    /// The pointer cursor declared for this node (see
    /// [`crate::Node::with_cursor`]); a backend shows the nearest declared
    /// cursor walking up from the node under the pointer.
    pub cursor: Option<crate::input::Cursor>,
    /// This node's shared identity (see [`crate::Node::with_shared_id`]).
    pub shared_id: Option<NodeId>,
    /// The factory kind of a foreign object this node adopts (see
    /// [`crate::Node::foreign`]).
    pub foreign: Option<String>,
}

/// Every field, but a masked one's text: a node printed by a failed
/// assertion or a log line does not hold a password (L6-F28).
impl std::fmt::Debug for TreeNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            id,
            kind,
            parent,
            index,
            text,
            masked,
            layout,
            column_style,
            row_style,
            accessibility,
            style_override,
            visual_style,
            disabled,
            input,
            opacity,
            transitions,
            item_index,
            virtualization,
            draw_list,
            tabs,
            control,
            grid,
            hidden,
            cursor,
            shared_id,
            foreign,
        } = self;
        f.debug_struct("TreeNode")
            .field("id", id)
            .field("kind", kind)
            .field("parent", parent)
            .field("index", index)
            .field("text", &crate::node::unless_masked(*masked, text))
            .field("masked", masked)
            .field("layout", layout)
            .field("column_style", column_style)
            .field("row_style", row_style)
            .field("accessibility", accessibility)
            .field("style_override", style_override)
            .field("visual_style", visual_style)
            .field("disabled", disabled)
            .field("input", input)
            .field("opacity", opacity)
            .field("transitions", transitions)
            .field("item_index", item_index)
            .field("virtualization", virtualization)
            .field("draw_list", draw_list)
            .field("tabs", tabs)
            .field("control", control)
            .field("grid", grid)
            .field("hidden", hidden)
            .field("cursor", cursor)
            .field("shared_id", shared_id)
            .field("foreign", foreign)
            .finish()
    }
}

impl TreeNode {
    /// The mark a masked field shows for each character.
    pub const MASK: char = '\u{2022}';

    /// `text` as a masked field shows it: one [`Self::MASK`] for each
    /// character.
    #[must_use]
    pub fn marks(text: &str) -> String {
        text.chars().map(|_| Self::MASK).collect()
    }

    /// The node's text as it may be shown: a masked field's as marks.
    #[must_use]
    pub fn shown_text(&self) -> Option<Cow<'_, str>> {
        let text = self.text.as_deref()?;
        Some(if self.masked { Cow::Owned(Self::marks(text)) } else { Cow::Borrowed(text) })
    }

    /// The node's text as it may be told to assistive technology or a
    /// developer's tool: none for a masked field, whose length is nobody's
    /// business either.
    #[must_use]
    pub fn told_text(&self) -> Option<&str> {
        if self.masked { None } else { self.text.as_deref() }
    }

    /// What it does with content past its edge; `None` for a node that is
    /// not a container.
    #[must_use]
    pub fn overflow(&self) -> Option<Overflow> {
        self.column_style
            .map(|style| style.overflow)
            .or_else(|| self.row_style.map(|style| style.overflow))
    }

    /// Whether it is a column whose content is reached by scrolling down: a
    /// vertical virtual list, or [`Overflow::Scroll`](crate::Overflow). What
    /// layout reserves [`scroll_gutter`](crate::IntrinsicMeasurer::scroll_gutter)
    /// in, and where a host that draws its own scroll bar draws it.
    #[must_use]
    pub fn scrolls_down(&self) -> bool {
        self.kind == NodeKind::Column
            && self.virtualization.map_or_else(
                || self.column_style.is_some_and(|style| style.overflow == Overflow::Scroll),
                |list| list.axis == Axis::Vertical,
            )
    }

    /// Whether layout keeps the width of a scroll bar clear at its end
    /// edge, when its content reaches `range` past it: a column that
    /// [scrolls down](Self::scrolls_down) always, so it does not reflow as
    /// it grows; a row with [`Overflow::Scroll`](crate::Overflow), which
    /// scrolls sideways first, only while its content is higher than it.
    #[must_use]
    pub fn keeps_scroll_gutter(&self, range: ContentSize) -> bool {
        self.scrolls_down()
            || (range.height > 0
                && self.kind == NodeKind::Row
                && self.virtualization.is_none()
                && self.row_style.is_some_and(|style| style.overflow == Overflow::Scroll))
    }

    /// `disabled` is whether the node's parent is (see [`Self::disabled`]).
    pub(super) fn from_node(
        node: &Node,
        parent: Option<NodeId>,
        index: usize,
        disabled: bool,
    ) -> Self {
        let text = match node {
            Node::Label(label) => Some(label.text().to_owned()),
            Node::Button(button) => Some(button.text().to_owned()),
            Node::TextInput(input) => Some(input.value().to_owned()),
            // A tab strip measures like the text of its labels side by side.
            Node::TabBar(bar) => Some(bar.tabs().labels().join("     ")),
            Node::Control(control) => control.control().text(),
            Node::Column(_) | Node::Row(_) | Node::Canvas(_) | Node::Surface(_) => None,
        };

        Self {
            id: node.id(),
            kind: node.kind(),
            parent,
            index,
            text,
            masked: node.is_masked(),
            layout: node.layout(),
            column_style: node.column_style(),
            row_style: node.row_style(),
            accessibility: node.accessibility().clone(),
            style_override: StyleOverride::new(node.visual_style().clone())
                .with_states(node.state_styles().clone()),
            // Left at its resting default until `from_node_with_theme`
            // resolves it; `from_node` deliberately produces a snapshot with
            // no theme applied (see its own doc comment).
            visual_style: ResolvedStyle::default(),
            disabled: disabled || node.is_disabled(),
            input: node.input(),
            opacity: Scalar::new(node.opacity()),
            transitions: node.transitions().to_vec(),
            item_index: node.item_index(),
            foreign: node.foreign_kind().map(str::to_owned),
            virtualization: node.virtualization(),
            draw_list: node.draw_list().cloned(),
            tabs: node.tabs().cloned(),
            control: node.control_state().cloned(),
            grid: node.grid_style().cloned(),
            hidden: node.is_hidden(),
            cursor: node.cursor(),
            shared_id: node.shared_id(),
        }
    }

    /// Resolves this node's style against `theme`, in its `Normal` (or
    /// `Disabled`) state — from `style_override`, never from
    /// `visual_style`. An earlier revision read the latter, harmless only
    /// because both once held the same value; splitting the two phases into
    /// distinct types (P2.28) turned that latent confusion into a compile
    /// error.
    pub(super) fn resolve_style(&mut self, theme: &Theme) {
        let state = if self.disabled { ControlState::Disabled } else { ControlState::Normal };
        self.visual_style = theme.resolve(self.kind, state, &self.style_override);
    }
}

/// Makes an item of a virtual list of `count` items announce its true
/// place in the whole list ("row 5,012 of 100,000"), not among the dozen
/// realized siblings — unless the item already said where it is.
pub(super) fn place_in_list(node: &mut TreeNode, count: usize) {
    if node.accessibility.position().is_some() {
        return;
    }
    let saturate = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    let index = node.item_index.unwrap_or(node.index);
    node.accessibility = node
        .accessibility
        .clone()
        .position_in_set(saturate(index.saturating_add(1)), saturate(count));
}

/// An immutable, indexed snapshot of one rendered [`Node`] tree.
///
/// # Example
///
/// ```
/// use rustnative_core::{Node, NodeId, TreeDiff, TreeOp, TreeSnapshot};
///
/// let before = TreeSnapshot::from_node(&Node::column(
///     "root",
///     [Node::label("a", "first"), Node::label("b", "second")],
/// ))?;
/// let after = TreeSnapshot::from_node(&Node::column(
///     "root",
///     [Node::label("a", "changed"), Node::label("c", "new")],
/// ))?;
///
/// // Structure is indexed at construction, so this is a lookup, not a scan.
/// assert_eq!(before.children_of(NodeId::from_key("root")).count(), 2);
///
/// // A diff says exactly what a backend must do, in a dependency-safe
/// // order: removals deepest-first, then insertions shallowest-first.
/// let diff = TreeDiff::between(&before, &after);
/// assert!(diff.operations().iter().any(|op| {
///     matches!(op, TreeOp::Remove(node) if node.id == NodeId::from_key("b"))
/// }));
/// assert!(diff.operations().iter().any(|op| {
///     matches!(op, TreeOp::Insert(node) if node.id == NodeId::from_key("c"))
/// }));
/// // A text change moves geometry, so layout must run again.
/// assert!(diff.invalidates_layout());
///
/// // The tree before, in markup:
/// let markup = rustnative_core::rsx! {
///     <Column key="root">
///         <Label key="a" text="first" />
///         <Label key="b" text="second" />
///     </Column>
/// };
/// assert_eq!(TreeSnapshot::from_node(&markup)?, before);
/// # Ok::<(), rustnative_core::TreeError>(())
/// ```
#[derive(Debug, Clone, Default)]
pub struct TreeSnapshot {
    pub(super) nodes: HashMap<NodeId, TreeNode>,
    pub(super) children: HashMap<Option<NodeId>, Vec<NodeId>>,
    pub(super) depths: HashMap<NodeId, usize>,
    /// Each container's child list as this snapshot last saw it: what
    /// [`Self::update`] compares the next tree's lists with, by address, to
    /// skip what did not change (see `incremental`). Held, so no part of it
    /// can be freed and its address reused for another list meanwhile.
    pub(super) sources: HashMap<NodeId, Children>,
    /// The theme styles were resolved against, if any; an update with
    /// another one starts over.
    pub(super) theme: Option<Theme>,
    /// Whether a host mapped this snapshot's lengths (see
    /// [`Self::map_lengths`]); an update of a mapped snapshot starts over.
    pub(super) mapped: bool,
    /// The key of the length mapping `Self::update_mapped` applied, if it
    /// mapped this snapshot; an update under another key starts over.
    pub(super) mapping: Option<u64>,
    /// Which state of which snapshot this is: new on every build, update,
    /// and mapping, so a diff can say which two states it leads between
    /// and a layout cache can refuse a diff that does not follow it.
    pub(super) generation: u64,
    /// How many nodes carry each shared identity, so matched geometry can
    /// tell a unique one without visiting the tree.
    pub(super) shared: HashMap<NodeId, usize>,
}

/// A fresh snapshot generation.
pub(super) fn next_generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Two snapshots are equal when they hold the same resolved nodes in the
/// same structure; what each remembers for updating is not compared.
impl PartialEq for TreeSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.nodes == other.nodes && self.children == other.children && self.depths == other.depths
    }
}

impl Eq for TreeSnapshot {}

impl TreeSnapshot {
    /// Builds an immutable snapshot of `root` for the layout/hit-testing
    /// passes to read from.
    ///
    /// # Errors
    ///
    /// Returns `TreeError::DuplicateNodeId` if two nodes in `root` share the
    /// same `NodeId` — every node key must be unique within a single view —
    /// and `TreeError::TooDeep` if `root` nests deeper than
    /// [`Node::MAX_DEPTH`], which every pass after this one would recurse
    /// through.
    pub fn from_node(root: &Node) -> Result<Self, TreeError> {
        if root.depth() > Node::MAX_DEPTH {
            return Err(TreeError::TooDeep { limit: Node::MAX_DEPTH });
        }
        root.validate_unique_ids()?;

        let mut nodes = HashMap::new();
        let mut children: HashMap<Option<NodeId>, Vec<NodeId>> = HashMap::new();
        let mut depths = HashMap::new();
        let mut sources = HashMap::new();
        let mut shared: HashMap<NodeId, usize> = HashMap::new();
        root.visit(&mut |node, parent, index| {
            let id = node.id();
            let depth = parent
                .and_then(|parent| depths.get(&parent).copied())
                .map_or(0usize, |parent_depth: usize| parent_depth.saturating_add(1));
            // Parents come first.
            let disabled = parent
                .and_then(|parent| nodes.get(&parent))
                .is_some_and(|parent: &TreeNode| parent.disabled);
            nodes.insert(id, TreeNode::from_node(node, parent, index, disabled));
            children.entry(parent).or_default().push(id);
            depths.insert(id, depth);
            if let Some(identity) = node.shared_id() {
                *shared.entry(identity).or_default() += 1;
            }
            if let Some(list) = node.child_list() {
                sources.insert(id, list.clone());
                // A container without children still has a (empty) list.
                children.entry(Some(id)).or_default();
            }
        });

        // A virtual list's items announce their true place in the whole
        // list ("row 5,012 of 100,000"), not among the dozen realized
        // siblings — unless an item already said where it is.
        let lists = nodes
            .values()
            .filter_map(|node| node.virtualization.map(|style| (node.id, style.item_count)))
            .collect::<HashMap<_, _>>();
        if !lists.is_empty() {
            for node in nodes.values_mut() {
                if let Some(count) = node.parent.and_then(|parent| lists.get(&parent)) {
                    place_in_list(node, *count);
                }
            }
        }

        Ok(Self {
            nodes,
            children,
            depths,
            sources,
            theme: None,
            mapped: false,
            mapping: None,
            generation: next_generation(),
            shared,
        })
    }

    /// Builds a snapshot whose `visual_style` on every node is fully resolved
    /// against `theme`: the theme's per-kind default merged with that node's
    /// own override, in the node's `Normal` (or `Disabled`, when the node is
    /// marked disabled) state. A platform backend can apply the resulting
    /// colors and typography directly without needing to know about `Theme`
    /// merge order itself, mirroring how layout geometry is already fully
    /// resolved in the core before a backend applies it.
    ///
    /// Interactive states that only the backend can observe live — hover,
    /// press, and focus — remain the backend's responsibility: it already
    /// tracks focus for Tab traversal and can re-resolve a single focused
    /// node's style against the same theme when focus changes.
    ///
    /// # Errors
    ///
    /// Returns `TreeError::DuplicateNodeId` under the same condition as
    /// [`Self::from_node`].
    pub fn from_node_with_theme(root: &Node, theme: &Theme) -> Result<Self, TreeError> {
        let mut snapshot = Self::from_node(root)?;
        for node in snapshot.nodes.values_mut() {
            node.resolve_style(theme);
        }
        snapshot.theme = Some(theme.clone());
        Ok(snapshot)
    }

    /// Passes every layout length in the snapshot through `horizontal` or
    /// `vertical`, by the axis it lies on: fixed widths and heights,
    /// margins, size constraints, container padding and gaps, grid tracks
    /// and gaps, and a leaf's own padding.
    ///
    /// This is the conversion a host whose space is a grid applies at its
    /// boundary (`PLAN.md` 2.11 and Milestone 38): rounding each declared
    /// length to whole units *before* layout keeps a 12-pixel gap one row
    /// everywhere, instead of positions that alternate between rounding up
    /// and down after it. The geometry model is unchanged — lengths stay in
    /// logical pixels, each now a whole number of units. A grid's single
    /// gap serves both axes and is passed through `vertical`.
    ///
    /// ```
    /// use rustnative_core::{ColumnStyle, EdgeInsets, LayoutStyle, Node, TreeSnapshot};
    ///
    /// // single-syntax: the example is about a snapshot's lengths, not about writing a tree.
    /// let view = Node::column_with_layout("root", [], LayoutStyle::new(), ColumnStyle::new().gap(12));
    /// let mut snapshot = TreeSnapshot::from_node(&view).unwrap();
    /// snapshot.map_lengths(|x| x, |y| (y + 8) / 16 * 16);
    /// let root = snapshot.ordered_nodes()[0];
    /// assert_eq!(root.column_style.unwrap().gap, 16);
    /// assert_eq!(root.column_style.unwrap().padding, EdgeInsets { top: 32, end: 24, bottom: 32, start: 24 });
    /// ```
    pub fn map_lengths(&mut self, horizontal: impl Fn(i32) -> i32, vertical: impl Fn(i32) -> i32) {
        // Lengths a host mapped are not what the next tree states, so a
        // plain update of this snapshot starts over (see `Self::update`;
        // `Self::update_mapped` maps as it goes instead).
        self.mapped = true;
        self.mapping = None;
        self.generation = next_generation();
        for node in self.nodes.values_mut() {
            map_node(node, &horizontal, &vertical);
        }
    }
    /// Returns node `id`'s resolved data, if it exists in this snapshot.
    #[must_use]
    pub fn get(&self, id: NodeId) -> Option<&TreeNode> {
        crate::perf::visit(1);
        self.nodes.get(&id)
    }

    /// `id`'s effective layout direction in a window that has `base`: its own,
    /// or the nearest ancestor's that has one. Public as
    /// [`LayoutResult::direction_of`](crate::LayoutResult::direction_of).
    pub(crate) fn direction_of(&self, base: LayoutDirection, id: NodeId) -> LayoutDirection {
        let mut current = self.get(id);
        while let Some(node) = current {
            if let Some(own) = node.layout.direction {
                return own;
            }
            current = node.parent.and_then(|parent| self.get(parent));
        }
        base
    }

    /// Whether `id` is hidden, by its own flag or by any ancestor's.
    #[must_use]
    pub fn is_effectively_hidden(&self, id: NodeId) -> bool {
        let mut current = self.nodes.get(&id);
        while let Some(node) = current {
            if node.hidden {
                return true;
            }
            current = node.parent.and_then(|parent| self.nodes.get(&parent));
        }
        false
    }

    /// How many nodes carry the shared identity `identity`.
    pub(crate) fn shared_count(&self, identity: NodeId) -> usize {
        self.shared.get(&identity).copied().unwrap_or(0)
    }

    /// Adds `change` to the count of `identity`, if there is one.
    pub(super) fn count_shared(&mut self, identity: Option<NodeId>, change: isize) {
        let Some(identity) = identity else { return };
        let count = self.shared.entry(identity).or_default();
        *count = count.saturating_add_signed(change);
        if *count == 0 {
            self.shared.remove(&identity);
        }
    }

    /// This snapshot's state (see the field).
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// The root node, if the snapshot has one.
    #[must_use]
    pub fn root(&self) -> Option<&TreeNode> {
        self.children.get(&None).and_then(|roots| roots.first()).and_then(|id| self.nodes.get(id))
    }

    /// How many nodes this snapshot holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether this snapshot holds no node.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns whether `id` names a node in this snapshot.
    #[must_use]
    pub fn contains(&self, id: NodeId) -> bool {
        self.nodes.contains_key(&id)
    }

    /// Iterates every node in this snapshot, in unspecified order (see
    /// [`Self::ordered_nodes`] for declarative preorder).
    pub fn nodes(&self) -> impl Iterator<Item = &TreeNode> {
        self.nodes.values().inspect(|_| crate::perf::visit(1))
    }

    /// Returns a node's children in declarative sibling order without
    /// rescanning the complete snapshot (backed by the children index built
    /// in [`Self::from_node`]).
    pub fn children_of(&self, parent: NodeId) -> impl Iterator<Item = &TreeNode> {
        self.children
            .get(&Some(parent))
            .into_iter()
            .flatten()
            .filter_map(|id| self.nodes.get(id))
            .inspect(|_| crate::perf::visit(1))
    }

    /// The ids of `parent`'s children, in order, without reading the
    /// nodes: for a host comparing a list with its own a slice at a time.
    #[must_use]
    pub fn child_ids(&self, parent: NodeId) -> &[NodeId] {
        self.children.get(&Some(parent)).map_or(&[], Vec::as_slice)
    }

    /// Returns nodes in declarative preorder, preserving sibling indices.
    #[must_use]
    pub fn ordered_nodes(&self) -> Vec<&TreeNode> {
        let mut ordered = Vec::with_capacity(self.nodes.len());
        if let Some(root) = self.children.get(&None).and_then(|roots| roots.first()).copied() {
            collect_ordered_nodes(self, root, &mut ordered);
        }
        crate::perf::visit(ordered.len());
        ordered
    }

    /// O(1) depth lookup backed by the index built in [`Self::from_node`],
    /// rather than walking the parent chain on every call.
    pub(crate) fn depth(&self, id: NodeId) -> usize {
        self.depths.get(&id).copied().unwrap_or(0)
    }
}

/// [`TreeSnapshot::map_lengths`] for one node.
pub(super) fn map_node(
    node: &mut TreeNode,
    horizontal: &dyn Fn(i32) -> i32,
    vertical: &dyn Fn(i32) -> i32,
) {
    use crate::geometry::{Constraints, EdgeInsets, Margin, SizeMode, Track};
    // A mapping that sends a length below zero leaves nothing of it, but for
    // a margin.
    let bound = |value: i32, axis: &dyn Fn(i32) -> i32| u32::try_from(axis(value)).unwrap_or(0);
    let length = |value: u32, axis: &dyn Fn(i32) -> i32| bound(SizeMode::px(value), axis);
    let insets = |insets: EdgeInsets| EdgeInsets {
        top: length(insets.top, vertical),
        end: length(insets.end, horizontal),
        bottom: length(insets.bottom, vertical),
        start: length(insets.start, horizontal),
    };
    let size = |mode: SizeMode, axis: &dyn Fn(i32) -> i32| match mode {
        SizeMode::Fixed(value) => SizeMode::Fixed(length(value, axis)),
        other => other,
    };
    let layout = &mut node.layout;
    layout.width = size(layout.width, horizontal);
    layout.height = size(layout.height, vertical);
    let Margin { top, end, bottom, start } = layout.margin;
    layout.margin =
        Margin::logical(vertical(top), horizontal(end), vertical(bottom), horizontal(start));
    let old = layout.constraints;
    let mut constraints = Constraints::new()
        .with_min_width(bound(old.min_width(), horizontal))
        .with_min_height(bound(old.min_height(), vertical));
    if let Some(max) = old.max_width() {
        constraints = constraints.with_max_width(bound(max, horizontal));
    }
    if let Some(max) = old.max_height() {
        constraints = constraints.with_max_height(bound(max, vertical));
    }
    layout.constraints = constraints;
    if let Some(style) = &mut node.column_style {
        style.padding = insets(style.padding);
        style.gap = length(style.gap, vertical);
    }
    if let Some(style) = &mut node.row_style {
        style.padding = insets(style.padding);
        style.gap = length(style.gap, horizontal);
    }
    if let Some(grid) = &mut node.grid {
        grid.padding = insets(grid.padding);
        grid.gap = length(grid.gap, vertical);
        for track in &mut grid.columns {
            if let Track::Fixed(value) = track {
                *value = length(*value, horizontal);
            }
        }
        for track in &mut grid.rows {
            if let Track::Fixed(value) = track {
                *value = length(*value, vertical);
            }
        }
    }
    if let Some(padding) = node.visual_style.properties().padding_override() {
        let style = node.visual_style.properties().clone().padding(insets(padding));
        node.visual_style = ResolvedStyle::new(style, node.visual_style.state());
    }
}
fn collect_ordered_nodes<'a>(
    snapshot: &'a TreeSnapshot,
    id: NodeId,
    output: &mut Vec<&'a TreeNode>,
) {
    let Some(node) = snapshot.get(id) else {
        return;
    };
    output.push(node);
    for child in snapshot.children_of(id) {
        collect_ordered_nodes(snapshot, child.id, output);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // L3-F46: a disabled container's children were refused input (L3-F12)
    // but shown, focusable and announced as if they took it.
    #[test]
    fn what_is_inside_a_disabled_container_is_disabled() {
        let form = |disabled| {
            let row = Node::row("row", [Node::button("go", "Go")]);
            Node::column(
                "root",
                [Node::column("form", [row]).disabled(disabled), Node::label("l", "x")],
            )
        };
        // The same subtree under a flag that changed: its child list is the
        // one seen, which an update otherwise skips.
        let on = form(false);
        let mut off = on.clone();
        let form_node = off.child_node_mut(0).unwrap();
        *form_node = form_node.clone().disabled(true);
        let disabled = |snapshot: &TreeSnapshot, key: &str| {
            snapshot.get(NodeId::from_key(key)).unwrap().disabled
        };
        let mut snapshot = TreeSnapshot::from_node(&on).unwrap();
        let mut accessible = crate::AccessibilityTree::from_snapshot(&snapshot);
        for (tree, expected) in [(&off, true), (&on, false)] {
            let diff = snapshot.update(tree, None).unwrap();
            accessible.update(&snapshot, &diff);
            assert_eq!(snapshot, TreeSnapshot::from_node(tree).unwrap());
            for key in ["form", "row", "go"] {
                assert_eq!(disabled(&snapshot, key), expected, "{key}");
            }
            assert!(!disabled(&snapshot, "l"), "not inside it");
            assert_eq!(accessible.node(NodeId::from_key("go")).unwrap().disabled, expected);
            assert_eq!(accessible, crate::AccessibilityTree::from_snapshot(&snapshot));
        }
        assert_eq!(
            TreeSnapshot::from_node(&form(true)).unwrap(),
            TreeSnapshot::from_node(&off).unwrap()
        );
    }

    // A50: a mapping that takes more off a length than there is.
    #[test]
    fn a_length_mapped_below_zero_is_nothing_but_for_a_margin() {
        use crate::geometry::{Constraints, EdgeInsets, Margin};
        let padding = EdgeInsets::logical(4, 12, 4, 12);
        let leaf = crate::style::VisualStyle::new().padding(padding);
        let view = Node::column_with_layout(
            "root",
            [Node::label("leaf", "x").with_style(leaf)],
            LayoutStyle::new().margin(padding).constraints(Constraints::new().with_min_height(4)),
            ColumnStyle::new().gap(4).padding(padding),
        );
        // With a theme, which is what a leaf's padding is resolved with.
        let mut snapshot = TreeSnapshot::from_node_with_theme(&view, &Theme::default()).unwrap();
        snapshot.map_lengths(|x| x - 10, |y| y - 10);
        let mapped = EdgeInsets::logical(0, 2, 0, 2);
        let root = snapshot.ordered_nodes()[0];
        assert_eq!(root.column_style.unwrap().padding, mapped);
        assert_eq!(root.column_style.unwrap().gap, 0);
        assert_eq!(root.layout.margin, Margin::logical(-6, 2, -6, 2));
        assert_eq!(root.layout.constraints.min_height(), 0);
        let leaf = snapshot.get(NodeId::from_key("leaf")).unwrap();
        assert_eq!(leaf.visual_style.properties().padding_override(), Some(mapped));
    }

    #[test]
    fn disabled_flag_round_trips_into_tree_snapshot() {
        let node = Node::label("a", "hello").disabled(true);
        let snapshot = TreeSnapshot::from_node(&node).unwrap();
        assert!(snapshot.get(NodeId::from_key("a")).unwrap().disabled);
    }

    #[test]
    fn a_virtual_list_item_announces_its_place_in_the_whole_list() {
        let list = Node::virtual_list(
            "list",
            crate::VirtualListStyle::new(100_000, crate::ItemExtent::Fixed(20)),
            [
                Node::label("row-5011", "row").with_item_index(5011),
                Node::label("row-5012", "row").with_item_index(5012).with_accessibility(
                    AccessibilityInfo::new(crate::AccessibilityRole::Label).position_in_set(1, 1),
                ),
            ],
        );
        let snapshot = TreeSnapshot::from_node(&list).unwrap();
        let position =
            |key: &str| snapshot.get(NodeId::from_key(key)).unwrap().accessibility.position();
        assert_eq!(position("row-5011"), Some((5012, 100_000)), "1-based, out of the whole list");
        assert_eq!(position("row-5012"), Some((1, 1)), "an explicit position is not overridden");
    }

    #[test]
    fn from_node_with_theme_resolves_normal_and_disabled_states() {
        // Use a theme with an explicit `disabled` override for buttons so
        // this test actually proves state selection, rather than merely
        // confirming that resolution doesn't panic: `Theme::default()`'s
        // button style defines no `disabled` override at all, so a
        // disabled button would legitimately resolve to the same style as
        // an enabled one there.
        let base = Theme::default();
        let button_style = crate::style::ComponentStyle {
            normal: base.button().normal.clone(),
            disabled: Some(VisualStyle::new().foreground(crate::style::Color::rgb(9, 9, 9))),
            ..Default::default()
        };
        let theme = base.with_button(button_style);

        let node = Node::column(
            "root",
            [Node::button("go", "Go"), Node::button("stop", "Stop").disabled(true)],
        );
        let snapshot = TreeSnapshot::from_node_with_theme(&node, &theme).unwrap();
        let go = snapshot.get(NodeId::from_key("go")).unwrap();
        let stop = snapshot.get(NodeId::from_key("stop")).unwrap();
        assert_eq!(
            go.visual_style.properties().foreground_override(),
            theme.button().normal.foreground_override()
        );
        assert_eq!(
            stop.visual_style.properties().foreground_override(),
            Some(crate::style::Color::rgb(9, 9, 9))
        );
        assert_ne!(
            stop.visual_style.properties().foreground_override(),
            go.visual_style.properties().foreground_override()
        );
        // The resolved style also records *which* state it was resolved
        // for, which is what lets a backend tell an ordinary render apart
        // from a transient interaction repaint.
        assert_eq!(go.visual_style.state(), ControlState::Normal);
        assert_eq!(stop.visual_style.state(), ControlState::Disabled);
    }

    #[test]
    fn themed_snapshot_retains_node_override_for_live_platform_states() {
        let theme = Theme::default();
        let override_style = VisualStyle::new().foreground(crate::style::Color::rgb(9, 9, 9));
        let node = Node::button("go", "Go").with_style(override_style.clone());
        let snapshot = TreeSnapshot::from_node_with_theme(&node, &theme).unwrap();
        let go = snapshot.get(NodeId::from_key("go")).unwrap();
        assert_eq!(go.style_override.properties(), &override_style);
    }

    #[test]
    fn an_unthemed_snapshot_leaves_the_resolved_style_at_its_resting_default() {
        // `from_node` performs no theme resolution, so its `visual_style`
        // must be an honest "not resolved yet" rather than a copy of the
        // application's override masquerading as a resolved value — which
        // is what it used to be, and what let `from_node_with_theme` read
        // the wrong field for a while without anyone noticing (P2.28).
        let override_style = VisualStyle::new().foreground(crate::style::Color::rgb(9, 9, 9));
        let node = Node::button("go", "Go").with_style(override_style.clone());
        let snapshot = TreeSnapshot::from_node(&node).unwrap();
        let go = snapshot.get(NodeId::from_key("go")).unwrap();
        assert_eq!(go.style_override.properties(), &override_style);
        assert_eq!(go.visual_style, ResolvedStyle::default());
    }

    #[test]
    fn children_of_and_ordered_nodes_use_the_precomputed_index() {
        let node = Node::column("root", [Node::label("a", "a"), Node::label("b", "b")]);
        let snapshot = TreeSnapshot::from_node(&node).unwrap();
        let children: Vec<_> =
            snapshot.children_of(NodeId::from_key("root")).map(|n| n.id).collect();
        assert_eq!(children, vec![NodeId::from_key("a"), NodeId::from_key("b")]);
        assert_eq!(snapshot.ordered_nodes().len(), 3);
    }
}
