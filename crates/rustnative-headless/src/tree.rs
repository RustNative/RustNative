//! The realized model: what the headless backend "created" for a tree.

#![expect(
    clippy::let_underscore_must_use,
    reason = "every result this module discards is a `write!` into a `String`, which cannot fail"
)]

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibilityTree, AnimatedProperty, AnimatedValue,
    ContentSize, Event, FocusPlace, KeyCode, KeyModifiers, LayoutCache, LayoutDirection,
    LayoutEngine, Node, NodeId, NodeKind, Point, Rect, ResolvedStyle, ScrollOffset, ScrollPort,
    Size, Tabs, Theme, TreeDiff, TreeNode, TreeOp, TreeSnapshot, VirtualLists, VirtualRange,
    content_clip, scroll_into_view,
    virtualization::{index_of, item_at},
};

use crate::animation::Change;
use crate::measure::HeadlessMeasurer;

/// One realized node: the headless counterpart of a native control.
#[derive(Debug, Clone, PartialEq)]
pub struct RealizedNode {
    /// The node's identity.
    pub id: NodeId,
    /// The key its author wrote, for diagnostics.
    pub key: Option<String>,
    /// What kind of control it is.
    pub kind: NodeKind,
    /// Its parent, `None` for a window root.
    pub parent: Option<NodeId>,
    /// Its children, in order.
    pub children: Vec<NodeId>,
    /// The text it shows. For a text field this is the *native* value —
    /// what the person typed — which, as on a real host, persists until a
    /// render supplies a different value. A masked field shows a
    /// mark for each character, and that is what this holds.
    pub text: Option<String>,
    /// Its rectangle in its parent's coordinate space (what layout
    /// produced, and what a native backend would hand its host).
    pub rect: Rect,
    /// Its rectangle in window coordinates, after every ancestor's scroll
    /// offset — what hit-testing uses.
    pub window_rect: Rect,
    /// The portion of [`Self::window_rect`] actually visible through every
    /// clipping ancestor; empty when scrolled or clipped out of view.
    pub visible_rect: Rect,
    /// What its children are seen through, in window coordinates
    /// ([`rustnative_core::content_clip`]).
    pub clip: Rect,
    /// Its accessibility metadata.
    pub accessibility: AccessibilityInfo,
    /// Its accessible name, as assistive technology would announce it.
    pub name: Option<String>,
    /// Whether it is disabled.
    pub disabled: bool,
    /// Whether it (or an ancestor) is hidden.
    pub hidden: bool,
    /// Whether it has keyboard focus.
    pub focused: bool,
    /// Its theme-resolved style.
    pub style: ResolvedStyle,
    /// Its opacity.
    pub opacity: f32,
    /// Its tabs, for a tab bar.
    pub tabs: Option<Tabs>,
    /// Its control and state, for a native control (Milestone 48).
    pub control: Option<rustnative_core::Control>,
    /// Its layout direction: its own, or its parent's, or the window's.
    pub direction: LayoutDirection,
    /// Its scroll offset, for a scrolling container: from its content's
    /// start, which is the right edge from right to left.
    pub scroll: ScrollOffset,
    /// How far it can scroll on each axis, for a scrolling container.
    pub scroll_range: ContentSize,
    /// The place in its content its children's [`Self::rect`]s count from:
    /// not the start only in a virtual list scrolled far
    /// ([`rustnative_core::LayoutResult::origin`]).
    pub origin: ScrollOffset,
    /// Which item of its virtual list it realizes.
    pub item_index: Option<usize>,
}

impl RealizedNode {
    /// Whether a person could interact with it: shown, enabled, and at
    /// least partly on screen.
    #[must_use]
    pub fn is_interactable(&self) -> bool {
        !self.hidden
            && !self.disabled
            && self.visible_rect.width > 0
            && self.visible_rect.height > 0
    }

    /// The centre of its visible area, in window coordinates.
    #[must_use]
    pub fn center(&self) -> Point {
        Point::new(
            self.visible_rect.x + self.visible_rect.width / 2,
            self.visible_rect.y + self.visible_rect.height / 2,
        )
    }
}

/// Counts of realized objects created and destroyed, the headless answer to
/// "did this change create new native objects or reuse the old ones?".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RealizationStats {
    /// Objects created over this window's lifetime.
    pub created: u64,
    /// Objects destroyed over this window's lifetime.
    pub destroyed: u64,
    /// Realization passes that changed at least one object.
    pub updates: u64,
}

impl RealizationStats {
    /// Objects currently alive.
    #[must_use]
    pub const fn live(&self) -> u64 {
        self.created.saturating_sub(self.destroyed)
    }
}

/// The realized model of one window.
#[derive(Clone, Default)]
pub struct HeadlessTree {
    /// The "native objects": each node's data as the diff's operations
    /// left it, never copied from a snapshot (L4-F1).
    objects: HashMap<NodeId, TreeNode>,
    /// Each object's children, in the order the operations left them.
    children: HashMap<Option<NodeId>, Vec<NodeId>>,
    lists: VirtualLists,
    nodes: HashMap<NodeId, RealizedNode>,
    snapshot: TreeSnapshot,
    /// What layout keeps between passes, so a pass redoes only what changed.
    cache: LayoutCache,

