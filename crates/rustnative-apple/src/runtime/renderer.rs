//! The renderer: applies a `TreeDiff` to a toolkit's views, then lays the
//! window out with the portable engine and places every view.
//!
//! Every view that will exist this frame exists before any is placed:
//!
//! ```text
//! render(root)
//!   ├─ snapshot the declarative tree, resolving theme styles
//!   ├─ diff against the previous snapshot
//!   ├─ apply each operation   → Toolkit::{create, update, paint}
//!   ├─ put each touched container's children in declarative order
//!   └─ if the diff touched geometry, relayout
//!         ├─ run the platform-independent layout engine
//!         ├─ mirror right-to-left containers
//!         └─ place every view in its container
//! ```

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rustnative_core::layout::Directions;
use rustnative_core::virtualization::{index_of, item_at};
use rustnative_core::{
    AnimatedOverrides, Control, LayoutCache, LayoutDirection, LayoutEngine, LayoutResult,
    MatchedGeometry, Node, NodeId, NodeKind, Overflow, Point, Rect, ScrollOffset, Size, Theme,
    TransitionRequest, TreeNode, TreeOp, TreeSnapshot, VirtualLists, VirtualRange, WindowId,
};

use super::accessibility::AccessibilityState;
use super::{Objects, Painted, Toolkit};
use crate::Error;

/// Reconciles one window's views against the framework's tree.
pub struct Renderer<T: Toolkit> {
    pub(super) toolkit: Rc<T>,
    window: WindowId,
    /// What realizes each node of the window.
    pub objects: Objects<T>,
    /// The tree that is realized, and what the next render is compared with.
    pub snapshot: TreeSnapshot,
    /// Each node's rectangle in its parent as the engine computed it: before
    /// right-to-left mirroring.
    layout: HashMap<NodeId, Rect>,
    /// What each view was placed at (mirrored), before animation.
    pub(super) placed: HashMap<NodeId, Rect>,
    /// Where each virtual list's items are placed from
    /// (`LayoutResult::origin`).
    origins: HashMap<NodeId, ScrollOffset>,
    /// Where a container whose view was replaced was scrolled to.
    scrolled: HashMap<NodeId, ScrollOffset>,
    layout_cache: LayoutCache,
    pub(super) theme: Theme,
    /// The system's own look: see [`Painted::baseline`].
    baseline: Theme,
    direction: LayoutDirection,
    directions: Directions,
    restyle_all: bool,
    pub(super) accessibility: AccessibilityState,
    /// Values animations have reached, over the tree's.
    pub(super) animated: AnimatedOverrides,
    /// Transitions found, waiting for the window's timeline.
    pub(super) pending_transitions: Vec<TransitionRequest>,
    /// Nodes removed, whose animations are over.
    pub(super) removed_nodes: Vec<NodeId>,
    /// Nodes whose rectangle counts from elsewhere, and by how much that
    /// changed it: their list's origin moved.
    pub(super) rebased: Vec<(NodeId, Point)>,
    /// Nodes arriving in place of one with the same shared identity.
    pub(super) matched: Vec<MatchedGeometry>,
    /// Every virtual list's extents and visible range.
    pub virtual_lists: VirtualLists,
    /// Objects a virtual list's removed rows left, for the rows this same
    /// render inserts: by the container they are in and their kind.
    pool: HashMap<(usize, NodeKind), Vec<T::Object>>,
}

impl<T: Toolkit> std::fmt::Debug for Renderer<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renderer").field("objects", &self.objects.len()).finish_non_exhaustive()
    }
}

impl<T: Toolkit> Renderer<T> {
    pub(super) fn new(toolkit: Rc<T>, window: WindowId, baseline: Theme) -> Self {
        Self {
            toolkit,
            window,
            objects: Objects::default(),
            snapshot: TreeSnapshot::default(),
            layout: HashMap::new(),
            placed: HashMap::new(),
            origins: HashMap::new(),
            scrolled: HashMap::new(),
            layout_cache: LayoutCache::default(),
            theme: Theme::default(),
            baseline,
            direction: LayoutDirection::Ltr,
            directions: Directions::default(),
            restyle_all: false,
            accessibility: AccessibilityState::default(),
            animated: AnimatedOverrides::default(),
            pending_transitions: Vec::new(),
            removed_nodes: Vec::new(),
            rebased: Vec::new(),
            matched: Vec::new(),
            virtual_lists: VirtualLists::default(),
            pool: HashMap::new(),
        }
    }

