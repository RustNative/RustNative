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

use rustnative_core::{
    AccessibilityInfo, AccessibilityTree, Control, DrawList, EdgeInsets, ExtentCache,
    InputInterest, LayoutCache, LayoutDirection, LayoutEngine, Node, NodeId, NodeKind, Overflow,
    Point, Rect, Size, StyleOverride, Tabs, Theme, TreeOp, TreeSnapshot, VirtualListStyle,
};
use rustnative_drawlist::{FocusModel, GridMapping, GridRect};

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
    /// person typed.
    pub text: Option<String>,
    /// Its rectangle in its parent's coordinates, in logical pixels.
    pub rect: Rect,
    /// Its rectangle in window coordinates after every ancestor's scroll.
    pub window_rect: Rect,
    /// The part of `window_rect` visible through every clipping ancestor.
    pub visible_rect: Rect,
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
    /// Its scroll offset.
    pub scroll: Point,
    /// How far it scrolls.
    pub scroll_range: Size,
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
    /// Whether a person can interact with it.
    #[must_use]
    pub fn is_interactable(&self) -> bool {
        !self.hidden && !self.disabled && !self.visible_cells.is_empty() && self.opacity > 0.0
    }

    /// Whether typing goes into it.
    #[must_use]
    pub fn is_text_field(&self) -> bool {
        self.kind == NodeKind::TextInput
            || matches!(self.control, Some(Control::MultilineText { .. }))
    }

    /// Whether it scrolls.
    #[must_use]
    pub fn scrolls(&self) -> bool {
        self.scroll_range != Size::new(0, 0) || self.virtualization.is_some()
    }
}

/// What a node's widget remembers between renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WidgetState {
    /// A text field's caret, selection, and scroll.
    pub edit: Edit,
    /// A list box's (or an open select's) highlighted item.
    pub cursor: Option<usize>,
    /// A list box's first visible item.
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
    native_values: HashMap<NodeId, String>,
    rendered_values: HashMap<NodeId, String>,
    widgets: HashMap<NodeId, WidgetState>,
    scroll: HashMap<NodeId, Point>,
    rendered_selections: HashMap<NodeId, Option<usize>>,
    focused: Option<NodeId>,
    /// The traversal order when the focused node vanished, and that node:
    /// where the next Tab continues from (L5-F16).
    lost_focus: Option<(FocusModel, NodeId)>,
    hovered: Option<NodeId>,
    pressed: Option<NodeId>,
    direction: LayoutDirection,
    /// What the last realization placed the whole window for: a change
    /// realizes every node again.
    placement: Option<(Size, LayoutDirection, EdgeInsets, GridMapping)>,
    /// Each virtual list's extents, kept from the diff.
    extents: HashMap<NodeId, ExtentCache>,
    /// The nodes whose accessible state can follow another node's (see
    /// `AccessibilityTree::touched`).
    watched: HashSet<NodeId>,
    /// Containers scrolled since the last realization: their content is
    /// placed again.
    scrolled: HashSet<NodeId>,
    /// The nodes drawn on the window: shown, with a cell inside it.
    on_screen: HashSet<NodeId>,
    /// The virtual lists and indeterminate progress indicators, so a
    /// render asks about them without reading the rest.
    virtual_lists: HashSet<NodeId>,
    indeterminate: HashSet<NodeId>,
    /// What the last realization replaced (the previous versions of the
    /// transitioned nodes it realized again) and removed.
    replaced: Vec<RealizedNode>,
    removed: HashSet<NodeId>,
}

fn intersect(a: Rect, b: Rect) -> Rect {
    let left = a.x.max(b.x);
    let top = a.y.max(b.y);
    let right = a.x.saturating_add(a.width).min(b.x.saturating_add(b.width));
    let bottom = a.y.saturating_add(a.height).min(b.y.saturating_add(b.height));
    if right <= left || bottom <= top {
        Rect::new(left, top, 0, 0)
    } else {
        Rect::new(left, top, right - left, bottom - top)
    }
}