    /// The window size, direction, and safe area last realized for: a
    /// change to any places every node again.
    placement: Option<(Size, rustnative_core::LayoutDirection, rustnative_core::EdgeInsets)>,
    /// Which nodes each node labels (its text names them).
    labelled: HashMap<NodeId, HashSet<NodeId>>,
    accessibility: AccessibilityTree,
    size: Size,
    stats: RealizationStats,
    native_values: HashMap<NodeId, String>,
    rendered_values: HashMap<NodeId, String>,
    scroll: HashMap<NodeId, ScrollOffset>,
    focused: Option<NodeId>,
    /// Where the next Tab goes on from, also when the focused node is gone.
    focus_place: FocusPlace,
    /// What the last realization moved or restyled of the properties nodes
    /// declare transitions for, and the nodes it removed: what an animator
    /// starts and forgets.
    changes: Vec<Change>,
    removed: Vec<NodeId>,
    /// The items of the virtual lists whose origin the last realization
    /// moved, and by how much their rectangles changed without them moving.
    rebased: HashMap<NodeId, Point>,
    /// The objects the debug shadow has met in this cycle over a large tree
    /// and not looked at yet.
    #[cfg(debug_assertions)]
    shadow_sample: std::cell::RefCell<Vec<NodeId>>,
    /// The sampled object whose children the debug shadow is part way
    /// through comparing, and the index it compares from next.
    #[cfg(debug_assertions)]
    shadow_list: std::cell::RefCell<Option<(NodeId, usize)>>,
}

/// What is shown, which a masked field's value is not part of.
impl std::fmt::Debug for HeadlessTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessTree")
            .field("size", &self.size)
            .field("focused", &self.focused)
            .field("stats", &self.stats)
            .field("nodes", &self.nodes)
            .finish_non_exhaustive()
    }
}

impl HeadlessTree {
    /// Realizes `view` for a window of `size`, reconciling against what was
    /// realized before: objects whose identity survives are updated in
    /// place, the rest are created or destroyed, exactly as a native
    /// backend applies a [`TreeDiff`].
    ///
    /// Each pass costs what changed (L3-F30): the snapshot is updated in
    /// place, layout redoes only what the operations can have moved, and
    /// only the nodes an operation touched, layout moved, or whose name
    /// depends on one, are realized again — with their descendants only
    /// where a position, clip, or visibility they inherit changed.
    #[allow(clippy::panic, reason = "an unrealizable tree must fail the test")]
    pub(crate) fn realize(
        &mut self,
        view: &Node,
        theme: &Theme,
        size: Size,
        measurer: HeadlessMeasurer,
        direction: rustnative_core::LayoutDirection,
        safe_area: rustnative_core::EdgeInsets,
    ) {
        // The item at the top of each virtual list, of the tree still on
        // screen: items inserted or measured above it must not move it.
        let Self { lists, nodes, snapshot, .. } = self;
        lists.capture_anchors(
            |id| nodes.get(&id).map(|node| node.scroll).unwrap_or_default(),
            |list, index| item_at(snapshot, list, index),
        );
        // A tree no backend can realize fails the test, rather than leaving
        // the previous realization on screen as if it were this one (L4-F6).
        let diff = match self.snapshot.update(view, Some(theme)) {
            Ok(diff) => diff,
            Err(error) => panic!("the rendered tree cannot be realized: {error}"),
        };
        self.changes.clear();
        self.removed.clear();
        self.rebased.clear();
        // Matched geometry (`C25`): a node arriving with the shared identity
        // of one that leaves moves from where that one was.
        let mut leaving = HashMap::new();
        for operation in diff.operations() {
            if let TreeOp::Remove(node) = operation {
                self.removed.push(node.id);
                if let (Some(_), Some(old)) = (node.shared_id, self.nodes.get(&node.id)) {
                    leaving.insert(node.id, old.rect);
                }
            }
        }
        let matched = rustnative_core::matched_geometry_of(&diff, &leaving, &self.snapshot);
        let touched = self.apply(&diff);
        if !diff.operations().is_empty() {
            self.stats.updates += 1;
        }
        // The shadow: what the operations built must be what the snapshot
        // says, for every object they touched. A field the diff cannot see
        // fails here, in every test.
        #[cfg(debug_assertions)]
        self.check_against(&diff, &touched);

        // What each virtual list has measured is kept across realizations,
        // as every backend keeps it (L4-F5), not rebuilt from the estimate.
        self.lists.sync_changes(&diff);
        // Content stays clear of the safe area (`keys::SAFE_AREA`): the
        // root is laid out in what remains, and placed inside the insets.
        let inner = Size::new(
            size.width.saturating_sub(u32::try_from(safe_area.horizontal().max(0)).unwrap_or(0)),
            size.height.saturating_sub(u32::try_from(safe_area.vertical().max(0)).unwrap_or(0)),
        );

        let engine = LayoutEngine::new();
        let extents = self.lists.extents();
        engine.relayout(&mut self.cache, &self.snapshot, inner, &measurer, extents, Some(&diff));
        let mut moved: HashSet<NodeId> = self.cache.changed().clone();
        // Measuring realized items can move offsets; one more pass places
        // them where they now belong (a measurement does not depend on where
        // the item was placed, so one is enough).
        let items = self.cache.result().measured_items.clone();
        if self.lists.record(&items) {
            let extents = self.lists.extents();
            // The tree has not changed since the pass above: no diff.
            engine.relayout(&mut self.cache, &self.snapshot, inner, &measurer, extents, None);
            moved.extend(self.cache.changed().iter().copied());
        }
        let snapshot = &self.snapshot;
        for (list, offset) in self.lists.resolve_anchors(|node| index_of(snapshot, node)) {
            if self.scroll.insert(list, offset) != Some(offset) {
                moved.insert(list);
            }
        }
        self.accessibility.update(&self.snapshot, &diff);

        let snapshot = &self.snapshot;
        if self
            .focused
            .is_some_and(|id| !snapshot.contains(id) || snapshot.is_effectively_hidden(id))
        {
            self.set_focused(None);
        }
        self.focus_place.follow(&self.snapshot, self.focused);

        // What to realize again.
        let everything = self.placement != Some((size, direction, safe_area));
        self.placement = Some((size, direction, safe_area));
        let mut again: Vec<NodeId> = if everything {
            self.objects.keys().copied().collect()
        } else {
            let mut again: HashSet<NodeId> = moved;
            again.extend(touched.into_iter().flatten());
            for operation in diff.operations() {
                match operation {
                    TreeOp::Insert(node) | TreeOp::Update(node) | TreeOp::Remove(node) => {
                        again.insert(node.id);
                    }
                    TreeOp::Move { id, .. } => {
                        again.insert(*id);
                    }
                }
            }
            // A node named by another's text is named again.
            let named: Vec<NodeId> =
                again.iter().filter_map(|id| self.labelled.get(id)).flatten().copied().collect();
            again.extend(named);
            again.into_iter().collect()
        };
        for id in &again {
            if !self.objects.contains_key(id) {
                self.nodes.remove(id);
            }
        }
        again.retain(|id| self.objects.contains_key(id));
        // Parents first, so each child is placed inside its parent's new
        // rectangle; a child is realized again only when something it
        // inherits changed.
        let depth = |id: NodeId| {
            let mut depth = 0usize;
            let mut current = self.objects.get(&id).and_then(|node| node.parent);
            while let Some(parent) = current {
                depth += 1;
                current = self.objects.get(&parent).and_then(|node| node.parent);
            }
            depth
        };
        let mut queue: std::collections::BTreeMap<usize, Vec<NodeId>> =
            std::collections::BTreeMap::new();
        for id in again {
            queue.entry(depth(id)).or_default().push(id);
        }
        let mut done = HashSet::new();
        while let Some((level, ids)) = queue.pop_first() {
            for id in ids {
                if !done.insert(id) {
                    continue;
                }
                if self.realize_node(id, direction, safe_area) {
                    let children = self.children.get(&Some(id)).cloned().unwrap_or_default();
                    queue.entry(level + 1).or_default().extend(children);
                }
            }
        }
        for arriving in matched {
            let Some(node) = self.nodes.get(&arriving.node) else { continue };
            let (from, to) = (arriving.from, node.rect);
            // In the numbers of the list it left: each child that list has
            // was moved by as much.
            let left = arriving.parent.and_then(|list| self.children.get(&Some(list))?.first());
            let moved = left.and_then(|child| self.rebased.get(child)).copied().unwrap_or_default();
            let position =
                |rect: Rect, by| AnimatedValue::Offset(Point::new(rect.x, rect.y).moved_by(by));
            let size = |rect: Rect| AnimatedValue::Size(rect.size());
            for (property, from, to) in [
                (AnimatedProperty::Position, position(from, moved), position(to, Point::default())),
                (AnimatedProperty::Size, size(from), size(to)),
            ] {
                let (node, transition) = (arriving.node, arriving.transition);
                self.changes.push(Change { node, property, from, to, transition });
            }
        }
        self.size = size;
    }