    /// Every laid-out node's rectangle in its parent, before mirroring.
    #[must_use]
    pub const fn layout_rects(&self) -> &HashMap<NodeId, Rect> {
        &self.layout
    }

    /// Every node's rectangle in its parent as placed.
    #[must_use]
    pub const fn placed_rects(&self) -> &HashMap<NodeId, Rect> {
        &self.placed
    }

    /// A node's laid-out size, if it has been laid out.
    #[must_use]
    pub fn layout_size(&self, id: NodeId) -> Option<Size> {
        self.layout.get(&id).map(|rect| rect.size())
    }

    /// Has every node styled and measured again by the next render.
    pub fn restyle_all(&mut self) {
        self.restyle_all = true;
    }

    /// Takes the theme that stands for the system's own look.
    pub(super) fn set_baseline(&mut self, baseline: Theme) {
        self.baseline = baseline;
        self.restyle_all = true;
    }

    /// Reconciles the views against `root`, then relayouts if the change
    /// could have moved anything. Returns whether it did.
    pub(super) fn render(
        &mut self,
        root: &Node,
        theme: &Theme,
        direction: LayoutDirection,
        window_root: &T::Container,
        size: Size,
    ) -> Result<bool, Error> {
        // Which item each list is scrolled to, while the tree that answers it
        // is still on screen.
        if !self.virtual_lists.is_empty() {
            let Self { virtual_lists, snapshot, objects, toolkit, origins, .. } = self;
            virtual_lists.capture_anchors(
                |id| scroll_offset(&**toolkit, objects, origins, id),
                |list, index| item_at(snapshot, list, index),
            );
        }
        // On an error the snapshot stays as it was.
        let diff = self.snapshot.update(root, Some(theme))?;
        self.layout_cache.absorb(&self.snapshot, &diff);
        self.directions.note(&diff);
        if !diff.invalidates_layout() {
            self.virtual_lists.forget_anchors();
        }
        // Before the operations: a transition starts from what is on screen.
        self.matched = rustnative_core::matched_geometry_of(&diff, &self.placed, &self.snapshot);
        self.pending_transitions.extend(self.animated.appearance_changes(&diff));
        let theme_changed = &self.theme != theme;
        if theme_changed {
            self.theme = theme.clone();
        }
        let direction_changed = std::mem::replace(&mut self.direction, direction) != direction;
        let restyle_all = std::mem::take(&mut self.restyle_all) || theme_changed;
        if restyle_all {
            // Fonts or the theme changed: what was measured no longer holds.
            self.toolkit.forget_measurements();
        }

        let mut touched: HashSet<Option<NodeId>> = HashSet::new();
        let (mut replaced, mut moved) = (false, false);
        let focus = self.toolkit.focus(window_root);
        let focused = focus.as_ref().and_then(|it| self.toolkit.focus_node(it, &self.objects));
        for operation in diff.operations() {
            rustnative_core::perf::visit(1);
            match operation {
                TreeOp::Insert(node) => {
                    touched.insert(node.parent);
                    if !self.reuse(node, window_root) {
                        self.insert(node, window_root)?;
                    }
                }
                TreeOp::Update(node) => {
                    let Some(object) = self.objects.get(node.id) else { continue };
                    if self.toolkit.needs_replacement(object, node) {
                        touched.insert(node.parent);
                        self.replace(node, window_root)?;
                        replaced = true;
                    } else {
                        self.toolkit.update(object, node);
                        self.paint(node);
                    }
                }
                TreeOp::Move { id, parent, .. } => {
                    touched.insert(*parent);
                    touched.insert(diff.previous(*id).and_then(|node| node.parent));
                    self.reparent(*id, *parent, window_root);
                    moved = true;
                }
                TreeOp::Remove(node) => {
                    // What stays but leaves a container that goes is put
                    // where it belongs at its own operation, the last.
                    touched.insert(node.parent);
                    // A view with the keyboard is no other row's to have.
                    if focused != Some(node.id) && is_virtual_item(&self.snapshot, node) {
                        self.park(node, window_root);
                    } else {
                        self.remove(node.id);
                    }
                }
            }
        }
        // What no row took back is gone with the render.
        for object in std::mem::take(&mut self.pool).into_values().flatten() {
            self.toolkit.detach(&object);
            self.objects.destroyed += 1;
        }
        self.virtual_lists.sync_changes(&diff);
        if restyle_all {
            for node in self.snapshot.nodes().cloned().collect::<Vec<_>>() {
                self.paint(&node);
            }
        }
        for parent in touched {
            self.reorder(parent, window_root);
        }
        if let (Some(focus), Some(node), true) = (focus, focused, moved || replaced) {
            self.toolkit.restore_focus(window_root, focus, node, &self.objects);
        }
        self.accessibility.commit(
            &*self.toolkit,
            &self.snapshot,
            &diff,
            &self.objects,
            self.window,
        );
        let relayout = diff.invalidates_layout() || replaced || direction_changed || restyle_all;
        if relayout {
            self.relayout(size);
        }
        Ok(relayout)
    }

