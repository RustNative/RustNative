//! The realized model of one window: what the terminal backend "created"
//! for each node (`PLAN.md` §8, "native host objects with stable identity
//! and reuse").
//!
//! A terminal has no host objects, so a node's host object is its entry
//! here — keyed by its [`NodeId`], updated in place while its identity
//! survives a render and destroyed when it does not, exactly as a native
//! backend applies a [`TreeDiff`](rustnative_core::TreeDiff). Each entry carries what a native control
//! would keep for itself: the text a person typed (until a render supplies
//! a different value), the caret and selection, a list's cursor, whether a
//! select is open, and a container's scroll position.

use std::collections::{BTreeMap, HashMap, HashSet};

use rustnative_core::virtualization::{index_of, item_at};
use rustnative_core::{
    AccessibilityInfo, AccessibilityTree, ContentSize, Control, DrawList, EdgeInsets, Event,
    FocusPlace, InputInterest, KeyCode, KeyModifiers, LayoutCache, LayoutDirection, LayoutEngine,
    Node, NodeId, NodeKind, Overflow, Point, Rect, ScrollOffset, ScrollPort, Size, StyleOverride,
    Tabs, Theme, TreeError, TreeNode, TreeOp, TreeSnapshot, VirtualListStyle, VirtualLists,
    VirtualRange, content_clip, scroll_into_view,
};
use rustnative_drawlist::{GridMapping, GridRect};

use crate::edit::Edit;
use crate::measure::TuiMeasurer;

/// One realized node.
#[derive(Debug, Clone, PartialEq)]
pub struct RealizedNode {
    /// Its identity.
    pub id: NodeId,
    /// The key its author wrote.
    pub key: Option<String>,
    /// Its kind.
    pub kind: NodeKind,
    /// Its parent (`None` for the root).
    pub parent: Option<NodeId>,
    /// Its children, in order.
    pub children: Vec<NodeId>,
    /// The text it shows; for a text field or multi-line text, what the
    /// person typed, and for a [`Self::masked`] one, its marks: the secret
    /// itself is only in [`TuiModel::value`].
    pub text: Option<String>,
    /// Whether it is a secret's text field (`Node::masked`).
    pub masked: bool,
    /// Its rectangle in its parent's coordinates, in logical pixels.
    pub rect: Rect,
    /// Its rectangle in window coordinates after every ancestor's scroll.
    pub window_rect: Rect,
    /// The part of `window_rect` visible through every clipping ancestor.
    pub visible_rect: Rect,
    /// Where it shows its content, in window coordinates: `window_rect`
    /// without the column its scroll bar takes.
    pub viewport: Rect,
    /// What its children are clipped to, in window coordinates: the visible
    /// part of `viewport`, or, when its overflow is visible, only what its
    /// own ancestors clip it to.
    pub clip: Rect,
    /// `window_rect` in cells.
    pub cells: GridRect,
    /// `visible_rect` in cells: where it may draw.
    pub visible_cells: GridRect,
    /// Its accessibility metadata.
    pub accessibility: AccessibilityInfo,
    /// Its accessible name.
    pub name: Option<String>,
    /// Whether it is disabled.
    pub disabled: bool,
    /// Whether it or an ancestor is hidden.
    pub hidden: bool,
    /// Its style override (resolved against the theme when painted, per
    /// interaction state).
    pub style_override: StyleOverride,
    /// Its opacity.
    pub opacity: f32,
    /// A tab bar's tabs.
    pub tabs: Option<Tabs>,
    /// A control and its state.
    pub control: Option<Control>,
    /// A canvas's drawing.
    pub draw_list: Option<DrawList>,
    /// What input it wants.
    pub input: InputInterest,
    /// A container's overflow.
    pub overflow: Option<Overflow>,
    /// A container's padding.
    pub padding: Option<EdgeInsets>,
    /// Its scroll offset, from its content's start: the right edge, right
    /// to left.
    pub scroll: ScrollOffset,
    /// How far it scrolls.
    pub scroll_range: ContentSize,
    /// The place in its content its children's [`Self::rect`]s count from:
    /// not the start only in a virtual list scrolled far
    /// ([`rustnative_core::LayoutResult::origin`]).
    pub origin: ScrollOffset,
    /// A virtual list's description.
    pub virtualization: Option<VirtualListStyle>,
    /// Which virtual-list item it is.
    pub item_index: Option<usize>,
    /// The properties it transitions when they change.
    pub transitions: Vec<rustnative_core::NodeTransition>,
    /// Its layout direction: its own, or its parent's, or the window's.
    pub direction: LayoutDirection,
}

impl RealizedNode {
    /// Whether typing goes into it.
    #[must_use]
    pub fn is_text_field(&self) -> bool {
        self.kind == NodeKind::TextInput
            || matches!(self.control, Some(Control::MultilineText { .. }))
    }

    /// Whether it scrolls.
    #[must_use]
    pub fn scrolls(&self) -> bool {
        self.scroll_range != ContentSize::default() || self.virtualization.is_some()
    }

    /// Whether it draws a scroll bar: in the column between `viewport` and
    /// its edge, when there is something to scroll to.
    #[must_use]
    pub fn draws_scroll_bar(&self) -> bool {
        self.viewport.width < self.window_rect.width && self.scroll_range.height > 0
    }

    /// The rows it is drawn in.
    fn rows(&self) -> usize {
        usize::try_from(self.cells.height.max(1)).unwrap_or(1)
    }
}

/// What a node's widget remembers between renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WidgetState {
    /// A text field's caret, selection, and scroll.
    pub edit: Edit,
    /// A list box's (or an open select's) highlighted item.
    pub cursor: Option<usize>,
    /// A list box's first visible item, as it was last scrolled
    /// ([`TuiModel::list_first`] is where it stands now).
    pub first: usize,
    /// Whether a select's list is open.
    pub open: bool,
    /// A date picker's segment: 0 year, 1 month, 2 day.
    pub segment: u8,
}

/// Creation and destruction counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RealizationStats {
    /// Created over the window's lifetime.
    pub created: u64,
    /// Destroyed over the window's lifetime.
    pub destroyed: u64,
    /// Realizations that changed something.
    pub updates: u64,
}

impl RealizationStats {
    /// Alive now.
    #[must_use]
    pub const fn live(&self) -> u64 {
        self.created.saturating_sub(self.destroyed)
    }
}

/// The fields' values. `Debug` prints whose they are and not what they are:
/// one of them can be a secret (`Node::masked`), and the model is printed.
#[derive(Clone, Default)]
struct Values(HashMap<NodeId, String>);