    /// Realizes object `id` again from the snapshot, its layout, and its
    /// parent's realized geometry; returns whether anything its children
    /// inherit (window position, clip, visibility, scroll) changed.
    fn realize_node(
        &mut self,
        id: NodeId,
        direction: rustnative_core::LayoutDirection,
        safe_area: rustnative_core::EdgeInsets,
    ) -> bool {
        let Some(node) = self.objects.get(&id) else { return false };
        let layout = self.cache.result();
        // This backend has no host mirroring of its own, so it places the
        // physical (mirrored) rectangles — see `LayoutResult::physical_rects`.
        let mut rect = layout.physical_rect(&self.snapshot, direction, id).unwrap_or_default();
        if node.parent.is_none() {
            rect.x += safe_area.left(direction);
            rect.y += safe_area.top;
        }
        let parent = node.parent.and_then(|parent| self.nodes.get(&parent));
        let (parent_origin, around, parent_hidden) = parent.map_or(
            (Point::new(0, 0), Rect::new(0, 0, i32::MAX, i32::MAX), false),
            |parent: &RealizedNode| {
                let shift = parent.scroll.physical_shift(parent.origin, parent.direction);
                (
                    Point::new(
                        parent.window_rect.x.saturating_add(shift.x),
                        parent.window_rect.y.saturating_add(shift.y),
                    ),
                    parent.clip,
                    parent.hidden,
                )
            },
        );
        let window_rect = Rect::new(
            parent_origin.x.saturating_add(rect.x),
            parent_origin.y.saturating_add(rect.y),
            rect.width,
            rect.height,
        );
        let visible_rect = window_rect.intersection(around);
        let clip = content_clip(node.overflow().unwrap_or_default(), window_rect, around);
        let scroll_range = layout.scroll_ranges.get(&id).copied().unwrap_or_default();
        let origin = layout.origin(id);
        let own_direction = node
            .layout
            .direction
            .unwrap_or_else(|| parent.map_or(direction, |parent| parent.direction));
        // The clamped offset is what the viewport now holds, so it is kept:
        // content that grows back does not restore the offset it could no
        // longer show (U38 fix round 1, review M7).
        let scroll = match self.scroll.get(&id).copied() {
            Some(offset) => {
                let clamped = offset.within(scroll_range);
                if clamped != offset {
                    self.scroll.insert(id, clamped);
                }
                clamped
            }
            None => ScrollOffset::default(),
        };
        let text = if node.kind == NodeKind::TextInput {
            self.native_values
                .get(&id)
                .map(|value| if node.masked { TreeNode::marks(value) } else { value.clone() })
        } else {
            node.text.clone()
        };
        let realized = RealizedNode {
            id,
            key: id.local_key(),
            kind: node.kind,
            parent: node.parent,
            children: self.children.get(&Some(id)).cloned().unwrap_or_default(),
            text,
            rect,
            window_rect,
            visible_rect,
            clip,
            accessibility: node.accessibility.clone(),
            name: self.accessibility.name_of(id),
            disabled: node.disabled,
            hidden: parent_hidden || node.hidden,
            focused: self.focused == Some(id),
            style: node.visual_style.clone(),
            opacity: node.opacity.get(),
            tabs: node.tabs.clone(),
            control: node.control.clone(),
            direction: own_direction,
            scroll,
            scroll_range,
            origin,
            item_index: node.item_index,
        };
        let inherited = |node: &RealizedNode| {
            let shown = (node.window_rect, node.clip, node.hidden);
            (shown, node.scroll, node.origin, node.direction)
        };
        let old = self.nodes.get(&id);
        let changed = old.is_none_or(|old| inherited(old) != inherited(&realized));
        if let Some(old) = old.filter(|old| old.origin != origin) {
            let by = origin.physical_shift(old.origin, own_direction);
            self.rebased.extend(realized.children.iter().map(|child| (*child, by)));
        }
        if let (Some(old), false) = (old, node.transitions.is_empty()) {
            // Where it was, counted from where its list counts now.
            let by = self.rebased.get(&id).copied().unwrap_or_default();
            let found = crate::animation::changes(old, by, &realized, &node.transitions);
            self.changes.extend(found);
        }
        self.nodes.insert(id, realized);
        changed
    }