    /// Where the views of `parent`'s children go.
    pub(super) fn content_of(&self, parent: Option<NodeId>, root: &T::Container) -> T::Container {
        parent
            .and_then(|parent| self.objects.get(parent))
            .and_then(|object| self.toolkit.container(object))
            .unwrap_or_else(|| root.clone())
    }

    /// Keeps a removed row's object for a row this render inserts into the
    /// same list, if the toolkit can give it another node.
    fn park(&mut self, node: &TreeNode, root: &T::Container) {
        if !self.objects.get(node.id).is_some_and(|object| self.toolkit.is_reusable(object)) {
            self.remove(node.id);
            return;
        }
        let container = self.toolkit.container_key(&self.content_of(node.parent, root));
        // Not destroyed: the census counts it if no row takes it.
        let object = self.objects.take(node.id);
        self.forget(node.id);
        if let Some(object) = object {
            self.pool.entry((container, slot(node.kind))).or_default().push(object);
        }
    }

    /// Realizes `node` on a parked object of the same shape in the same list,
    /// if there is one, which is given everything that is the node's.
    fn reuse(&mut self, node: &TreeNode, root: &T::Container) -> bool {
        if self.pool.is_empty() || node.foreign.is_some() || !is_virtual_item(&self.snapshot, node)
        {
            return false;
        }
        let container = self.toolkit.container_key(&self.content_of(node.parent, root));
        let Some(parked) = self.pool.get_mut(&(container, slot(node.kind))) else { return false };
        let toolkit = &self.toolkit;
        let Some(index) = parked.iter().position(|object| !toolkit.needs_replacement(object, node))
        else {
            return false;
        };
        let object = parked.swap_remove(index);
        toolkit.update(&object, node);
        self.objects.adopt(node.id, object);
        self.paint(node);
        true
    }

    fn insert(&mut self, node: &TreeNode, root: &T::Container) -> Result<(), Error> {
        let object = self.toolkit.create(node, self.window)?;
        self.toolkit.attach(&self.content_of(node.parent, root), &object);
        self.objects.insert(node.id, object);
        self.paint(node);
        Ok(())
    }

    /// Replaces a node's object with a new one of the right kind, moving its
    /// children's into the new container.
    fn replace(&mut self, node: &TreeNode, root: &T::Container) -> Result<(), Error> {
        let children: Vec<NodeId> =
            self.snapshot.children_of(node.id).map(|child| child.id).collect();
        // What goes on scrolling stays where it was.
        let scrolled = self.scroll_offset(node.id);
        if let Some(old) = self.objects.remove(node.id) {
            self.toolkit.detach(&old);
        }
        self.insert(node, root)?;
        if scrolls(node) && scrolled != ScrollOffset::default() {
            self.scrolled.insert(node.id, scrolled);
        }
        let content = self.content_of(Some(node.id), root);
        for child in children {
            if let Some(object) = self.objects.get(child) {
                self.toolkit.detach(object);
                self.toolkit.attach(&content, object);
            }
        }
        // Told its direction and placed again, with what went into it.
        self.accessibility.renewed(node.id);
        self.directions.replaced(&self.snapshot, node.id);
        self.placed.remove(&node.id);
        Ok(())
    }