fn clamp_scroll(offset: Point, range: Size) -> Point {
    let max_x = i32::try_from(range.width).unwrap_or(i32::MAX);
    let max_y = i32::try_from(range.height).unwrap_or(i32::MAX);
    Point::new(offset.x.clamp(0, max_x), offset.y.clamp(0, max_y))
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
    ) -> bool {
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
        let Ok(diff) = self.snapshot.update_mapped(view, Some(theme), key, &horizontal, &vertical)
        else {
            return false;
        };
        self.layout_cache.absorb(&self.snapshot, &diff);
        let snapshot = &self.snapshot;
        if let Some(lost) =
            self.focused.filter(|id| !snapshot.contains(*id) || snapshot.is_effectively_hidden(*id))
        {
            // The realized nodes and their order still describe the old
            // tree here.
            self.lost_focus = Some((self.focus_model(), lost));
            self.focused = None;
        }
        self.replaced.clear();
        self.removed.clear();
        let everything = self.placement != Some((size, direction, safe_area, mapping));
        self.placement = Some((size, direction, safe_area, mapping));
        let mut changed = everything;
        let mut again: HashSet<NodeId> = HashSet::new();
        for op in diff.operations() {
            match op {
                TreeOp::Insert(node) | TreeOp::Update(node) => {
                    if matches!(op, TreeOp::Insert(_)) {
                        self.stats.created += 1;
                        // Its parent lists one more child.
                        again.extend(node.parent);
                    }
                    again.insert(node.id);
                    // The controlled-input contract: what the person typed
                    // stays until a render supplies a different value.
                    if let Some(rendered) =
                        rendered_value(node.kind, node.text.as_ref(), node.control.as_ref())
                    {
                        if self.rendered_values.get(&node.id) != Some(&rendered) {
                            let widget = self.widgets.entry(node.id).or_default();
                            if self.rendered_values.contains_key(&node.id) {
                                widget.edit.clamp(&rendered);
                            } else {
                                widget.edit = Edit::at_end(&rendered);
                            }
                            self.native_values.insert(node.id, rendered.clone());
                            self.rendered_values.insert(node.id, rendered);
                        }
                    }
                    match node.virtualization {
                        Some(style) => {
                            self.extents
                                .insert(node.id, ExtentCache::new(style.item_count, style.extent));
                        }
                        None => {
                            self.extents.remove(&node.id);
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
                    self.stats.destroyed += 1;
                    self.native_values.remove(&node.id);
                    self.rendered_values.remove(&node.id);
                    self.widgets.remove(&node.id);
                    self.rendered_selections.remove(&node.id);
                    self.scroll.remove(&node.id);
                    self.extents.remove(&node.id);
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
        LayoutEngine::new().relayout(
            &mut self.layout_cache,
            &self.snapshot,
            inner,
            measurer,
            &self.extents,
            None,
        );
        again.extend(self.layout_cache.changed().iter().copied());
        // A scrolled container's content moves though nothing it inherits
        // from its own parent did.
        let scrolled = std::mem::take(&mut self.scrolled);
        again.extend(scrolled.iter().copied());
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
        let window = mapping.rect(Rect::new(
            0,
            0,
            i32::try_from(size.width).unwrap_or(i32::MAX),
            i32::try_from(size.height).unwrap_or(i32::MAX),
        ));
        let mut done = HashSet::new();
        while let Some((_, ids)) = queue.pop_first() {
            for id in ids {
                if !done.insert(id) {
                    continue;
                }
                if self.realize_node(id, mapping, direction, safe_area, window)
                    || scrolled.contains(&id)
                {
                    let children = self.snapshot.children_of(id).map(|child| child.id);
                    if let Some(depth) = self.depth(id) {
                        queue.entry(depth + 1).or_default().extend(children);
                    }
                }
            }
        }
        self.size = size;
        self.direction = direction;
        changed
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

    /// Drops what the model keeps for node `id`, gone.
    fn forget(&mut self, id: NodeId) {
        self.nodes.remove(&id);
        self.on_screen.remove(&id);
        self.virtual_lists.remove(&id);
        self.indeterminate.remove(&id);
        self.scrolled.remove(&id);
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
        let (origin, parent_visible) =
            parent.map_or((Point::new(0, 0), Rect::new(0, 0, i32::MAX, i32::MAX)), |parent| {
                (
                    Point::new(
                        parent.window_rect.x - parent.scroll.x,
                        parent.window_rect.y - parent.scroll.y,
                    ),
                    if parent.overflow == Some(Overflow::Visible) {
                        Rect::new(i32::MIN / 2, i32::MIN / 2, i32::MAX, i32::MAX)
                    } else {
                        parent.visible_rect
                    },
                )
            });
        let window_rect = Rect::new(origin.x + rect.x, origin.y + rect.y, rect.width, rect.height);
        let visible_rect = intersect(window_rect, parent_visible);
        let overflow = node
            .column_style
            .map(|style| style.overflow)
            .or(node.row_style.map(|style| style.overflow));
        let padding = node
            .column_style
            .map(|style| style.padding)
            .or(node.row_style.map(|style| style.padding));
        let scroll_range = layout.scroll_ranges.get(&id).copied().unwrap_or(Size::new(0, 0));
        let scroll = self
            .scroll
            .get(&id)
            .copied()
            .map_or(Point::new(0, 0), |offset| clamp_scroll(offset, scroll_range));
        let text = if rendered_value(node.kind, node.text.as_ref(), node.control.as_ref()).is_some()
        {
            self.native_values.get(&id).cloned()
        } else {
            node.text.clone()
        };
        let cells = mapping.rect(window_rect);
        let node_direction = node
            .layout
            .direction
            .unwrap_or_else(|| parent.map_or(direction, |parent| parent.direction));
        let visible_cells = if visible_rect.width > 0 && visible_rect.height > 0 {
            mapping.rect(visible_rect).intersect(&cells)
        } else {
            GridRect::default()
        };
        let hidden = node.hidden || parent.is_some_and(|parent| parent.hidden);
        let realized = RealizedNode {
            id,
            key: id.local_key(),
            kind: node.kind,
            parent: node.parent,
            children: snapshot.children_of(id).map(|child| child.id).collect(),
            text,
            rect,
            window_rect,
            visible_rect,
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
            virtualization: node.virtualization,
            item_index: node.item_index,
            transitions: node.transitions.clone(),
            direction: node_direction,
        };
        // A list box's cursor follows its selection whenever a render
        // changes the selection (the application chose an item), and where
        // it has none or points past the items.
        if let Some(Control::ListBox { selected, items }) = &realized.control {
            let moved = self.rendered_selections.insert(id, *selected) != Some(*selected);
            let widget = self.widgets.entry(id).or_default();
            if moved || widget.cursor.is_none_or(|cursor| cursor >= items.len()) {
                widget.cursor = selected.filter(|index| *index < items.len());
            }
        }
        let mark = |set: &mut HashSet<NodeId>, member: bool| {
            if member {
                set.insert(id);
            } else {
                set.remove(&id);
            }
        };
        mark(&mut self.on_screen, !hidden && !visible_cells.intersect(&window).is_empty());
        mark(&mut self.virtual_lists, realized.virtualization.is_some());
        mark(
            &mut self.indeterminate,
            matches!(realized.control, Some(Control::Progress { percent: None })),
        );
        let inherited = |node: &RealizedNode| {
            (
                node.window_rect,
                node.visible_rect,
                node.scroll,
                node.overflow,
                node.hidden,
                node.direction,
            )
        };
        let old = self.nodes.insert(id, realized);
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

    /// The virtual lists.
    pub(crate) fn virtual_lists(&self) -> impl Iterator<Item = &RealizedNode> {
        self.virtual_lists.iter().filter_map(|id| self.nodes.get(id))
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
        if id.is_some() {
            self.lost_focus = None;
        }
        self.focused = id;
    }

    /// Where Tab (`backwards` false) or Shift+Tab moves focus: on from the
    /// focused node, or, when that node vanished, on from where it stood —
    /// its neighbour, not the first node (L5-F16).
    #[must_use]
    pub fn next_focus(&self, backwards: bool) -> Option<NodeId> {
        let model = self.focus_model();
        match (self.focused, &self.lost_focus) {
            (None, Some((previous, lost))) => model.resume(previous, *lost, backwards),
            (focused, _) => model.next(focused, backwards),
        }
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

    /// The text a field holds now.
    #[must_use]
    pub fn value(&self, id: NodeId) -> String {
        self.native_values.get(&id).cloned().unwrap_or_default()
    }

    pub(crate) fn set_value(&mut self, id: NodeId, value: String) {
        if let Some(node) = self.nodes.get_mut(&id) {
            node.text = Some(value.clone());
        }
        self.native_values.insert(id, value);
    }

    /// The traversal order.
    #[must_use]
    pub fn focus_model(&self) -> FocusModel {
        FocusModel::from_order(
            self.nodes()
                .filter(|node| {
                    node.accessibility.is_focusable()
                        && !node.disabled
                        && !node.hidden
                        && node.opacity > 0.0
                })
                .map(|node| node.id)
                .collect(),
        )
    }

    /// The deepest shown node whose visible cells contain (`x`, `y`).
    #[must_use]
    pub fn hit_test(&self, x: i32, y: i32) -> Option<NodeId> {
        // A cell a person can point at is on the window, so only the nodes
        // drawn there are asked, not the tree (L3-F30).
        self.on_screen()
            .into_iter()
            .rev()
            .filter_map(|id| self.nodes.get(&id))
            .inspect(|_| rustnative_core::perf::visit(1))
            .find(|node| !node.hidden && node.opacity > 0.0 && node.visible_cells.contains(x, y))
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
    /// `vertical`), and can still move in direction `sign`.
    #[must_use]
    pub fn scroller(&self, id: NodeId, vertical: bool, sign: i32) -> Option<NodeId> {
        self.ancestry(id).into_iter().find(|candidate| {
            self.nodes.get(candidate).is_some_and(|node| {
                let (offset, range) = if vertical {
                    (node.scroll.y, i32::try_from(node.scroll_range.height).unwrap_or(i32::MAX))
                } else {
                    (node.scroll.x, i32::try_from(node.scroll_range.width).unwrap_or(i32::MAX))
                };
                range > 0 && ((sign > 0 && offset < range) || (sign < 0 && offset > 0))
            })
        })
    }

    /// Scrolls `id` to `offset`, clamped, with no render (`PLAN.md` 2.10).
    /// Returns whether it moved. The next realization places its content.
    pub fn scroll_to(&mut self, id: NodeId, offset: Point) -> bool {
        let range = self.nodes.get(&id).map_or(Size::new(0, 0), |node| node.scroll_range);
        let clamped = clamp_scroll(offset, range);
        let previous = self.scroll.insert(id, clamped).unwrap_or(Point::new(0, 0));
        if let Some(node) = self.nodes.get_mut(&id) {
            node.scroll = clamped;
        }
        if previous != clamped {
            self.scrolled.insert(id);
        }
        previous != clamped
    }

    /// Scrolls every ancestor of `id` so its rectangle is visible. Returns
    /// whether anything moved.
    pub fn reveal(&mut self, id: NodeId) -> bool {
        let mut moved = false;
        let Some(target) = self.nodes.get(&id).map(|node| node.window_rect) else { return false };
        for ancestor in self.ancestry(id).into_iter().skip(1) {
            let Some(node) = self.nodes.get(&ancestor).cloned() else { continue };
            if !node.scrolls() || node.scroll_range == Size::new(0, 0) {
                continue;
            }
            let viewport = node.window_rect;
            let mut offset = node.scroll;
            if target.y < viewport.y {
                offset.y -= viewport.y - target.y;
            } else if target.y + target.height > viewport.y + viewport.height {
                offset.y += (target.y + target.height) - (viewport.y + viewport.height);
            }
            if target.x < viewport.x {
                offset.x -= viewport.x - target.x;
            } else if target.x + target.width > viewport.x + viewport.width {
                offset.x += (target.x + target.width) - (viewport.x + viewport.width);
            }
            moved |= self.scroll_to(ancestor, offset);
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
        model.realize(
            &view,
            &Theme::default(),
            Size::new(640, 384),
            &TuiMeasurer::new(mapping, Width::default()),
            mapping,
            LayoutDirection::Ltr,
            EdgeInsets::default(),
        );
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