    /// Applies `diff` to the objects exactly as the native backends do:
    /// creation, in-place update, reparenting, and destruction, each from
    /// its operation alone; then every parent an operation touched takes
    /// its children's order from the snapshot (the Android and GTK
    /// `reorder`). Returns the parents it touched.
    fn apply(&mut self, diff: &TreeDiff) -> HashSet<Option<NodeId>> {
        let mut touched = HashSet::new();
        for op in diff.operations() {
            match op {
                TreeOp::Insert(node) => {
                    self.stats.created += 1;
                    touched.insert(node.parent);
                    self.children.entry(node.parent).or_default().push(node.id);
                    self.apply_rendered_value(node);
                    self.label(node.id, None, node.accessibility.labelled_by_node());
                    self.objects.insert(node.id, node.clone());
                }
                TreeOp::Update(node) => {
                    self.apply_rendered_value(node);
                    let old = self
                        .objects
                        .get(&node.id)
                        .and_then(|old| old.accessibility.labelled_by_node());
                    self.label(node.id, old, node.accessibility.labelled_by_node());
                    if let Some(object) = self.objects.get_mut(&node.id) {
                        // Where the object sits is a `Move`'s to change.
                        let parent = object.parent;
                        *object = node.clone();
                        object.parent = parent;
                    }
                }
                TreeOp::Move { id, parent, .. } => {
                    let Some(object) = self.objects.get_mut(id) else { continue };
                    let previous = std::mem::replace(&mut object.parent, *parent);
                    if previous != *parent {
                        self.children.entry(*parent).or_default().push(*id);
                    }
                    touched.insert(previous);
                    touched.insert(*parent);
                }
                TreeOp::Remove(node) => {
                    self.stats.destroyed += 1;
                    if let Some(object) = self.objects.remove(&node.id) {
                        touched.insert(object.parent);
                        self.label(node.id, object.accessibility.labelled_by_node(), None);
                    }
                    self.children.remove(&Some(node.id));
                    self.native_values.remove(&node.id);
                    self.rendered_values.remove(&node.id);
                    self.scroll.remove(&node.id);
                }
            }
        }
        for parent in &touched {
            self.drop_departed(*parent);
            let Some(parent) = parent else {
                continue;
            };
            let order: HashMap<NodeId, usize> = self
                .snapshot
                .children_of(*parent)
                .enumerate()
                .map(|(index, child)| (child.id, index))
                .collect();
            if let Some(children) = self.children.get_mut(&Some(*parent)) {
                children.sort_by_key(|id| order.get(id).copied());
            }
        }
        touched
    }

    /// Takes out of `parent`'s children those that were removed or moved
    /// away, all in one pass: searched for one by one, clearing a list would
    /// walk it once for each of its rows.
    fn drop_departed(&mut self, parent: Option<NodeId>) {
        let Some(children) = self.children.get_mut(&parent) else { return };
        // One removed and made anew is there twice.
        let mut seen = HashSet::with_capacity(children.len());
        children.retain(|id| {
            rustnative_core::perf::visit(1);
            self.objects.get(id).is_some_and(|object| object.parent == parent) && seen.insert(*id)
        });
    }

    /// Keeps the index of which nodes each node's text names: `id` was
    /// labelled by `old` and is now labelled by `new`.
    fn label(&mut self, id: NodeId, old: Option<NodeId>, new: Option<NodeId>) {
        if let Some(old) = old {
            if let Some(sources) = self.labelled.get_mut(&old) {
                sources.remove(&id);
                if sources.is_empty() {
                    self.labelled.remove(&old);
                }
            }
        }
        if let Some(new) = new {
            self.labelled.entry(new).or_default().insert(id);
        }
    }