    fn reparent(&mut self, id: NodeId, parent: Option<NodeId>, root: &T::Container) {
        let content = self.content_of(parent, root);
        if let Some(object) = self.objects.get(id)
            && !self.toolkit.is_in(&content, object)
        {
            self.toolkit.detach(object);
            self.toolkit.attach(&content, object);
            self.placed.remove(&id);
        }
    }

    fn remove(&mut self, id: NodeId) {
        if let Some(object) = self.objects.remove(id) {
            self.toolkit.detach(&object);
        }
        self.forget(id);
    }

    /// Forgets what is known of a node that is gone.
    fn forget(&mut self, id: NodeId) {
        self.layout.remove(&id);
        self.origins.remove(&id);
        self.scrolled.remove(&id);
        self.placed.remove(&id);
        self.animated.forget(id);
        self.removed_nodes.push(id);
    }

    /// Puts a container's children in declarative order, which is also the
    /// order assistive technology goes through them in.
    fn reorder(&self, parent: Option<NodeId>, root: &T::Container) {
        let content = self.content_of(parent, root);
        let mut children: Vec<&TreeNode> = match parent {
            Some(parent) => self.snapshot.children_of(parent).collect(),
            None => self.snapshot.root().into_iter().collect(),
        };
        children.sort_by_key(|node| node.index);
        let objects: Vec<&T::Object> = children
            .into_iter()
            .filter_map(|node| self.objects.get(node.id))
            .filter(|object| self.toolkit.is_in(&content, object))
            .collect();
        self.toolkit.arrange(&content, &objects);
    }

    /// Realizes a node's style, visibility, sensitivity, and opacity, with
    /// the values animations have reached.
    pub(super) fn paint(&mut self, node: &TreeNode) {
        let animated = self.animated.get(node.id);
        let Some(object) = self.objects.get_mut(node.id) else { return };
        self.toolkit.paint(
            object,
            node,
            Painted {
                theme: &self.theme,
                baseline: &self.baseline,
                opacity: animated.opacity.unwrap_or(node.opacity),
                foreground: animated.foreground,
                background: animated.background,
            },
        );
    }

    /// Lays the window out at `size` and places the views whose geometry the
    /// pass may have changed, and those whose direction changed.
    pub(super) fn relayout(&mut self, size: Size) {
        let changed = self.lay_out(size);
        let turned = self.directions.settle(&self.snapshot, self.direction);
        let ids = self.to_place(&changed, turned.into_iter().map(|(id, _)| id));
        let output = self.layout_cache.result();
        for id in &changed {
            rustnative_core::perf::visit(1);
            match output.rects.get(id) {
                Some(rect) => self.layout.insert(*id, *rect),
                None => self.layout.remove(id),
            };
            if !self.snapshot.contains(*id) {
                self.placed.remove(id);
            }
        }
        let physical: HashMap<NodeId, Rect> = ids
            .iter()
            .filter_map(|id| {
                output.physical_rect(&self.snapshot, self.direction, *id).map(|rect| (*id, rect))
            })
            .collect();
        // How far each container is scrolled from its start is read before
        // anything about it changes, and said again once it has.
        let mut kept: HashMap<NodeId, ScrollOffset> = HashMap::new();
        for id in &ids {
            if self.snapshot.get(*id).is_some_and(scrolls) {
                let now = self.scroll_offset(*id);
                kept.insert(*id, self.scrolled.remove(id).unwrap_or(now));
            }
        }
        let mut rebased = HashMap::new();
        for id in &ids {
            let origin = output.origin(*id);
            let before = self.origins.get(id).copied().unwrap_or_default();
            if before != origin {
                self.origins.insert(*id, origin);
                let direction = LayoutResult::direction_of(&self.snapshot, self.direction, *id);
                rebased.insert(*id, origin.physical_shift(before, direction));
            }
        }
        self.collect_geometry_transitions(&physical, &rebased);
        for id in &ids {
            rustnative_core::perf::visit(1);
            let Some(object) = self.objects.get(*id) else { continue };
            // The engine mirrors where views go; the toolkit, what is drawn
            // in each.
            let direction = LayoutResult::direction_of(&self.snapshot, self.direction, *id);
            self.toolkit.turn(object, direction);
            let Some(rect) = physical.get(id).copied() else { continue };
            self.placed.insert(*id, rect);
            self.place_node(*id);
            if let Some(offset) = kept.get(id) {
                let output = self.layout_cache.result();
                let content = output.host_size(*id, output.origin(*id));
                let shown = rect.size();
                let Some(object) = self.objects.get(*id) else { continue };
                self.toolkit.set_content(
                    object,
                    Size::new(content.width.max(shown.width), content.height.max(shown.height)),
                );
                self.scroll_to(*id, *offset);
            }
        }
        if !self.virtual_lists.is_empty() {
            self.resolve_anchors();
            self.update_visible_ranges();
        }
    }