impl std::fmt::Debug for Values {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

/// The realized model of one window.
#[derive(Debug, Clone, Default)]
pub struct TuiModel {
    nodes: HashMap<NodeId, RealizedNode>,
    /// The root of the realized tree: where a walk in tree order starts.
    root: Option<NodeId>,
    snapshot: TreeSnapshot,
    /// What layout keeps between passes (L3-F30).
    layout_cache: LayoutCache,
    accessibility: AccessibilityTree,
    size: Size,
    stats: RealizationStats,
    native_values: Values,
    rendered_values: Values,
    widgets: HashMap<NodeId, WidgetState>,
    scroll: HashMap<NodeId, ScrollOffset>,
    /// Where a component draws its own caret, in the node's coordinates.
    caret_areas: HashMap<NodeId, Rect>,
    rendered_selections: HashMap<NodeId, Option<usize>>,
    focused: Option<NodeId>,
    /// Where the next Tab goes on from, also when the focused node is gone
    /// (L5-F16).
    focus_place: FocusPlace,
    hovered: Option<NodeId>,
    pressed: Option<NodeId>,
    direction: LayoutDirection,
    /// What the last realization placed the whole window for: a change
    /// realizes every node again.
    placement: Option<(Size, LayoutDirection, EdgeInsets, GridMapping)>,
    /// What each virtual list has measured and last reported.
    lists: VirtualLists,
    /// The opacities in force that an animation sets, over the rendered
    /// ones.
    animated_opacity: HashMap<NodeId, f32>,
    /// Whether the last realization ran to its end. A panic part way leaves
    /// the snapshot ahead of the nodes, so the next one starts over.
    complete: bool,
    /// The nodes whose accessible state can follow another node's (see
    /// `AccessibilityTree::touched`).
    watched: HashSet<NodeId>,
    /// The nodes drawn on the window: shown, with a cell inside it.
    on_screen: HashSet<NodeId>,
    /// The indeterminate progress indicators, so a render asks about them
    /// without reading the rest.
    indeterminate: HashSet<NodeId>,
    /// What the last realization replaced (the previous versions of the
    /// transitioned nodes it realized again) and removed.
    replaced: Vec<RealizedNode>,
    removed: HashSet<NodeId>,
}

/// Where a node is on the window: what follows from its parent's place and
/// scroll, and so changes with every scroll above it.
struct Place {
    window_rect: Rect,
    visible_rect: Rect,
    viewport: Rect,
    clip: Rect,
    cells: GridRect,
    visible_cells: GridRect,
}

impl Place {
    /// The place of a node at `rect` inside `parent`, with a scroll bar
    /// `bar` wide at its end edge.
    fn of(
        rect: Rect,
        bar: i32,
        overflow: Option<Overflow>,
        direction: LayoutDirection,
        parent: Option<&RealizedNode>,
        mapping: GridMapping,
    ) -> Self {
        let (origin, inherited_clip) =
            parent.map_or((Point::new(0, 0), Rect::new(0, 0, i32::MAX, i32::MAX)), |parent| {
                let shift = parent.scroll.physical_shift(parent.origin, parent.direction);
                (
                    Point::new(
                        parent.window_rect.x.saturating_add(shift.x),
                        parent.window_rect.y.saturating_add(shift.y),
                    ),
                    parent.clip,
                )
            });
        let window_rect = Rect::new(
            origin.x.saturating_add(rect.x),
            origin.y.saturating_add(rect.y),
            rect.width,
            rect.height,
        );
        let visible_rect = window_rect.intersection(inherited_clip);
        let mut viewport = window_rect;
        viewport.width -= bar;
        if direction == LayoutDirection::Rtl {
            viewport.x = viewport.x.saturating_add(bar);
        }
        let clip = content_clip(overflow.unwrap_or_default(), viewport, inherited_clip);
        let cells = mapping.rect(window_rect);
        let visible_cells = if visible_rect.width > 0 && visible_rect.height > 0 {
            mapping.rect(visible_rect).intersect(&cells)
        } else {
            GridRect::default()
        };
        Self { window_rect, visible_rect, viewport, clip, cells, visible_cells }
    }
}

/// The cells of a window of `size`.
fn window_cells(size: Size, mapping: GridMapping) -> GridRect {
    mapping.rect(Rect::new(
        0,
        0,
        i32::try_from(size.width).unwrap_or(i32::MAX),
        i32::try_from(size.height).unwrap_or(i32::MAX),
    ))
}

/// Has `set` hold `id` exactly when `member`.
fn mark(set: &mut HashSet<NodeId>, id: NodeId, member: bool) {
    if member {
        set.insert(id);
    } else {
        set.remove(&id);
    }
}

/// The first item a list of `count` shows in `rows` rows, scrolled from
/// `first` only as far as shows `cursor`.
fn scrolled_to(first: usize, cursor: Option<usize>, rows: usize, count: usize) -> usize {
    let first = first.min(count.saturating_sub(rows));
    match cursor {
        Some(cursor) if cursor < first => cursor,
        Some(cursor) if cursor >= first + rows => cursor + 1 - rows,
        _ => first,
    }
}

/// The value a node's widget edits, as rendered.
fn rendered_value(
    kind: NodeKind,
    text: Option<&String>,
    control: Option<&Control>,
) -> Option<String> {
    match (kind, control) {
        (NodeKind::TextInput, _) => Some(text.cloned().unwrap_or_default()),
        (_, Some(Control::MultilineText { value })) => Some(value.clone()),
        _ => None,
    }
}

impl TuiModel {
    /// Realizes `view` in a window of `size` logical pixels.
    ///
    /// Each pass costs what changed (L3-F30): the snapshot is updated in
    /// place, layout redoes only what the operations can have moved, and
    /// only the nodes an operation touched, layout moved, a scroll moved,
    /// or whose accessible state follows one, are realized again — with
    /// their descendants only where something they inherit changed.
    ///
    /// Returns whether anything changed.
    ///
    /// # Errors
    ///
    /// The tree cannot be realized: two of its nodes share an identity, or
    /// it nests too deep. What was realized before no longer matches it.
    #[allow(
        clippy::too_many_arguments,
        reason = "the realization inputs, each from a different source"
    )]
    pub fn realize(
        &mut self,
        view: &Node,
        theme: &Theme,
        size: Size,
        measurer: &TuiMeasurer,
        mapping: GridMapping,
        direction: LayoutDirection,
        safe_area: EdgeInsets,
    ) -> Result<bool, TreeError> {
        // The item at the top of each virtual list, of the tree still on
        // screen: items inserted or measured above it must not move it.
        let (snapshot, nodes) = (&self.snapshot, &self.nodes);
        self.lists.capture_anchors(
            |id| nodes.get(&id).map(|node| node.scroll).unwrap_or_default(),
            |list, index| item_at(snapshot, list, index),
        );
        let again_whole = !std::mem::take(&mut self.complete);
        if again_whole {
            // From an empty snapshot every node is an insertion; what the
            // nodes hold (typed text, scroll, focus) is kept.
            self.snapshot = TreeSnapshot::default();
            self.layout_cache = LayoutCache::default();
            self.accessibility = AccessibilityTree::default();
            self.watched.clear();
        }
        // Lengths become whole cells at the boundary (`PLAN.md` 2.11), as
        // the snapshot is brought up to date in place, visiting only what
        // changed (L3-F30).
        let key = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            mapping.hash(&mut hasher);
            hasher.finish()
        };
        let (horizontal, vertical) = (|x| mapping.snap_width(x), |y| mapping.snap_height(y));
        let diff = self.snapshot.update_mapped(view, Some(theme), key, &horizontal, &vertical)?;
        self.layout_cache.absorb(&self.snapshot, &diff);
        self.lists.sync_changes(&diff);
        let snapshot = &self.snapshot;
        let had_focus = self.focused;
        self.focused = self
            .focused
            .filter(|id| snapshot.contains(*id) && !snapshot.is_effectively_hidden(*id));
        self.focus_place.follow(snapshot, self.focused);
        // Not in `forget`: a caret can be named before its node is realized.
        self.caret_areas.retain(|id, _| snapshot.contains(*id));
        self.replaced.clear();
        self.removed.clear();
        if again_whole {
            let gone: Vec<NodeId> =
                self.nodes.keys().copied().filter(|id| !self.snapshot.contains(*id)).collect();
            for id in gone {
                self.forget(id);
            }
            self.lists.sync(&self.snapshot);
        }
        let everything = self.placement != Some((size, direction, safe_area, mapping));
        self.placement = Some((size, direction, safe_area, mapping));
        let mut changed = everything;
        let mut again: HashSet<NodeId> = HashSet::new();
        for op in diff.operations() {
            match op {
                TreeOp::Insert(node) | TreeOp::Update(node) => {
                    #[cfg(test)]
                    crate::fault::reach(crate::fault::Step::Layout, node.text.as_deref());
                    if matches!(op, TreeOp::Insert(_)) {
                        // Its parent lists one more child.
                        again.extend(node.parent);
                    }
                    again.insert(node.id);
                    // The controlled-input contract: what the person typed
                    // stays until a render supplies a different value.
                    if let Some(rendered) =
                        rendered_value(node.kind, node.text.as_ref(), node.control.as_ref())
                    {
                        if self.rendered_values.0.get(&node.id) != Some(&rendered) {
                            let widget = self.widgets.entry(node.id).or_default();
                            if self.rendered_values.0.contains_key(&node.id) {
                                widget.edit.clamp(&rendered);
                            } else {
                                widget.edit = Edit::at_end(&rendered);
                            }
                            self.native_values.0.insert(node.id, rendered.clone());
                            self.rendered_values.0.insert(node.id, rendered);
                        }
                    }
                }
                TreeOp::Move { id, parent, .. } => {
                    again.insert(*id);
                    // Its new parent lists its children in a new order, and
                    // its old one lost it.
                    again.extend(*parent);
                    again.extend(self.nodes.get(id).and_then(|node| node.parent));
                }
                TreeOp::Remove(node) => {
                    self.forget(node.id);
                    again.extend(node.parent);
                }
            }
            changed = true;
        }
        if changed {
            self.stats.updates += 1;
        }
        let inner = Size::new(
            size.width.saturating_sub(u32::try_from(safe_area.horizontal().max(0)).unwrap_or(0)),
            size.height.saturating_sub(u32::try_from(safe_area.vertical().max(0)).unwrap_or(0)),
        );
        let engine = LayoutEngine::new();
        let cache = &mut self.layout_cache;
        engine.relayout(cache, &self.snapshot, inner, measurer, self.lists.extents(), None);
        again.extend(cache.changed().iter().copied());
        // Measuring realized items can move offsets; one more pass places
        // them where they now belong.
        let items = cache.result().measured_items.clone();
        if self.lists.record(&items) {
            engine.relayout(cache, &self.snapshot, inner, measurer, self.lists.extents(), None);
            again.extend(cache.changed().iter().copied());
        }
        let snapshot = &self.snapshot;
        for (list, offset) in self.lists.resolve_anchors(|node| index_of(snapshot, node)) {
            if self.scroll.insert(list, offset) != Some(offset) {
                again.insert(list);
            }
        }
        let named = AccessibilityTree::touched(&self.snapshot, &diff, &mut self.watched, |_| {});
        again.extend(named);
        self.accessibility.update(&self.snapshot, &diff);

        for slot in [&mut self.hovered, &mut self.pressed] {
            if slot.is_some_and(|id| !self.snapshot.contains(id)) {
                *slot = None;
            }
        }
        self.root = self.snapshot.root().map(|node| node.id);
        if everything {
            again.extend(self.snapshot.nodes().map(|node| node.id));
        }
        // Parents first, so each child is placed inside its parent's new
        // rectangle; a child is realized again only when something it
        // inherits changed. Ordered by depth, which each node's ancestors
        // give: no order of the whole tree is kept, so a render that
        // inserts, moves, or removes a node costs what it touched (L3-F30).
        let mut queue: BTreeMap<usize, Vec<NodeId>> = BTreeMap::new();
        for id in again {
            if let Some(depth) = self.depth(id) {
                queue.entry(depth).or_default().push(id);
            }
        }
        let window = window_cells(size, mapping);
        let mut done = HashSet::new();
        while let Some((_, ids)) = queue.pop_first() {
            for id in ids {
                if !done.insert(id) {
                    continue;
                }
                if self.realize_node(id, mapping, direction, safe_area, window) {
                    let children = self.snapshot.children_of(id).map(|child| child.id);
                    if let Some(depth) = self.depth(id) {
                        queue.entry(depth + 1).or_default().extend(children);
                    }
                }
            }
        }
        self.size = size;
        self.direction = direction;
        self.complete = true;
        // Only the select with the focus has its list open. It closes when
        // the application made the select read-only, disabled it or hid it.
        if let Some(id) = had_focus {
            let chosen_from = self.is_interactable(id)
                && self.get(id).is_some_and(|node| !node.accessibility.is_read_only());
            if let Some(widget) = self.widgets.get_mut(&id).filter(|_| !chosen_from) {
                widget.open = false;
            }
        }
        Ok(changed)
    }

    /// How many ancestors node `id` has in the snapshot.
    fn depth(&self, id: NodeId) -> Option<usize> {
        let mut at = self.snapshot.get(id)?;
        let mut depth = 0;
        while let Some(parent) = at.parent.and_then(|parent| self.snapshot.get(parent)) {
            depth += 1;
            at = parent;
        }
        Some(depth)
    }

    /// Node `id`'s child indices from the root: its place in tree order.
    fn tree_path(&self, id: NodeId) -> Vec<usize> {
        let mut path = Vec::new();
        let mut at = self.snapshot.get(id);
        while let Some(node) = at {
            path.push(node.index);
            at = node.parent.and_then(|parent| self.snapshot.get(parent));
        }
        path.reverse();
        path
    }

    /// Drops everything the model keeps for node `id`, gone.
    fn forget(&mut self, id: NodeId) {
        if self.nodes.remove(&id).is_some() {
            self.stats.destroyed += 1;
        }
        self.native_values.0.remove(&id);
        self.rendered_values.0.remove(&id);
        self.widgets.remove(&id);
        self.rendered_selections.remove(&id);
        self.scroll.remove(&id);
        self.animated_opacity.remove(&id);
        self.on_screen.remove(&id);
        self.indeterminate.remove(&id);
        self.removed.insert(id);
    }

    /// Realizes node `id` again from the snapshot, its layout, and its
    /// parent's realized node; returns whether anything its children
    /// inherit (position, clip, scroll, visibility, direction) changed.
    fn realize_node(
        &mut self,
        id: NodeId,
        mapping: GridMapping,
        direction: LayoutDirection,
        safe_area: EdgeInsets,
        window: GridRect,
    ) -> bool {
        let snapshot = &self.snapshot;
        let Some(node) = snapshot.get(id) else { return false };
        let layout = self.layout_cache.result();
        // The terminal does not mirror; this backend places the mirrored
        // rectangles itself.
        let mut rect = layout.physical_rect(snapshot, direction, id).unwrap_or_default();
        if node.parent.is_none() {
            rect.x += safe_area.left(direction);
            rect.y += safe_area.top;
        }
        let parent = node.parent.and_then(|parent| self.nodes.get(&parent));
        let node_direction = node
            .layout
            .direction
            .unwrap_or_else(|| parent.map_or(direction, |parent| parent.direction));
        let overflow = node.overflow();
        let padding = node
            .column_style
            .map(|style| style.padding)
            .or(node.row_style.map(|style| style.padding));
        // A terminal is as large as the person has it: what is longer than
        // the window is reached all the same, whatever the outermost
        // container does with it. Nothing is above that one to be drawn over.
        let scroll_range = if node.parent.is_none() {
            layout.content_sizes.get(&id).copied().unwrap_or_default().beyond(rect.size())
        } else {
            layout.scroll_ranges.get(&id).copied().unwrap_or_default()
        };
        let origin = layout.origin(id);
        // The cells layout kept clear at the end edge
        // (`TuiMeasurer::scroll_gutter`).
        let bar = if node.keeps_scroll_gutter(scroll_range) {
            i32::try_from(mapping.unit_width()).unwrap_or(0).min(rect.width)
        } else {
            0
        };
        let Place { window_rect, visible_rect, viewport, clip, cells, visible_cells } =
            Place::of(rect, bar, overflow, node_direction, parent, mapping);
        // What it holds is kept: content that grows back, and a container
        // that scrolls again, start from where they are seen now.
        let held = self.scroll.get(&id).copied().unwrap_or_default();
        let scroll = held.within(scroll_range);
        if scroll != held {
            self.scroll.insert(id, scroll);
        }
        let text = if rendered_value(node.kind, node.text.as_ref(), node.control.as_ref()).is_some()
        {
            let value = self.native_values.0.get(&id);
            value.map(|value| if node.masked { TreeNode::marks(value) } else { value.clone() })
        } else {
            node.text.clone()
        };
        let hidden = node.hidden || parent.is_some_and(|parent| parent.hidden);
        let realized = RealizedNode {
            id,
            key: id.local_key(),
            kind: node.kind,
            parent: node.parent,
            children: snapshot.children_of(id).map(|child| child.id).collect(),
            text,
            masked: node.masked,
            rect,
            window_rect,
            visible_rect,
            viewport,
            clip,
            cells,
            visible_cells,
            accessibility: node.accessibility.clone(),
            name: self.accessibility.name_of(id),
            disabled: node.disabled,
            hidden,
            style_override: node.style_override.clone(),
            opacity: node.opacity.get(),
            tabs: node.tabs.clone(),
            control: node.control.clone(),
            draw_list: node.draw_list.clone(),
            input: node.input,
            overflow,
            padding,
            scroll,
            scroll_range,
            origin,
            virtualization: node.virtualization,
            item_index: node.item_index,
            transitions: node.transitions.clone(),
            direction: node_direction,
        };
        // A list box's cursor follows its selection whenever a render
        // changes the selection (the application chose an item), and where
        // it has none or points past the items. The list scrolls to it only
        // then: a person who scrolled away from it stays there (L6-F63).
        if let Some(Control::ListBox { selected, items }) = &realized.control {
            let moved = self.rendered_selections.insert(id, *selected) != Some(*selected);
            let widget = self.widgets.entry(id).or_default();
            if moved || widget.cursor.is_none_or(|cursor| cursor >= items.len()) {
                let cursor = selected.filter(|index| *index < items.len());
                if moved || widget.cursor != cursor {
                    widget.cursor = cursor;
                    widget.first = scrolled_to(widget.first, cursor, realized.rows(), items.len());
                }
            }
        }
        mark(&mut self.on_screen, id, !hidden && !visible_cells.intersect(&window).is_empty());
        mark(
            &mut self.indeterminate,
            id,
            matches!(realized.control, Some(Control::Progress { percent: None })),
        );
        let inherited = |node: &RealizedNode| {
            (node.window_rect, node.clip, node.scroll, node.origin, node.hidden, node.direction)
        };
        let old = self.nodes.insert(id, realized);
        if old.is_none() {
            self.stats.created += 1;
        }
        let inherits = old.as_ref().is_none_or(|old| {
            let new = &self.nodes[&id];
            inherited(old) != inherited(new)
        });
        if let Some(old) = old.filter(|old| !old.transitions.is_empty()) {
            self.replaced.push(old);
        }
        inherits
    }

    /// The previous versions of the transitioned nodes the last
    /// realization realized again: what their transitions start from.
    pub(crate) fn replaced(&self) -> &[RealizedNode] {
        &self.replaced
    }

    /// The nodes the last realization removed.
    pub(crate) fn removed(&self) -> &HashSet<NodeId> {
        &self.removed
    }

    /// Every virtual list's visible range that differs from what this last
    /// returned, by what each list measured and where it is scrolled.
    pub(crate) fn range_changes(&mut self) -> Vec<(NodeId, VirtualRange)> {
        let nodes = &self.nodes;
        self.lists.update_ranges(
            |id| nodes.get(&id).map(|node| node.rect),
            |id| nodes.get(&id).map(|node| node.scroll).unwrap_or_default(),
        );
        self.lists.take_changes()
    }

    /// Whether an indeterminate progress indicator is drawn.
    pub(crate) fn indeterminate_shown(&self) -> bool {
        self.indeterminate.iter().any(|id| self.on_screen.contains(id))
    }

    /// The nodes drawn on the window, in tree (painting) order: the
    /// window's cells bound how many there are, not the tree.
    pub(crate) fn on_screen(&self) -> Vec<NodeId> {
        let mut ids: Vec<NodeId> = self.on_screen.iter().copied().collect();
        ids.sort_by_cached_key(|id| self.tree_path(*id));
        ids
    }

    /// The node `id`.
    #[must_use]
    pub fn get(&self, id: NodeId) -> Option<&RealizedNode> {
        self.nodes.get(&id)
    }

    /// Every node, in tree (painting) order: a walk of the realized tree
    /// from its root, which a render never takes (L3-F30).
    pub fn nodes(&self) -> impl Iterator<Item = &RealizedNode> {
        let mut ordered = Vec::new();
        let mut pending: Vec<NodeId> = self.root.into_iter().collect();
        while let Some(id) = pending.pop() {
            let Some(node) = self.nodes.get(&id) else { continue };
            rustnative_core::perf::visit(1);
            ordered.push(node);
            pending.extend(node.children.iter().rev().copied());
        }
        ordered.into_iter()
    }

    /// The snapshot last realized.
    #[must_use]
    pub const fn snapshot(&self) -> &TreeSnapshot {
        &self.snapshot
    }

    /// The accessibility tree.
    #[must_use]
    pub const fn accessibility(&self) -> &AccessibilityTree {
        &self.accessibility
    }

    /// Creation and destruction counts.
    #[must_use]
    pub const fn stats(&self) -> RealizationStats {
        self.stats
    }

    /// The window's logical size.
    #[must_use]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// The layout direction realized.
    #[must_use]
    pub const fn direction(&self) -> LayoutDirection {
        self.direction
    }

    /// The focused node.
    #[must_use]
    pub const fn focused(&self) -> Option<NodeId> {
        self.focused
    }

    /// The hovered node.
    #[must_use]
    pub const fn hovered(&self) -> Option<NodeId> {
        self.hovered
    }

    /// The pressed node.
    #[must_use]
    pub const fn pressed(&self) -> Option<NodeId> {
        self.pressed
    }

    pub(crate) fn set_focused(&mut self, id: Option<NodeId>) {
        if self.focused != id {
            if let Some(previous) = self.focused {
                if let Some(widget) = self.widgets.get_mut(&previous) {
                    widget.open = false;
                }
            }
        }
        self.focused = id;
        self.focus_place.follow(&self.snapshot, id);
    }

    /// Where Tab (`backwards` false) or Shift+Tab moves focus: on from the
    /// focused node, or, when that node vanished, on from where it stood —
    /// its neighbour, not the first node (L5-F16).
    #[must_use]
    pub fn next_focus(&self, backwards: bool) -> Option<NodeId> {
        // What is wholly transparent, itself or by an ancestor, is not drawn
        // here at all.
        self.snapshot.next_focus(
            &self.focus_place,
            backwards,
            |node| self.is_shown(node.id),
            |node| self.in_view(node.id),
        )
    }

    /// Where `key`, pressed on `focused`, goes among the radio buttons, tabs
    /// or tools beside it, and what chooses it
    /// ([`TreeSnapshot::next_in_group`]).
    pub(crate) fn next_in_group(
        &self,
        focused: NodeId,
        key: KeyCode,
        modifiers: KeyModifiers,
    ) -> Option<(NodeId, Option<Event>)> {
        self.snapshot.next_in_group(
            focused,
            key,
            modifiers,
            self.direction,
            |node| self.is_shown(node.id),
            |node| self.in_view(node.id),
        )
    }

    /// Whether the virtual lists `id` is in show it.
    fn in_view(&self, id: NodeId) -> bool {
        self.lists.shows(
            &self.snapshot,
            id,
            |list| self.nodes.get(&list).map(|node| node.rect),
            |list| self.nodes.get(&list).map(|node| node.scroll).unwrap_or_default(),
        )
    }

    pub(crate) fn set_hovered(&mut self, id: Option<NodeId>) {
        self.hovered = id;
    }

    pub(crate) fn set_pressed(&mut self, id: Option<NodeId>) {
        self.pressed = id;
    }

    /// A node's widget state.
    #[must_use]
    pub fn widget(&self, id: NodeId) -> WidgetState {
        self.widgets.get(&id).copied().unwrap_or_default()
    }

    pub(crate) fn widget_mut(&mut self, id: NodeId) -> &mut WidgetState {
        self.widgets.entry(id).or_default()
    }

    /// The text a field holds now — of a masked field, the secret itself.
    #[must_use]
    pub fn value(&self, id: NodeId) -> String {
        self.native_values.0.get(&id).cloned().unwrap_or_default()
    }

    pub(crate) fn set_value(&mut self, id: NodeId, value: String) {
        if let Some(node) = self.nodes.get_mut(&id) {
            node.text = Some(if node.masked { TreeNode::marks(&value) } else { value.clone() });
        }
        self.native_values.0.insert(id, value);
    }

    /// Where the component says node `id`'s caret is, in the node's own
    /// coordinates (`InputRequests::set_caret_area`).
    #[must_use]
    pub fn caret_area(&self, id: NodeId) -> Option<Rect> {
        self.caret_areas.get(&id).copied()
    }

    /// Puts node `id`'s caret at `area`; whether that moved it.
    pub(crate) fn set_caret_area(&mut self, id: NodeId, area: Rect) -> bool {
        self.caret_areas.insert(id, area) != Some(area)
    }

    /// The opacity node `id` has now: its animation's, or the rendered one.
    #[must_use]
    pub fn opacity(&self, id: NodeId) -> f32 {
        self.animated_opacity
            .get(&id)
            .copied()
            .or_else(|| self.nodes.get(&id).map(|node| node.opacity))
            .unwrap_or(0.0)
    }

    /// Replaces the opacities animations set.
    pub(crate) fn set_animated_opacity(&mut self, values: impl Iterator<Item = (NodeId, f32)>) {
        self.animated_opacity.clear();
        self.animated_opacity.extend(values);
    }

    /// Whether node `id` is shown: neither it nor an ancestor is hidden or
    /// transparent now. The one answer painting, hit testing, focus, and
    /// every control's own input go by; where on the window it shows, if
    /// anywhere, is its `visible_cells`.
    #[must_use]
    pub fn is_shown(&self, id: NodeId) -> bool {
        self.shown_opacity(id, &mut HashMap::new()) > 0.0
    }

    /// The opacity node `id` is drawn with, its parents' included: 0 when it
    /// is not shown ([`Self::is_shown`]). For many nodes: each ancestor is
    /// asked once, and the answers are kept in `known`.
    pub(crate) fn shown_opacity(&self, id: NodeId, known: &mut HashMap<NodeId, f32>) -> f32 {
        if let Some(answer) = known.get(&id) {
            return *answer;
        }
        let Some(node) = self.nodes.get(&id) else { return 0.0 };
        rustnative_core::perf::visit(1);
        let own = if node.hidden { 0.0 } else { self.opacity(id) };
        let answer = if own > 0.0 {
            own * node.parent.map_or(1.0, |parent| self.shown_opacity(parent, known))
        } else {
            0.0
        };
        known.insert(id, answer);
        answer
    }

    /// Whether a person can interact with node `id`: it is shown, enabled,
    /// and has a cell on the window.
    #[must_use]
    pub fn is_interactable(&self, id: NodeId) -> bool {
        self.nodes.get(&id).is_some_and(|node| !node.disabled && !node.visible_cells.is_empty())
            && self.is_shown(id)
    }

    /// The first item list box `id` shows: where it was scrolled, within
    /// its items.
    #[must_use]
    pub fn list_first(&self, id: NodeId) -> usize {
        self.widget(id).first.min(self.list_end(id))
    }

    /// The furthest list box `id` scrolls.
    fn list_end(&self, id: NodeId) -> usize {
        match self.nodes.get(&id) {
            Some(node) => match &node.control {
                Some(Control::ListBox { items, .. }) => items.len().saturating_sub(node.rows()),
                _ => 0,
            },
            None => 0,
        }
    }

    /// Scrolls list box `id` by `items`, leaving its cursor where it is.
    pub(crate) fn scroll_list(&mut self, id: NodeId, items: isize) {
        let first = self.list_first(id).saturating_add_signed(items).min(self.list_end(id));
        self.widget_mut(id).first = first;
    }

    /// Moves list box `id`'s cursor to item `index` and scrolls to it.
    pub(crate) fn move_list_cursor(&mut self, id: NodeId, index: usize) {
        let first = self.list_first(id);
        let rows = self.nodes.get(&id).map_or(1, RealizedNode::rows);
        let end = self.list_end(id);
        let widget = self.widget_mut(id);
        widget.cursor = Some(index);
        widget.first = scrolled_to(first, Some(index), rows, end + rows);
    }

    /// The deepest shown node whose visible cells contain (`x`, `y`).
    #[must_use]
    pub fn hit_test(&self, x: i32, y: i32) -> Option<NodeId> {
        let mut known = HashMap::new();
        // A cell a person can point at is on the window, so only the nodes
        // drawn there are asked, not the tree (L3-F30).
        self.on_screen()
            .into_iter()
            .rev()
            .filter_map(|id| self.nodes.get(&id))
            .inspect(|_| rustnative_core::perf::visit(1))
            .find(|node| {
                node.visible_cells.contains(x, y) && self.shown_opacity(node.id, &mut known) > 0.0
            })
            .map(|node| node.id)
    }

    /// `id` and its ancestors, nearest first.
    #[must_use]
    pub fn ancestry(&self, id: NodeId) -> Vec<NodeId> {
        let mut chain = vec![id];
        let mut at = id;
        while let Some(parent) = self.nodes.get(&at).and_then(|node| node.parent) {
            chain.push(parent);
            at = parent;
        }
        chain
    }

    /// The nearest node from `id` up that scrolls (vertically when
    /// `vertical`), and can still move in direction `sign`: down or to the
    /// right when it is positive.
    #[must_use]
    pub fn scroller(&self, id: NodeId, vertical: bool, sign: i32) -> Option<NodeId> {
        self.ancestry(id).into_iter().find(|candidate| {
            self.nodes.get(candidate).is_some_and(|node| {
                let (offset, range) = if vertical {
                    (node.scroll.y, node.scroll_range.height)
                } else {
                    (node.scroll.x, node.scroll_range.width)
                };
                // Its content's end is at its left, right to left.
                let sign = if !vertical && node.direction.is_rtl() { -sign } else { sign };
                range > 0 && ((sign > 0 && offset < range) || (sign < 0 && offset > 0))
            })
        })
    }

    /// Scrolls `id` to `offset`, clamped, with no render (`PLAN.md` 2.10),
    /// and moves its content with it: what the next event asks of the model
    /// is where things are now, not at the last frame (L6-F65). Returns
    /// whether it moved.
    pub fn scroll_to(&mut self, id: NodeId, offset: ScrollOffset) -> bool {
        let range = self.nodes.get(&id).map(|node| node.scroll_range).unwrap_or_default();
        let clamped = offset.within(range);
        let previous = self.scroll.insert(id, clamped).unwrap_or_default();
        if let Some(node) = self.nodes.get_mut(&id) {
            node.scroll = clamped;
        }
        if previous != clamped {
            self.place_content(id);
        }
        previous != clamped
    }

    /// Places everything inside container `id`, which scrolled, again.
    fn place_content(&mut self, id: NodeId) {
        let Some((size, _, _, mapping)) = self.placement else { return };
        let window = window_cells(size, mapping);
        let children = |node: &RealizedNode| node.children.clone();
        let mut pending = self.nodes.get(&id).map(children).unwrap_or_default();
        while let Some(id) = pending.pop() {
            let Some(node) = self.nodes.get(&id) else { continue };
            rustnative_core::perf::visit(1);
            let bar = node.window_rect.width - node.viewport.width;
            let parent = node.parent.and_then(|parent| self.nodes.get(&parent));
            let Place { window_rect, visible_rect, viewport, clip, cells, visible_cells } =
                Place::of(node.rect, bar, node.overflow, node.direction, parent, mapping);
            let Some(node) = self.nodes.get_mut(&id) else { continue };
            node.window_rect = window_rect;
            node.visible_rect = visible_rect;
            node.viewport = viewport;
            node.clip = clip;
            node.cells = cells;
            node.visible_cells = visible_cells;
            pending.extend_from_slice(&node.children);
            let shows = !node.hidden && !visible_cells.intersect(&window).is_empty();
            mark(&mut self.on_screen, id, shows);
        }
    }

    /// Scrolls every ancestor of `id` so its rectangle is visible
    /// ([`scroll_into_view`]). Returns whether anything moved.
    pub fn reveal(&mut self, id: NodeId) -> bool {
        let Some(target) = self.nodes.get(&id).map(|node| node.window_rect) else {
            return false;
        };
        let path = self.ancestry(id);
        let around: Vec<(NodeId, ScrollPort)> = path
            .iter()
            .zip(path.iter().skip(1))
            .filter_map(|(&within, &ancestor)| {
                let node = self.nodes.get(&ancestor)?;
                let beyond = index_of(&self.snapshot, within)
                    .map_or((0, 0), |index| self.lists.beyond(ancestor, index, node.origin));
                let port = ScrollPort {
                    viewport: node.viewport,
                    direction: node.direction,
                    offset: node.scroll,
                    beyond,
                    range: node.scroll_range,
                    overflow: node.overflow.unwrap_or_default(),
                };
                Some((ancestor, port))
            })
            .collect();
        let offsets = scroll_into_view(target, around.iter().map(|(_, port)| *port));
        let mut moved = false;
        for ((ancestor, port), offset) in around.into_iter().zip(offsets) {
            if offset != port.offset {
                moved |= self.scroll_to(ancestor, offset);
            }
        }
        moved
    }

    /// A stable description of the model, for goldens and inspection.
    #[must_use]
    #[expect(clippy::let_underscore_must_use, reason = "writing into a `String` cannot fail")]
    pub fn describe(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let mut depth: HashMap<NodeId, usize> = HashMap::new();
        for node in self.nodes() {
            let level =
                node.parent.and_then(|parent| depth.get(&parent)).map_or(0, |level| level + 1);
            depth.insert(node.id, level);
            let _ = write!(out, "{:indent$}{:?}", "", node.kind, indent = level * 2);
            if let Some(key) = &node.key {
                let _ = write!(out, " #{key}");
            }
            let cells = node.cells;
            let _ = write!(out, " cells[{},{} {}x{}]", cells.x, cells.y, cells.width, cells.height);
            if self.focused == Some(node.id) {
                out.push_str(" focused");
            }
            if node.disabled {
                out.push_str(" disabled");
            }
            if node.hidden {
                out.push_str(" hidden");
            }
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::width::Width;

    fn realize(model: &mut TuiModel, keys: &[&str]) {
        let view = Node::column(
            "root",
            keys.iter().map(|key| Node::button(*key, *key)).collect::<Vec<_>>(),
        );
        let mapping = GridMapping::new(8, 16);
        model
            .realize(
                &view,
                &Theme::default(),
                Size::new(640, 384),
                &TuiMeasurer::new(mapping, Width::default()),
                mapping,
                LayoutDirection::Ltr,
                EdgeInsets::default(),
            )
            .expect("a tree that can be realized");
    }

    // L6-F35: a realization that failed or panicked part way leaves nothing
    // half known: the next one builds every node again.
    #[test]
    fn a_realization_after_one_that_failed_starts_over() {
        let mut model = TuiModel::default();
        realize(&mut model, &["a", "b"]);
        let twice = Node::column("root", [Node::button("a", "a"), Node::button("a", "a")]);
        let mapping = GridMapping::new(8, 16);
        let refused = model.realize(
            &twice,
            &Theme::default(),
            Size::new(640, 384),
            &TuiMeasurer::new(mapping, Width::default()),
            mapping,
            LayoutDirection::Ltr,
            EdgeInsets::default(),
        );
        assert!(matches!(refused, Err(TreeError::DuplicateNodeId(_))), "{refused:?}");
        realize(&mut model, &["b", "c"]);
        let mut keys: Vec<&str> = model.nodes().filter_map(|node| node.key.as_deref()).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["b", "c", "root"]);
        assert!(!model.get(NodeId::from_key("c")).expect("realized").cells.is_empty());
        let stats = model.stats();
        assert_eq!(stats.created - stats.destroyed, 3, "{stats:?}");
        // A panic part way: the tree is the new one, and a node of it was
        // not made.
        let c = NodeId::from_key("c");
        model.forget(c);
        model.complete = false;
        realize(&mut model, &["b", "c"]);
        assert!(!model.get(c).expect("made after all").cells.is_empty());
    }

    // L6-F66: a node that comes back has not said where its caret is.
    #[test]
    fn a_caret_named_by_a_component_goes_with_its_node() {
        let mut model = TuiModel::default();
        let (b, area) = (NodeId::from_key("b"), Rect::new(8, 0, 1, 16));
        assert!(model.set_caret_area(b, area), "before its node is realized");
        realize(&mut model, &["a", "b"]);
        assert_eq!(model.caret_area(b), Some(area));
        assert!(!model.set_caret_area(b, area), "nothing moved");
        realize(&mut model, &["a"]);
        realize(&mut model, &["a", "b"]);
        assert_eq!(model.caret_area(b), None);
    }

    // L3-F43: past 2^31 pixels every row was drawn at `i32::MAX`.
    #[test]
    fn a_row_past_two_to_the_31_pixels_is_drawn_where_it_is_scrolled_to() {
        let mut model = TuiModel::default();
        let mapping = GridMapping::new(8, 16);
        let show = |model: &mut TuiModel, range: VirtualRange| {
            let rows = range.indices().map(|index| {
                Node::label(format!("row-{index}"), format!("Row {index}")).with_item_index(index)
            });
            let style = VirtualListStyle::new(500_000_000, rustnative_core::ItemExtent::Fixed(16));
            let (theme, size) = (Theme::default(), Size::new(160, 128));
            let measurer = TuiMeasurer::new(mapping, Width::default());
            let (ltr, none) = (LayoutDirection::Ltr, EdgeInsets::default());
            let view = Node::virtual_list("list", style, rows);
            model.realize(&view, &theme, size, &measurer, mapping, ltr, none).expect("realized");
            model.range_changes()
        };
        let list = NodeId::from_key("list");
        show(&mut model, VirtualRange { first: 0, last_exclusive: 8 });
        for (offset, first) in [(300_000_000 * 16, 300_000_000), (u64::MAX, 499_999_992)] {
            assert!(model.scroll_to(list, ScrollOffset::new(0, offset)));
            let [(_, range)] = model.range_changes()[..] else { panic!("one list moved") };
            assert!(show(&mut model, range).is_empty(), "the range asked for is the one shown");
            for row in 0..8 {
                let id = NodeId::from_key(&format!("row-{}", first + row));
                let cells = model.get(id).expect("a row in view is realized").cells;
                assert_eq!((cells.y, cells.height), (row, 1), "row {first}+{row}");
            }
        }
        // A notch further up moves them by a notch, across the origin too.
        let before = model.get(list).expect("the list").scroll;
        assert!(model.scroll_to(list, before.scrolled_by(0, -48)));
        let bottom = model.get(NodeId::from_key("row-499999992")).expect("still realized");
        assert_eq!(bottom.cells.y, 3);
        assert_eq!(model.scroller(list, true, 1), Some(list), "it can go back down");
    }

    // Review of U20c, found on GTK: a row that turned round while it was
    // scrolled was as far from its other end.
    #[test]
    fn a_scrolled_row_that_turns_round_stays_as_far_from_its_start() {
        use rustnative_conformance::walk::{Step, turns};
        let mapping = GridMapping::new(10, 20);
        let show = |model: &mut TuiModel, step: &Step| {
            let (theme, size) = (Theme::default(), Size::new(400, 700));
            let measurer = TuiMeasurer::new(mapping, Width::default());
            let rtl = step.locale == "ar-EG";
            let direction = if rtl { LayoutDirection::Rtl } else { LayoutDirection::Ltr };
            let none = EdgeInsets::default();
            model
                .realize(&step.view, &theme, size, &measurer, mapping, direction, none)
                .expect("a tree that can be realized");
        };
        let scroll = |model: &mut TuiModel,
                      places: &[(&'static str, rustnative_core::Axis, u32)]| {
            for (key, _, to) in places {
                model.scroll_to(NodeId::from_key(key), ScrollOffset::new(u64::from(*to), 0));
            }
        };
        let lies = |model: &TuiModel, step: &Step| {
            let nodes = step.nodes.iter();
            let rect = |key: &str| model.get(NodeId::from_key(key)).expect("realized").window_rect;
            nodes.map(|(key, _)| (*key, rect(key))).collect::<Vec<_>>()
        };
        for walk in turns() {
            let mut model = TuiModel::default();
            for (at, step) in walk.iter().enumerate() {
                show(&mut model, step);
                let mut fresh = TuiModel::default();
                show(&mut fresh, step);
                scroll(&mut fresh, &step.kept);
                // The first item is mostly past the start.
                assert_eq!(lies(&model, step), lies(&fresh, step), "step {at}");
                let (first, row) = (NodeId::from_key("l0"), NodeId::from_key("c1"));
                let [first, row] = [first, row].map(|id| model.get(id).expect("realized"));
                let past = match first.direction {
                    _ if row.direction == LayoutDirection::Rtl => {
                        first.window_rect.x + first.window_rect.width
                            - (row.window_rect.x + row.window_rect.width)
                    }
                    _ => row.window_rect.x - first.window_rect.x,
                };
                assert_eq!(past, i32::from(at > 0) * 110, "step {at}");
                scroll(&mut model, &step.scrolled);
            }
        }
    }

    // Review of U20c: a row kept realized further off than a coordinate says
    // is placed at the edge of what is, and was scrolled to there.
    #[test]
    fn a_row_kept_realized_far_away_is_scrolled_to_where_it_is() {
        use rustnative_core::Axis;
        let mapping = GridMapping::new(8, 16);
        for (axis, direction) in [
            (Axis::Vertical, LayoutDirection::Ltr),
            (Axis::Horizontal, LayoutDirection::Ltr),
            (Axis::Horizontal, LayoutDirection::Rtl),
        ] {
            let along = |offset: u64| match axis {
                Axis::Vertical => ScrollOffset::new(0, offset),
                Axis::Horizontal => ScrollOffset::new(offset, 0),
            };
            for (offset, kept, reached) in [
                (300_000_000 * 16, 0, 0),
                (0, 400_000_000, 400_000_001 * 16 - 128),
                (450_000_000 * 16, 200_000_000, 200_000_000 * 16),
            ] {
                let mut model = TuiModel::default();
                let list = NodeId::from_key("list");
                let mut range = VirtualRange { first: 0, last_exclusive: 8 };
                let show = |model: &mut TuiModel, range: VirtualRange| {
                    let others = range.indices().filter(|index| *index != kept);
                    let rows = others.chain([kept]).map(|index| {
                        let side = rustnative_core::LayoutStyle::new()
                            .width(rustnative_core::SizeMode::Fixed(16))
                            .height(rustnative_core::SizeMode::Fixed(16));
                        Node::label_with_layout(format!("row-{index}"), "it", side)
                            .with_item_index(index)
                    });
                    let extent = rustnative_core::ItemExtent::Fixed(16);
                    let style = VirtualListStyle::new(500_000_000, extent).axis(axis);
                    let (theme, size) = (Theme::default(), Size::new(128, 128));
                    let measurer = TuiMeasurer::new(mapping, Width::default());
                    let none = EdgeInsets::default();
                    let view = Node::virtual_list("list", style, rows);
                    model
                        .realize(&view, &theme, size, &measurer, mapping, direction, none)
                        .expect("realized");
                    model.range_changes()
                };
                show(&mut model, range);
                if offset > 0 {
                    assert!(model.scroll_to(list, along(offset)));
                    range = model.range_changes()[0].1;
                    show(&mut model, range);
                }
                let kept = NodeId::from_key(&format!("row-{kept}"));
                assert!(model.get(kept).expect("kept").visible_cells.is_empty());
                assert!(model.reveal(kept));
                let what = format!("{axis:?} {direction:?} from {offset}");
                assert_eq!(model.get(list).expect("the list").scroll, along(reached), "{what}");
                range = model.range_changes()[0].1;
                show(&mut model, range);
                assert!(!model.get(kept).expect("kept").visible_cells.is_empty(), "{what}");
                assert!(!model.reveal(kept), "it is seen: {what}");
            }
        }
    }

    // A mirrored list showed the far end of itself at offset zero, with
    // none of the items it realized there.
    #[test]
    fn a_sideways_list_from_right_to_left_starts_at_the_right_and_scrolls_to_the_left() {
        use rustnative_core::{LayoutStyle, SizeMode};
        let mapping = GridMapping::new(8, 16);
        let show = |model: &mut TuiModel, range: VirtualRange| {
            let square = LayoutStyle::new().width(SizeMode::Fixed(16)).height(SizeMode::Fixed(16));
            let items = range.indices().map(|index| {
                Node::label_with_layout(format!("item-{index}"), "it", square)
                    .with_item_index(index)
            });
            let style = VirtualListStyle::new(500_000_000, rustnative_core::ItemExtent::Fixed(16))
                .axis(rustnative_core::Axis::Horizontal);
            let (theme, size) = (Theme::default(), Size::new(160, 16));
            let measurer = TuiMeasurer::new(mapping, Width::default());
            let (rtl, none) = (LayoutDirection::Rtl, EdgeInsets::default());
            let view = Node::virtual_list("list", style, items);
            model.realize(&view, &theme, size, &measurer, mapping, rtl, none).expect("realized");
            model.range_changes()
        };
        let mut model = TuiModel::default();
        let list = NodeId::from_key("list");
        show(&mut model, VirtualRange { first: 0, last_exclusive: 10 });
        assert_eq!(model.scroller(list, false, 1), None, "nothing is right of the start");
        assert_eq!(model.scroller(list, false, -1), Some(list));
        for first in [0, 7, 300_000_000] {
            model.scroll_to(list, ScrollOffset::new(first * 16, 0));
            let range = VirtualRange {
                first: usize::try_from(first).expect("in range"),
                last_exclusive: usize::try_from(first).expect("in range") + 10,
            };
            show(&mut model, range);
            for place in 0..10 {
                let id = NodeId::from_key(&format!("item-{}", first + place));
                let cells = model.get(id).expect("an item in view is realized").cells;
                let expected = 18 - 2 * i32::try_from(place).expect("small");
                assert_eq!((cells.x, cells.width), (expected, 2), "item {first}+{place}");
            }
        }
        // Two items further, the item now past the right edge is brought
        // back by moving the content left, which is toward the start.
        let before = model.get(list).expect("the list").scroll;
        assert!(model.scroll_to(list, before.scrolled_by(32, 0)));
        let hidden = NodeId::from_key("item-300000000");
        assert_eq!(model.get(hidden).expect("still realized").cells.x, 22);
        assert!(model.reveal(hidden));
        assert_eq!(model.get(list).expect("the list").scroll, before);
        assert_eq!(model.get(hidden).expect("still realized").cells.x, 18);
    }

    // L5-F16: Tab after the focused node went away continues from where it
    // stood, not from the first node.
    #[test]
    fn tab_after_the_focused_button_vanished_moves_to_its_neighbour() {
        let mut model = TuiModel::default();
        realize(&mut model, &["a", "b", "c", "d"]);
        model.set_focused(Some(NodeId::from_key("c")));
        realize(&mut model, &["a", "b", "d"]);
        assert_eq!(model.focused(), None);
        assert_eq!(model.next_focus(false), Some(NodeId::from_key("d")));
        assert_eq!(model.next_focus(true), Some(NodeId::from_key("b")));
        model.set_focused(Some(NodeId::from_key("a")));
        assert_eq!(model.next_focus(false), Some(NodeId::from_key("b")), "plain Tab again");
    }
}