    /// A text field keeps what the person typed until a render supplies a
    /// *different* value — the controlled-input contract every native
    /// backend implements, applied when the field is created or updated.
    fn apply_rendered_value(&mut self, node: &TreeNode) {
        if node.kind != NodeKind::TextInput {
            return;
        }
        let rendered = node.text.clone().unwrap_or_default();
        if self.rendered_values.get(&node.id) != Some(&rendered) {
            self.native_values.insert(node.id, rendered.clone());
            self.rendered_values.insert(node.id, rendered);
        }
    }

    /// The objects in tree (preorder) order, walking the applied children.
    fn applied_order(&self) -> Vec<NodeId> {
        let mut order = Vec::with_capacity(self.objects.len());
        let mut stack: Vec<NodeId> =
            self.children.get(&None).into_iter().flatten().rev().copied().collect();
        while let Some(id) = stack.pop() {
            rustnative_core::perf::visit(1);
            order.push(id);
            stack.extend(self.children.get(&Some(id)).into_iter().flatten().rev().copied());
        }
        order
    }

    /// The debug shadow (L4.1): every object the operations touched,
    /// compared with the snapshot it was meant to realize, field by field,
    /// and every list of children they touched, in order. What no operation
    /// touched was checked when it was last touched.
    ///
    /// # Panics
    ///
    /// When they differ: an object is missing, left over, stale in a named
    /// field, or has its children out of order.
    #[cfg(debug_assertions)]
    fn check_against(&self, diff: &TreeDiff, touched: &HashSet<Option<NodeId>>) {
        let snapshot = &self.snapshot;
        let name = |id: NodeId| id.local_key().unwrap_or_else(|| format!("{id:?}"));
        let mut problems = Vec::new();
        let mut lists: HashSet<NodeId> = touched.iter().flatten().copied().collect();
        // A small tree — every test's — is checked whole, so a change no
        // operation reported is caught too; a large one, where that would
        // cost the tree on every pass, is checked where operations landed
        // and a slice at a time below, so every object is checked within a
        // few passes while a pass's work stays bounded.
        if self.objects.len() <= 1_000 {
            for expected in snapshot.nodes() {
                match self.objects.get(&expected.id) {
                    None => problems.push(format!("#{} was never created", name(expected.id))),
                    Some(applied) => {
                        let stale = stale_fields(applied, expected);
                        if !stale.is_empty() {
                            problems.push(format!("#{} is stale in {stale:?}", name(expected.id)));
                        }
                    }
                }
                lists.insert(expected.id);
            }
            for id in self.objects.keys().filter(|id| !snapshot.contains(**id)) {
                problems.push(format!("#{} was never destroyed", name(*id)));
            }
        } else {
            const SAMPLE: usize = 256;
            if self.objects.len() != snapshot.len() {
                problems.push(format!(
                    "{} objects realize {} nodes: one was never created or destroyed",
                    self.objects.len(),
                    snapshot.len()
                ));
            }
            // A cycle walks the tree from its roots, SAMPLE entries a pass —
            // an object's fields, or one of its children in order, which is
            // when it meets that child — so it takes (objects + children) /
            // SAMPLE + 1 passes. What changes meanwhile, the operations
            // check; an object that slips past the walk as its siblings
            // shift is met by the next one. A wide list's children are
            // compared a slice a pass, not all in the pass that met it
            // (U20b re-review 5), and no pass copies the map to begin a
            // cycle (re-review 6): no pass costs the tree.
            let mut cycle = self.shadow_sample.borrow_mut();
            let mut list = self.shadow_list.borrow_mut();
            if cycle.is_empty() && list.is_none() {
                cycle.extend(self.children.get(&None).into_iter().flatten().copied());
            }
            let mut budget = SAMPLE;
            while budget > 0 {
                if let Some((id, from)) = list.take() {
                    let applied = self.children.get(&Some(id)).map_or(&[][..], Vec::as_slice);
                    if !snapshot.contains(id) {
                        continue;
                    }
                    let wanted = snapshot.child_ids(id);
                    // The list may have shrunk since the last slice.
                    let from = from.min(applied.len());
                    let to = applied.len().min(from + budget);
                    rustnative_core::perf::visit(to - from);
                    cycle.extend_from_slice(&applied[from..to]);
                    if applied.len() != wanted.len() || applied[from..to] != wanted[from..to] {
                        problems.push(format!("#{} has its children out of order", name(id)));
                    } else if to < applied.len() {
                        *list = Some((id, to));
                    }
                    budget = budget.saturating_sub((to - from).max(1));
                    continue;
                }
                let Some(id) = cycle.pop() else { break };
                budget -= 1;
                let Some(applied) = self.objects.get(&id) else { continue };
                match snapshot.get(id) {
                    None => problems.push(format!("#{} was never destroyed", name(id))),
                    Some(expected) => {
                        let stale = stale_fields(applied, expected);
                        if !stale.is_empty() {
                            problems.push(format!("#{} is stale in {stale:?}", name(id)));
                        }
                        let parent = self.children.get(&Some(id)).is_some_and(|c| !c.is_empty())
                            || !snapshot.child_ids(id).is_empty();
                        *list = parent.then_some((id, 0));
                    }
                }
            }
        }
        for op in diff.operations() {
            let id = match op {
                TreeOp::Remove(node) => {
                    if self.objects.contains_key(&node.id) {
                        problems.push(format!("#{} was never destroyed", name(node.id)));
                    }
                    continue;
                }
                TreeOp::Insert(node) | TreeOp::Update(node) => node.id,
                TreeOp::Move { id, .. } => *id,
            };
            lists.insert(id);
            let Some(expected) = snapshot.get(id) else { continue };
            match self.objects.get(&id) {
                None => problems.push(format!("#{} was never created", name(id))),
                Some(applied) => {
                    let stale = stale_fields(applied, expected);
                    if !stale.is_empty() {
                        problems.push(format!("#{} is stale in {stale:?}", name(id)));
                    }
                }
            }
        }
        for id in lists.into_iter().filter(|id| snapshot.contains(*id)) {
            let applied = self.children.get(&Some(id)).map_or(&[][..], Vec::as_slice);
            let wanted: Vec<NodeId> = snapshot.children_of(id).map(|c| c.id).collect();
            if applied != wanted.as_slice() {
                problems.push(format!("#{} has its children out of order", name(id)));
            }
        }
        assert!(
            problems.is_empty(),
            "the realized objects differ from the snapshot they realize; a diff operation is \
             missing (L4.1):\n  {}",
            problems.join("\n  ")
        );
    }