    /// The nodes to place after a layout that `changed` these, and with those
    /// that `turned` round.
    fn to_place(
        &self,
        changed: &HashSet<NodeId>,
        turned: impl Iterator<Item = NodeId>,
    ) -> Vec<NodeId> {
        if self.placed.is_empty() || changed.len() >= self.snapshot.len() {
            return self.snapshot.nodes().map(|node| node.id).collect();
        }
        // Mirrored, a child's place depends on its parent's width, so the
        // children of a node laid out again are placed again too.
        let children = changed
            .iter()
            .filter(|id| LayoutResult::direction_of(&self.snapshot, self.direction, **id).is_rtl())
            .flat_map(|id| self.snapshot.children_of(*id).map(|child| child.id));
        let mut ids: Vec<NodeId> = changed.iter().copied().chain(children).chain(turned).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Runs layout, and once more if measuring a virtual list's realized
    /// items moved any of its offsets. Returns the nodes the passes laid out
    /// or removed.
    fn lay_out(&mut self, size: Size) -> HashSet<NodeId> {
        let Self { toolkit, layout_cache, snapshot, virtual_lists, .. } = self;
        let measurer = toolkit.measurer();
        let engine = LayoutEngine;
        // Every diff was absorbed as it was applied, so none here.
        engine.relayout(layout_cache, snapshot, size, &measurer, virtual_lists.extents(), None);
        let mut changed = layout_cache.changed().clone();
        let items = layout_cache.result().measured_items.clone();
        if virtual_lists.record(&items) {
            let extents = virtual_lists.extents();
            engine.relayout(layout_cache, snapshot, size, &measurer, extents, None);
            changed.extend(layout_cache.changed().iter().copied());
        }
        changed
    }

    /// Places one node's view at its laid-out rectangle, with whatever is
    /// animating its geometry applied.
    pub(super) fn place_node(&self, id: NodeId) {
        let Some(rect) = self.placed.get(&id).copied() else { return };
        let Some(node) = self.snapshot.get(id) else { return };
        let Some(object) = self.objects.get(id) else { return };
        let mut rect = self.animated.rect_for(id, rect);
        // Right to left, a container's content starts at the right end of
        // what it scrolls.
        if let Some(parent) = node.parent
            && self.snapshot.get(parent).is_some_and(scrolls)
        {
            let direction = LayoutResult::direction_of(&self.snapshot, self.direction, parent);
            let inset = self.layout_cache.result().host_inset(parent, direction);
            rect.x = rect.x.saturating_add(inset);
        }
        self.toolkit.place(object, rect);
    }

    /// How far the content of `id` is scrolled from its start.
    #[must_use]
    pub fn scroll_offset(&self, id: NodeId) -> ScrollOffset {
        scroll_offset(&*self.toolkit, &self.objects, &self.origins, id)
    }

    /// Scrolls the content of `id` to `offset` from its start.
    pub fn scroll_to(&self, id: NodeId, offset: ScrollOffset) {
        let origin = self.origins.get(&id).copied().unwrap_or_default();
        let held =
            ScrollOffset::new(offset.x.saturating_sub(origin.x), offset.y.saturating_sub(origin.y));
        if let Some(object) = self.objects.get(id) {
            self.toolkit.scroll_to(object, held);
        }
    }

    /// Scrolls each virtual list back to its anchored item: an insertion
    /// above the viewport grows the list upward instead of sliding what the
    /// person looks at.
    fn resolve_anchors(&mut self) {
        let Self { virtual_lists, snapshot, .. } = self;
        let offsets = virtual_lists.resolve_anchors(|node| index_of(snapshot, node));
        for (id, offset) in offsets {
            self.scroll_to(id, offset);
        }
    }

    /// Recomputes every virtual list's visible range from where it is now
    /// scrolled; changes wait in [`Self::take_range_changes`].
    pub(super) fn update_visible_ranges(&mut self) {
        let Self { virtual_lists, layout, objects, toolkit, origins, .. } = self;
        virtual_lists.update_ranges(
            |id| layout.get(&id).copied(),
            |id| scroll_offset(&**toolkit, objects, origins, id),
        );
    }

    /// Whether the virtual lists `id` is in show it.
    #[must_use]
    pub fn in_view(&self, id: NodeId) -> bool {
        self.virtual_lists.shows(
            &self.snapshot,
            id,
            |list| self.layout.get(&list).copied(),
            |list| self.scroll_offset(list),
        )
    }

    /// Virtual lists that need a different window of items.
    pub(super) fn take_range_changes(&mut self) -> Vec<(NodeId, VirtualRange)> {
        self.virtual_lists.take_changes()
    }

    /// Has the view of `id` show what its node says, after a person changed
    /// it and the component may have decided otherwise.
    pub(super) fn show_again(&self, id: NodeId) {
        let Some(node) = self.snapshot.get(id) else { return };
        let show = |node: &TreeNode| {
            if let Some(object) = self.objects.get(node.id) {
                self.toolkit.update(object, node);
            }
        };
        show(node);
        // Choosing a radio button took the choice from another.
        if let Some(parent) = node.parent.filter(|_| is_radio(node)) {
            self.snapshot.children_of(parent).filter(|other| is_radio(other)).for_each(show);
        }
    }

    /// Lets go of every view.
    pub(super) fn release(&mut self) {
        let ids: Vec<NodeId> = self.objects.iter().map(|(id, _)| id).collect();
        for id in ids {
            self.remove(id);
        }
        self.snapshot = TreeSnapshot::default();
        self.layout_cache.clear();
        self.accessibility.release();
    }
}

fn scroll_offset<T: Toolkit>(
    toolkit: &T,
    objects: &Objects<T>,
    origins: &HashMap<NodeId, ScrollOffset>,
    id: NodeId,
) -> ScrollOffset {
    let origin = origins.get(&id).copied().unwrap_or_default();
    let held = objects.get(id).map(|object| toolkit.scroll_offset(object)).unwrap_or_default();
    ScrollOffset::new(origin.x.saturating_add(held.x), origin.y.saturating_add(held.y))
}

/// Which parked objects a node can take back: a row and a column are the same
/// view.
const fn slot(kind: NodeKind) -> NodeKind {
    match kind {
        NodeKind::Row => NodeKind::Column,
        other => other,
    }
}

/// What `node`, a container, does with content beyond its bounds; `None` for
/// any other node.
#[must_use]
pub fn overflow_of(node: &TreeNode) -> Option<Overflow> {
    match node.kind {
        NodeKind::Column => node.column_style.map(|style| style.overflow),
        NodeKind::Row => node.row_style.map(|style| style.overflow),
        _ => None,
    }
}

/// Whether `node` is a container that scrolls.
#[must_use]
pub fn scrolls(node: &TreeNode) -> bool {
    overflow_of(node) == Some(Overflow::Scroll)
}

/// Whether `node` is a radio button.
#[must_use]
pub const fn is_radio(node: &TreeNode) -> bool {
    matches!(node.control, Some(Control::Radio { .. }))
}

/// Whether `node` is inside a virtual list in `snapshot`, and so
/// interchangeable with the rows around it.
fn is_virtual_item(snapshot: &TreeSnapshot, node: &TreeNode) -> bool {
    let up = |id: NodeId| snapshot.get(id);
    std::iter::successors(node.parent.and_then(up), |node| node.parent.and_then(up))
        .any(|ancestor| ancestor.virtualization.is_some())
}