    /// What the last realization changed of what nodes declare transitions
    /// for, and the nodes it removed.
    pub(crate) fn take_changes(&mut self) -> (Vec<Change>, Vec<NodeId>) {
        (std::mem::take(&mut self.changes), std::mem::take(&mut self.removed))
    }

    /// The nodes whose rectangle counts from elsewhere since this was last
    /// asked, and by how much that changed it.
    pub(crate) fn take_rebased(&mut self) -> HashMap<NodeId, Point> {
        std::mem::take(&mut self.rebased)
    }

    /// The realized node for `id`.
    #[must_use]
    pub fn get(&self, id: NodeId) -> Option<&RealizedNode> {
        self.nodes.get(&id)
    }

    /// Every realized node, in tree (preorder) order: a walk of the
    /// applied children, taken when asked and never by a render, so a
    /// render that inserts, moves, or removes a node costs what it touched
    /// (L3-F30).
    pub fn nodes(&self) -> impl Iterator<Item = &RealizedNode> {
        self.applied_order().into_iter().filter_map(|id| self.nodes.get(&id))
    }

    /// The accessibility tree assistive technology would see.
    #[must_use]
    pub fn accessibility(&self) -> &AccessibilityTree {
        &self.accessibility
    }

    /// The snapshot most recently realized.
    #[must_use]
    pub fn snapshot(&self) -> &TreeSnapshot {
        &self.snapshot
    }

    /// Creation and destruction counts.
    #[must_use]
    pub const fn stats(&self) -> RealizationStats {
        self.stats
    }

    /// The window's client size.
    #[must_use]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// Where Tab (`backwards` false) or Shift+Tab moves focus: core's rule
    /// ([`TreeSnapshot::next_focus`]), on from the focused node or from
    /// where it stood before it went.
    #[must_use]
    pub fn next_focus(&self, backwards: bool) -> Option<NodeId> {
        let in_view = |node: &TreeNode| self.in_view(node.id);
        self.snapshot.next_focus(&self.focus_place, backwards, |_| true, in_view)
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
        let in_view = |node: &TreeNode| self.in_view(node.id);
        let direction = self.placement.map(|(_, direction, _)| direction).unwrap_or_default();
        self.snapshot.next_in_group(focused, key, modifiers, direction, |_| true, in_view)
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

    /// The focused node, if any.
    #[must_use]
    pub const fn focused(&self) -> Option<NodeId> {
        self.focused
    }

    pub(crate) fn set_focused(&mut self, id: Option<NodeId>) {
        if let Some(previous) = self.focused.and_then(|id| self.nodes.get_mut(&id)) {
            previous.focused = false;
        }
        self.focused = id;
        self.focus_place.follow(&self.snapshot, id);
        if let Some(next) = id.and_then(|id| self.nodes.get_mut(&id)) {
            next.focused = true;
        }
    }

    pub(crate) fn set_native_value(&mut self, id: NodeId, value: String) {
        let masked = self.is_masked(id);
        if let Some(node) = self.nodes.get_mut(&id) {
            node.text = Some(if masked { TreeNode::marks(&value) } else { value.clone() });
        }
        self.native_values.insert(id, value);
    }

    /// Whether `id` is a masked field ([`rustnative_core::Node::masked`]).
    #[must_use]
    pub fn is_masked(&self, id: NodeId) -> bool {
        self.objects.get(&id).is_some_and(|object| object.masked)
    }

    /// The value a text field holds, a masked one's included: what the
    /// person's next keystroke edits.
    pub(crate) fn native_value(&self, id: NodeId) -> Option<&str> {
        self.native_values.get(&id).map(String::as_str)
    }

    /// Scrolls `id` to `offset` (clamped to its range) without a render —
    /// a native viewport change, as `PLAN.md` 2.10 requires. Returns the
    /// offset actually applied.
    pub(crate) fn scroll_to(&mut self, id: NodeId, offset: ScrollOffset) -> ScrollOffset {
        let range = self.nodes.get(&id).map(|node| node.scroll_range).unwrap_or_default();
        let clamped = offset.within(range);
        self.scroll.insert(id, clamped);
        let Some(node) = self.nodes.get_mut(&id) else { return clamped };
        if node.scroll == clamped {
            return clamped;
        }
        node.scroll = clamped;
        // What the viewport holds moved: every descendant's window and
        // visible rectangles follow, as a host's do, so hit testing and a
        // node's centre answer for where it is now — not where it was
        // before the scroll (Task 3.11 step 3 found them stale).
        if let Some((_, direction, safe_area)) = self.placement {
            let mut level = self.children.get(&Some(id)).cloned().unwrap_or_default();
            while !level.is_empty() {
                let mut next = Vec::new();
                for child in level {
                    if self.realize_node(child, direction, safe_area) {
                        next.extend(self.children.get(&Some(child)).into_iter().flatten().copied());
                    }
                }
                level = next;
            }
        }
        clamped
    }

    /// Scrolls the containers around `id` so that it is seen, as a host does
    /// when the focus moves to it by anything but the pointer
    /// ([`rustnative_core::scroll_into_view`]). Returns whether one moved.
    pub(crate) fn reveal(&mut self, id: NodeId) -> bool {
        let Some(node) = self.nodes.get(&id) else { return false };
        let (target, mut within, mut parent) = (node.window_rect, id, node.parent);
        let mut around = Vec::new();
        while let Some(node) = parent.and_then(|parent| self.nodes.get(&parent)) {
            let overflow =
                self.objects.get(&node.id).and_then(TreeNode::overflow).unwrap_or_default();
            let beyond = index_of(&self.snapshot, within)
                .map_or((0, 0), |index| self.lists.beyond(node.id, index, node.origin));
            let port = ScrollPort {
                viewport: node.window_rect,
                direction: node.direction,
                offset: node.scroll,
                beyond,
                range: node.scroll_range,
                overflow,
            };
            around.push((node.id, port));
            (within, parent) = (node.id, node.parent);
        }
        let offsets = scroll_into_view(target, around.iter().map(|(_, port)| *port));
        let mut moved = false;
        for ((id, port), offset) in around.into_iter().zip(offsets) {
            if offset != port.offset {
                self.scroll_to(id, offset);
                moved = true;
            }
        }
        moved
    }

    /// The keyboard traversal order: focusable, enabled, shown nodes in tree
    /// order, one for the radio buttons of a container — the order Tab visits
    /// on every host this framework targets ([`TreeSnapshot::tab_order`]).
    #[must_use]
    pub fn tab_order(&self) -> Vec<NodeId> {
        self.snapshot.tab_order(|_| true, |node| self.in_view(node.id))
    }

    /// The deepest interactable node under `point`, in window coordinates.
    #[must_use]
    pub fn hit_test(&self, point: Point) -> Option<NodeId> {
        self.nodes()
            .filter(|node| !node.hidden && contains(node.visible_rect, point))
            .last()
            .map(|node| node.id)
    }

    /// Each virtual list's visible range that changed since it was last
    /// reported, from where it is scrolled and how large it is.
    pub(crate) fn range_changes(&mut self) -> Vec<(NodeId, VirtualRange)> {
        let Self { lists, nodes, .. } = self;
        lists.update_ranges(
            |id| nodes.get(&id).map(|node| node.rect),
            |id| nodes.get(&id).map(|node| node.scroll).unwrap_or_default(),
        );
        lists.take_changes()
    }

    /// The range of item indices a virtual list currently realizes.
    #[must_use]
    pub fn realized_range(&self, list: NodeId) -> VirtualRange {
        let indices: Vec<usize> = self
            .get(list)
            .map(|node| {
                node.children.iter().filter_map(|child| self.get(*child)?.item_index).collect()
            })
            .unwrap_or_default();
        match (indices.iter().min(), indices.iter().max()) {
            (Some(&first), Some(&final_index)) => {
                VirtualRange { first, last_exclusive: final_index + 1 }
            }
            _ => VirtualRange::EMPTY,
        }
    }

    /// A stable, human-readable description of the realized tree — the
    /// content of a golden file.
    #[must_use]
    pub fn describe(&self) -> String {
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
            if let Some(text) = &node.text {
                let _ = write!(out, " {text:?}");
            }
            if self.is_masked(node.id) {
                out.push_str(" masked");
            }
            let rect = node.rect;
            let _ = write!(out, " [{},{} {}x{}]", rect.x, rect.y, rect.width, rect.height);
            let role = node.accessibility.role();
            if role != default_role(node.kind) {
                let _ = write!(out, " role={role:?}");
            }
            if let Some(name) = &node.name {
                if node.text.as_ref() != Some(name) {
                    let _ = write!(out, " name={name:?}");
                }
            }
            if let Some(tabs) = &node.tabs {
                let _ = write!(out, " tabs={:?} selected={}", tabs.labels(), tabs.selected());
            }
            if let Some(control) = &node.control {
                let _ = write!(out, " control={}", control_summary(control));
            }
            for (flag, set) in
                [("disabled", node.disabled), ("hidden", node.hidden), ("focused", node.focused)]
            {
                if set {
                    let _ = write!(out, " {flag}");
                }
            }
            if node.scroll != ScrollOffset::default() {
                let _ = write!(out, " scroll={},{}", node.scroll.x, node.scroll.y);
            }
            out.push('\n');
        }
        out
    }
}

/// A control's state in a golden: its kind and what it shows, not its
/// pixels.
fn control_summary(control: &rustnative_core::Control) -> String {
    use rustnative_core::Control;
    match control {
        Control::Image { image } => format!("Image {}x{}", image.width(), image.height()),
        other => format!("{other:?}"),
    }
}

fn default_role(kind: NodeKind) -> AccessibilityRole {
    match kind {
        NodeKind::Label => AccessibilityRole::Label,
        NodeKind::Button => AccessibilityRole::Button,
        NodeKind::TextInput => AccessibilityRole::TextInput,
        NodeKind::Canvas => AccessibilityRole::Canvas,
        NodeKind::TabBar => AccessibilityRole::TabList,
        _ => AccessibilityRole::Group,
    }
}

fn contains(rect: Rect, point: Point) -> bool {
    point.x >= rect.x
        && point.y >= rect.y
        && point.x < rect.x.saturating_add(rect.width)
        && point.y < rect.y.saturating_add(rect.height)
}

/// The fields of `applied` that differ from `expected`, by name. Position
/// among siblings is left out: an object's place is its parent's child
/// order, which the shadow compares on its own. Destructured exhaustively,
/// so a new [`TreeNode`] field does not compile until it is compared.
#[cfg(debug_assertions)]
fn stale_fields(applied: &TreeNode, expected: &TreeNode) -> Vec<&'static str> {
    let TreeNode {
        id,
        kind,
        parent,
        index: _,
        text,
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
        masked,
    } = expected;
    let mut stale = Vec::new();
    macro_rules! compare {
        ($($field:ident),*) => {
            $(if applied.$field != *$field {
                stale.push(stringify!($field));
            })*
        };
    }
    compare!(
        id,
        kind,
        parent,
        text,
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
        masked
    );
    stale
}

#[cfg(test)]
#[cfg(debug_assertions)]
mod shadow_tests {
    use rustnative_core::{EdgeInsets, LayoutDirection, Node, Size, Theme};

    use super::HeadlessTree;
    use crate::measure::HeadlessMeasurer;

    /// A large tree's shadow samples it a slice at a time: an object no
    /// operation touched, gone stale, is still caught within a few passes.
    #[test]
    fn the_shadow_samples_a_large_tree_whole_within_a_few_passes() {
        let view = Node::column(
            "root",
            (0..2_000).map(|index| Node::label(format!("l{index}"), format!("{index}"))),
        );
        let mut tree = HeadlessTree::default();
        let realize = |tree: &mut HeadlessTree| {
            tree.realize(
                &view,
                &Theme::default(),
                Size::new(400, 300),
                HeadlessMeasurer::new(),
                LayoutDirection::Ltr,
                EdgeInsets::default(),
            );
        };
        realize(&mut tree);
        let stale = *tree.objects.keys().next().expect("an object");
        if let Some(object) = tree.objects.get_mut(&stale) {
            object.text = Some("not what the snapshot says".to_owned());
        }
        // The cycle running when it went stale, then a whole one: each
        // object and each child of the root is an entry.
        let caught = (0..2 * ((2_001 + 2_000) / 256 + 1)).any(|_| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| realize(&mut tree))).is_err()
        });
        assert!(caught, "a stale object no operation touched went unnoticed");
    }

    /// The same under churn: each pass inserts and removes labels, which
    /// can reorder the map, and the stale object is still reached within a
    /// cycle of the objects there were when it began.
    #[test]
    fn the_shadow_samples_a_churning_tree_whole_within_a_few_passes() {
        let view = |pass: usize| {
            Node::column(
                "root",
                (0..2_000)
                    .map(|index| format!("l{index}"))
                    .chain((0..64).map(|index| format!("churn{pass}-{index}")))
                    .map(|key| Node::label(key.clone(), key)),
            )
        };
        let mut tree = HeadlessTree::default();
        let realize = |tree: &mut HeadlessTree, pass: usize| {
            tree.realize(
                &view(pass),
                &Theme::default(),
                Size::new(400, 300),
                HeadlessMeasurer::new(),
                LayoutDirection::Ltr,
                EdgeInsets::default(),
            );
        };
        realize(&mut tree, 0);
        let stale = *tree
            .objects
            .keys()
            .find(|id| id.local_key().as_deref() == Some("l1999"))
            .expect("l1999");
        if let Some(object) = tree.objects.get_mut(&stale) {
            object.text = Some("not what the snapshot says".to_owned());
        }
        // The cycle running when it went stale, then a whole one.
        let caught = (1..=2 * ((2_065 + 2_064) / 256 + 1)).any(|pass| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| realize(&mut tree, pass)))
                .is_err()
        });
        assert!(caught, "a stale object no operation touched went unnoticed under churn");
    }
}

#[cfg(test)]
mod apply_tests {
    use rustnative_core::{Node, NodeId, perf};

    use super::HeadlessTree;

    /// Two lists beside each other, of these rows.
    fn lists(first: impl Iterator<Item = usize>, second: impl Iterator<Item = usize>) -> Node {
        let row = |at: usize| Node::label(format!("r{at}"), "x");
        let first = Node::column("first", first.map(row).collect::<Vec<_>>());
        let second = Node::column("second", second.map(row).collect::<Vec<_>>());
        Node::column("root", [first, second])
    }

    /// L3-F30: each row that left searched its parent's list, so clearing one
    /// of 10 000 rows took fifty million steps.
    #[test]
    fn rows_that_leave_or_move_are_each_visited_a_few_times() {
        let none = || 0..0;
        for rows in [1_000, 10_000] {
            for (what, next) in [
                ("cleared", lists(none(), none())),
                ("every second one gone", lists((0..rows).step_by(2), none())),
                ("turned round", lists((0..rows).rev(), none())),
                ("in the other list", lists(none(), 0..rows)),
            ] {
                let mut tree = HeadlessTree::default();
                let mut show = |view: &Node| {
                    let diff = tree.snapshot.update(view, None).expect("a tree");
                    let _earlier = perf::take_visits();
                    tree.apply(&diff);
                    perf::take_visits()
                };
                show(&lists(0..rows, none()));
                let visits = show(&next);
                assert!(visits <= 4 * rows, "{what}: {visits} visits for {rows} rows");
                for list in ["first", "second"] {
                    let list = NodeId::from_key(list);
                    let shown = tree.children.get(&Some(list)).cloned().unwrap_or_default();
                    assert_eq!(shown, tree.snapshot.child_ids(list), "{what}");
                }
            }
        }
    }
}
