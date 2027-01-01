//! The renderer: applies a `TreeDiff` to Android views, then lays the
//! window out with the portable engine and places every view.
//!
//! The phases are the Windows and Linux renderers', in the same order and
//! for the same reason — every view that will exist this frame exists
//! before any of them is placed:
//!
//! ```text
//! render(root)
//!   ├─ snapshot the declarative tree, resolving theme styles
//!   ├─ diff against the previous snapshot
//!   ├─ apply each operation   → controls / styling
//!   ├─ put each touched container's children in declarative order
//!   └─ if the diff touched geometry, relayout
//!         ├─ run the platform-independent layout engine (in dp)
//!         ├─ mirror right-to-left containers
//!         └─ place every view in its container (in device pixels)
//! ```
//!
//! The whole render runs with the views muted (`echo`), so nothing the
//! framework sets comes back as an event.

use std::collections::{HashMap, HashSet};

use rustnative_core::virtualization::{index_of, item_at};
use rustnative_core::{
    AnimatedOverrides, LayoutCache, LayoutDirection, LayoutEngine, LayoutResult, NodeId, NodeKind,
    Overflow, Point, Rect, ScrollOffset, ScrollPort, Size, SizeMode, Theme, TreeNode, TreeOp,
    TreeSnapshot, VirtualLists, VirtualRange, scroll_into_view,
};

use super::{HostObject, NativeRegistry, controls, detach};
use crate::Error;
use crate::echo::Muted;
use crate::jni_host::{Arg, Class, JavaRef, call_static};
use crate::measure::{AndroidMeasurer, Measurements};
use crate::scroll_view::ContentPlace;
use crate::styling::StyleSheet;
use crate::units::{moved_px, to_px};

/// Reconciles one window's views against the framework's tree.
pub(crate) struct Renderer {
    window: u64,
    /// The activity views are created in (their `Context`).
    activity: JavaRef,
    /// Every view this window owns.
    pub(crate) registry: NativeRegistry,
    /// The tree currently realized, and the baseline the next render diffs
    /// against.
    pub(crate) snapshot: TreeSnapshot,
    /// Each node's rectangle in its native parent, as the engine computed
    /// it (logical: dp, before right-to-left mirroring).
    layout: HashMap<NodeId, Rect>,
    /// What each view was placed at (physical dp), before animation.
    pub(crate) placed: HashMap<NodeId, Rect>,
    /// How large the last layout made each container's content view (dp).
    content_sizes: HashMap<NodeId, Size>,
    /// How each scroll container's content view lies in its content.
    contents: HashMap<NodeId, ContentPlace>,
    /// Where the next layout scrolls containers to, which count as scrolled
    /// there until then ([`Self::head_for`]).
    heading: HashMap<NodeId, ScrollOffset>,
    engine: LayoutEngine,
    /// What layout keeps between passes (L3-F30).
    layout_cache: LayoutCache,
    measurements: Measurements,
    pub(crate) styles: StyleSheet,
    pub(crate) theme: Theme,
    direction: LayoutDirection,
    /// Which views read the other way since they were last placed.
    directions: rustnative_core::layout::Directions,
    /// The safe area the views were last placed for: a change places every
    /// view again (L3-F30).
    placed_for: Option<rustnative_core::EdgeInsets>,
    /// The views were laid out at the size Android gave their activity. An
    /// activity is attached before it has one: what is laid out until then,
    /// at no size or at the last activity's, nobody sees.
    pub(crate) sized: bool,
    /// Set when every node must be restyled (a text-scale or density change).
    restyle_all: bool,
    /// What content stays clear of (`keys::SAFE_AREA`, dp): the system
    /// bars and cutout of an edge-to-edge window.
    pub(crate) safe_area: rustnative_core::EdgeInsets,
    pub(crate) density: f32,
    pub(crate) text_scale: f32,
    /// Per-frame animated values.
    pub(crate) animated: AnimatedOverrides,
    /// Every virtual list's extents and visible range.
    pub(crate) virtual_lists: VirtualLists,
    /// Views a virtual list's removed rows left, for the rows this same
    /// render inserts: keyed by the container's tag and the row's kind. Each
    /// was undressed of its row's state as it was parked, outside every
    /// mapper, and goes only to a node the same mappers apply to; one that a
    /// person can press, drag or type in is not here
    /// ([`controls::only_shows`]), nor one that the keyboard or a screen
    /// reader is in ([`controls::undress`]).
    pool: HashMap<(i32, i32), Vec<HostObject>>,
    /// Nodes removed this render, whose animations are over.
    pub(crate) removed_nodes: Vec<NodeId>,
    /// Nodes whose rectangle counts from elsewhere, and by how much that
    /// changed it: their list's origin moved.
    pub(crate) rebased: Vec<(NodeId, Point)>,
    /// Transitions found, waiting for the window's timeline.
    pub(crate) pending_transitions: Vec<rustnative_core::TransitionRequest>,
    /// Nodes arriving in place of one with the same shared identity.
    pub(crate) matched: Vec<rustnative_core::MatchedGeometry>,
    /// The portable accessibility model, applied to the views.
    pub(crate) accessibility: crate::accessibility::AccessibilityBridge,
    /// Surfaces taken from their nodes, which are still in the tree
    /// (`surface::withdraw`).
    withdrawn: HashSet<NodeId>,
    /// Views went into other containers since [`Self::leave_hidden`].
    moved: bool,
}

impl std::fmt::Debug for Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renderer").field("objects", &self.registry.len()).finish_non_exhaustive()
    }
}

impl Renderer {
    pub(crate) fn new(window: u64, activity: JavaRef, density: f32) -> Self {
        Self {
            window,
            activity,
            registry: NativeRegistry::default(),
            snapshot: TreeSnapshot::default(),
            layout: HashMap::new(),
            placed: HashMap::new(),
            content_sizes: HashMap::new(),
            contents: HashMap::new(),
            heading: HashMap::new(),
            engine: LayoutEngine,
            layout_cache: LayoutCache::default(),
            measurements: Measurements::default(),
            styles: StyleSheet::default(),
            theme: Theme::default(),
            direction: LayoutDirection::Ltr,
            directions: rustnative_core::layout::Directions::default(),
            placed_for: None,
            sized: false,
            restyle_all: false,
            safe_area: rustnative_core::EdgeInsets::default(),
            density,
            text_scale: 1.0,
            animated: AnimatedOverrides::default(),
            virtual_lists: VirtualLists::default(),
            pool: HashMap::new(),
            removed_nodes: Vec::new(),
            rebased: Vec::new(),
            pending_transitions: Vec::new(),
            matched: Vec::new(),
            accessibility: crate::accessibility::AccessibilityBridge::default(),
            withdrawn: HashSet::new(),
            moved: false,
        }
    }

    /// A node's laid-out size (dp), if it has been laid out.
    pub(crate) fn layout_size(&self, id: NodeId) -> Option<Size> {
        self.layout.get(&id).map(|rect| rect.size())
    }

    /// Asks for every node to be restyled and re-measured on the next
    /// render.
    pub(crate) fn restyle_all(&mut self) {
        self.restyle_all = true;
    }

    /// Sets the density and text scale; a change restyles and re-measures.
    pub(crate) fn set_scales(&mut self, density: f32, text_scale: f32) {
        if self.styles.set_scales(text_scale, density) {
            self.density = density;
            self.text_scale = text_scale;
            self.restyle_all = true;
        }
    }

    /// Reconciles the views against `root`, then relayouts if the change
    /// could have moved anything. Returns whether it relaid out.
    ///
    /// `withdraw` runs once the next tree is known and before any view
    /// hears of it: it takes back the surfaces that tree does not show, and
    /// returns the nodes it told.
    pub(crate) fn render(
        &mut self,
        root: &rustnative_core::Node,
        theme: &Theme,
        direction: LayoutDirection,
        window_root: &JavaRef,
        size: Size,
        withdraw: impl FnOnce(&TreeSnapshot, &NativeRegistry) -> Vec<NodeId>,
    ) -> Result<bool, Error> {
        let _muted = Muted::new();
        // Anchors are captured against the tree still on screen, before the
        // snapshot moves on.
        if !self.virtual_lists.is_empty() {
            let offsets = self.scroll_offsets();
            let Self { virtual_lists, snapshot, .. } = self;
            virtual_lists.capture_anchors(
                |id| offsets.get(&id).copied().unwrap_or_default(),
                |list, index| item_at(snapshot, list, index),
            );
        }
        // The snapshot is brought up to date in place, visiting only what
        // changed (L3-F30); on an error it stays as it was.
        let diff = self.snapshot.update(root, Some(theme)).map_err(|error| match error {
            rustnative_core::TreeError::DuplicateNodeId(id) => Error::DuplicateNodeId { node: id },
            rustnative_core::TreeError::TooDeep { limit } => Error::TreeTooDeep { limit },
        })?;
        self.withdrawn.extend(withdraw(&self.snapshot, &self.registry));
        self.layout_cache.absorb(&self.snapshot, &diff);
        self.directions.note(&diff);
        if !diff.invalidates_layout() {
            self.virtual_lists.forget_anchors();
        }
        // Before the operations: they apply the new tree, and a transition
        // must start from what is on screen.
        self.matched = rustnative_core::matched_geometry_of(&diff, &self.placed, &self.snapshot);
        self.collect_appearance_transitions(&diff);
        let theme_changed = &self.theme != theme;
        self.theme = theme.clone();
        let direction_changed = std::mem::replace(&mut self.direction, direction) != direction;
        let restyle_all = std::mem::take(&mut self.restyle_all) || theme_changed;
        if restyle_all {
            self.measurements.forget();
        }

        let mut touched_parents: HashSet<Option<NodeId>> = HashSet::new();
        let mut replaced = false;
        // A node that stays may leave a container that goes or is replaced,
        // and what is inside leaves the window with it, losing the keyboard
        // and its surface. It is taken out first, and put where it belongs at
        // its own operation, the last.
        for operation in diff.operations() {
            if let TreeOp::Move { id, parent, .. } = operation
                && diff.previous(*id).is_some_and(|old| old.parent != *parent)
            {
                self.reparent(*id, None, window_root)?;
                self.moved = true;
            }
        }
        for operation in diff.operations() {
            rustnative_core::perf::visit(1);
            match operation {
                TreeOp::Insert(node) => {
                    touched_parents.insert(node.parent);
                    if !self.reuse(node)? {
                        self.insert(node, window_root)?;
                    }
                }
                TreeOp::Update(node) => {
                    let replace = self
                        .registry
                        .get(node.id)
                        .is_some_and(|object| controls::needs_replacement(object, node));
                    if replace {
                        touched_parents.insert(node.parent);
                        self.replace(node, window_root)?;
                        replaced = true;
                    } else if let Some(object) = self.registry.get_mut(node.id) {
                        object.mappers.extend(crate::mappers::applying(node));
                        let object = &*object;
                        crate::mappers::apply(
                            &object.view,
                            node,
                            crate::mappers::MappedProperty::Text,
                            || controls::update(object, node),
                        )?;
                        self.apply_appearance(node)?;
                    }
                }
                TreeOp::Move { id, parent, .. } => {
                    touched_parents.insert(*parent);
                    touched_parents.insert(diff.previous(*id).and_then(|node| node.parent));
                    self.reparent(*id, *parent, window_root)?;
                }
                TreeOp::Remove(node) => {
                    touched_parents.insert(node.parent);
                    if is_virtual_item(&self.snapshot, node) {
                        self.park(node);
                    } else {
                        self.remove(node.id);
                    }
                }
            }
        }
        for object in std::mem::take(&mut self.pool).into_values().flatten() {
            detach(&object.view);
            self.registry.destroyed += 1;
        }
        self.virtual_lists.sync_changes(&diff);
        if restyle_all {
            for node in self.snapshot.nodes().cloned().collect::<Vec<_>>() {
                if let Some(object) = self.registry.get_mut(node.id) {
                    object.style = None;
                }
                self.apply_appearance(&node)?;
            }
        }
        for parent in touched_parents {
            self.reorder(parent, window_root)?;
        }
        self.moved |= replaced;
        self.accessibility.commit(&self.snapshot, &diff, &self.registry, self.window, self.density);
        let relayout = diff.invalidates_layout() || replaced || direction_changed || restyle_all;
        if relayout {
            self.relayout(window_root, size)?;
        }
        Ok(relayout)
    }

    /// The container view a node's children go into.
    pub(crate) fn content_of(&self, parent: Option<NodeId>, window_root: &JavaRef) -> JavaRef {
        parent
            .and_then(|parent| self.registry.get(parent))
            .and_then(|object| object.content.clone())
            .unwrap_or_else(|| window_root.clone())
    }

    fn container_tag(&self, parent: Option<NodeId>) -> i32 {
        parent.and_then(|parent| self.registry.get(parent)).map_or(0, |object| object.tag)
    }

    /// Parks a removed virtual-list row's view for a row this render
    /// inserts into the same list, or removes it when it is not one to hand
    /// on ([`controls::only_shows`], [`controls::undress`]).
    fn park(&mut self, node: &TreeNode) {
        let key = (
            self.container_tag(node.parent),
            self.registry.get(node.id).map_or(0, |object| object.java_kind),
        );
        if !controls::only_shows(node) || !self.registry.get(node.id).is_some_and(controls::undress)
        {
            self.remove(node.id);
            return;
        }
        let Some(mut object) = self.registry.take(node.id) else { return };
        if !object.mappers.is_empty() {
            strip(&mut object);
        }
        self.layout.remove(&node.id);
        self.contents.remove(&node.id);
        self.placed.remove(&node.id);
        self.animated.forget(node.id);
        self.removed_nodes.push(node.id);
        self.pool.entry(key).or_default().push(object);
    }

    /// Realizes `node` on a parked view of the same shape in the same list
    /// that the same mappers have run on.
    fn reuse(&mut self, node: &TreeNode) -> Result<bool, Error> {
        if node.foreign.is_some() || !is_virtual_item(&self.snapshot, node) {
            return Ok(false);
        }
        let key = (self.container_tag(node.parent), controls::java_kind(node));
        let mappers = crate::mappers::applying(node);
        let Some(parked) = self.pool.get_mut(&key) else { return Ok(false) };
        let Some(index) = parked.iter().position(|object| {
            object.mappers == mappers && !controls::needs_replacement(object, node)
        }) else {
            return Ok(false);
        };
        let object = parked.swap_remove(index);
        let updated =
            crate::mappers::apply(&object.view, node, crate::mappers::MappedProperty::Text, || {
                controls::update(&object, node)
            });
        // Owned again, whether that worked or not.
        self.registry.adopt(node.id, object);
        updated?;
        self.apply_appearance(node)?;
        Ok(true)
    }

    fn insert(&mut self, node: &TreeNode, window_root: &JavaRef) -> Result<(), Error> {
        let tag = self.registry.allocate_tag();
        let mut object = if let Some(kind) = &node.foreign {
            crate::foreign::create(&self.activity, kind, node, self.window, tag)?
        } else {
            controls::create(&self.activity, node, self.window, tag)?
        };
        object.mappers = crate::mappers::applying(node);
        let view = object.view.clone();
        // Owned before it is in the window, whatever fails after this.
        self.registry.insert(node.id, object);
        controls::insert(&self.content_of(node.parent, window_root), &view, -1)?;
        crate::mappers::apply(&view, node, crate::mappers::MappedProperty::Text, || Ok(()))?;
        self.apply_appearance(node)
    }

    /// Replaces a node's view with a new one of the right class, moving its
    /// children's views into the new container.
    fn replace(&mut self, node: &TreeNode, window_root: &JavaRef) -> Result<(), Error> {
        let children: Vec<NodeId> =
            self.snapshot.children_of(node.id).map(|child| child.id).collect();
        let old = self.registry.remove(node.id);
        let replaced = self.insert(node, window_root).and_then(|()| {
            let content = self.content_of(Some(node.id), window_root);
            for child in children {
                if let Some(object) = self.registry.get(child) {
                    controls::insert(&content, &object.view, -1)?;
                }
            }
            Ok(())
        });
        // Last, so its children go over without leaving the window; and
        // also when that failed, since nothing owns it now.
        if let Some(old) = old {
            detach(&old.view);
        }
        // Placed again, with what went into it, from where its own content
        // starts. The rest comes by itself: whatever has a view made anew has
        // layout visit the node (`TreeNode::kind`, how it scrolls, which
        // control it is), and the new view was told nothing yet (`Told`).
        self.contents.remove(&node.id);
        self.placed.remove(&node.id);
        replaced
    }

    fn reparent(
        &mut self,
        id: NodeId,
        parent: Option<NodeId>,
        window_root: &JavaRef,
    ) -> Result<(), Error> {
        let content = self.content_of(parent, window_root);
        if let Some(object) = self.registry.get(id) {
            controls::insert(&content, &object.view, -1)?;
            self.placed.remove(&id);
        }
        Ok(())
    }

    fn remove(&mut self, id: NodeId) {
        if let Some(object) = self.registry.remove(id) {
            detach(&object.view);
        }
        self.layout.remove(&id);
        self.contents.remove(&id);
        self.placed.remove(&id);
        self.animated.forget(id);
        self.removed_nodes.push(id);
    }

    /// Puts a container's children in declarative order, which is also the
    /// order accessibility services traverse them in.
    fn reorder(&self, parent: Option<NodeId>, window_root: &JavaRef) -> Result<(), Error> {
        let content = self.content_of(parent, window_root);
        let mut children: Vec<&TreeNode> = match parent {
            Some(parent) => self.snapshot.children_of(parent).collect(),
            // A snapshot has one parentless node, its root.
            None => self.snapshot.root().into_iter().collect(),
        };
        children.sort_by_key(|node| node.index);
        let mut position = 0;
        for child in children {
            let Some(object) = self.registry.get(child.id) else { continue };
            controls::insert(&content, &object.view, position)?;
            position += 1;
        }
        Ok(())
    }

    /// Realizes a node's style, visibility, enabled state, and opacity.
    pub(crate) fn apply_appearance(&mut self, node: &TreeNode) -> Result<(), Error> {
        let mut spec = self.styles.spec_for(node.kind, &node.style_override, &self.theme);
        let overrides = self.animated.get(node.id);
        if overrides.background.is_some() || overrides.foreground.is_some() {
            spec.animate(overrides.background, overrides.foreground);
        }
        let Some(object) = self.registry.get_mut(node.id) else { return Ok(()) };
        if object.style != Some(spec.digest) && !(object.style.is_none() && spec.is_host_look()) {
            let view = object.view.clone();
            let java_kind = object.java_kind;
            crate::mappers::apply(&view, node, crate::mappers::MappedProperty::Style, || {
                apply_style(&view, java_kind, &spec)
            })?;
            object.style = Some(spec.digest);
        }
        let object = self.registry.get(node.id).map(|object| {
            (object.view.clone(), object.java_kind, std::rc::Rc::clone(&object.told))
        });
        let Some((view, java_kind, told)) = object else { return Ok(()) };
        crate::mappers::apply(&view, node, crate::mappers::MappedProperty::Visibility, || {
            told.visible(!node.hidden, |visible| controls::set_visible(&view, visible))
        })?;
        told.enabled(!node.disabled, |enabled| controls::set_enabled(&view, enabled))?;
        let read_only = node.accessibility.is_read_only();
        if read_only || told.read_only.get().is_some() {
            told.read_only(read_only, |only| controls::set_read_only(&view, only))?;
        }
        self.apply_opacity(node.id)?;
        if let Some(object) = self.registry.get_mut(node.id)
            && object.cursor != node.cursor
        {
            object.cursor = node.cursor;
            call_static(
                Class::Views,
                "setCursor",
                "(Landroid/view/View;I)V",
                &[Arg::Obj(&view), Arg::Int(node.cursor.map_or(0, crate::input::pointer_icon))],
            )?;
        }
        let wants_drop = node.input.wants_drop();
        if let Some(object) = self.registry.get_mut(node.id)
            && object.drop != wants_drop
        {
            object.drop = wants_drop;
            call_static(
                Class::Views,
                "setDropTarget",
                "(Landroid/view/View;Z)V",
                &[Arg::Obj(&view), Arg::Bool(wants_drop)],
            )?;
        }
        if java_kind == crate::protocol::CANVAS
            || (matches!(node.kind, NodeKind::Column | NodeKind::Row)
                && java_kind == crate::protocol::CONTAINER)
        {
            let focusable = node.accessibility.is_focusable() && !node.disabled;
            controls::set_focusable(&view, focusable, crate::input::takes_text(node, java_kind))?;
        }
        Ok(())
    }

    /// Lays the window out at `size` (dp) and places the views whose
    /// geometry the pass may have changed: every view after a full pass, or
    /// when the safe area changed, and those whose direction did (L3-F30).
    pub(crate) fn relayout(&mut self, _window_root: &JavaRef, size: Size) -> Result<(), Error> {
        let _muted = Muted::new();
        if !self.sized {
            // Nothing moves from where nobody saw it.
            self.placed.clear();
            self.matched.clear();
        }
        let changed = self.lay_out(size);
        let lists = !self.virtual_lists.is_empty();
        let turned = self.directions.settle(&self.snapshot, self.direction);
        let placed_for = Some(self.safe_area);
        let everything = std::mem::replace(&mut self.placed_for, placed_for) != placed_for
            || self.placed.is_empty()
            || changed.len() >= self.snapshot.len();
        let mut ids: Vec<NodeId> = if everything {
            self.snapshot.nodes().map(|node| node.id).collect()
        } else {
            changed.iter().copied().collect()
        };
        if !everything {
            // Mirrored, a child's place depends on its parent's width, so
            // the children of a node laid out again are placed again too; and
            // what turned round, or lies in what did, reads and lies the
            // other way though layout left it as it was.
            let (snapshot, base) = (&self.snapshot, self.direction);
            let children = changed
                .iter()
                .filter(|id| LayoutResult::direction_of(snapshot, base, **id).is_rtl())
                .flat_map(|id| snapshot.children_of(*id).map(|child| child.id))
                .collect::<Vec<_>>();
            ids.extend(children);
            ids.extend(turned.into_iter().map(|(id, _)| id));
            ids.sort_unstable();
            ids.dedup();
        }
        // Content stays clear of the safe area: the root is placed inside
        // the insets (as the headless reference backend does).
        let root = self.snapshot.root().map(|node| node.id);
        let area = self.safe_area;
        let shift = |id: NodeId, mut rect: Rect| {
            if Some(id) == root {
                rect.x += SizeMode::px(area.left(self.direction));
                rect.y += SizeMode::px(area.top);
            }
            rect
        };
        let output = self.layout_cache.result();
        for id in &changed {
            rustnative_core::perf::visit(1);
            match output.rects.get(id) {
                Some(rect) => self.layout.insert(*id, shift(*id, *rect)),
                None => self.layout.remove(id),
            };
            if output.content_sizes.contains_key(id) {
                self.content_sizes.insert(*id, output.host_size(*id, output.origin(*id)));
            } else {
                self.content_sizes.remove(id);
            }
            if !self.snapshot.contains(*id) {
                self.placed.remove(id);
            }
        }
        let physical: HashMap<NodeId, Rect> = ids
            .iter()
            .filter_map(|id| {
                let rect = output.physical_rect(&self.snapshot, self.direction, *id)?;
                Some((*id, shift(*id, rect)))
            })
            .collect();
        let mut rebased = HashMap::new();
        let mut counted_anew = Vec::new();
        for id in &ids {
            let Some(axes) = self.snapshot.get(*id).and_then(controls::scroll_axes) else {
                continue;
            };
            let direction = LayoutResult::direction_of(&self.snapshot, self.direction, *id);
            // A `ScrollView` does not stay where it is put sideways: what is
            // wider than it runs out of it at its end.
            let inset = if axes == 1 { output.host_inset(*id, direction) } else { 0 };
            let place = ContentPlace { origin: output.origin(*id), inset, direction };
            let before = self.contents.get(id).copied().unwrap_or_default();
            if before != place {
                counted_anew.push((*id, place));
            }
            if before.origin != place.origin {
                rebased.insert(*id, place.origin.physical_shift(before.origin, direction));
            }
        }
        let moves = self.scroll_moves(&counted_anew);
        // Before the children are placed: they are placed by it.
        self.contents.extend(counted_anew);
        // Layout is where a node's position and size change, so it is where
        // their transitions begin.
        self.collect_geometry_transitions(&physical, &rebased);
        let density = self.density;
        for node in ids.iter().filter_map(|id| self.snapshot.get(*id)) {
            rustnative_core::perf::visit(1);
            let Some(object) = self.registry.get(node.id) else { continue };
            let rtl = LayoutResult::direction_of(&self.snapshot, self.direction, node.id).is_rtl();
            object.told.right_to_left(rtl, |rtl| controls::set_direction(&object.view, rtl))?;
            let Some(rect) = physical.get(&node.id).copied() else { continue };
            self.place_view(object, node, self.animated.rect_for(node.id, rect))?;
            self.placed.insert(node.id, rect);
            if let (Some(content), true) =
                (&object.content, object.java_kind == crate::protocol::SCROLL)
            {
                let content_size = self.content_sizes.get(&node.id).copied().unwrap_or_default();
                let width = i32::try_from(content_size.width).unwrap_or(i32::MAX).max(rect.width);
                let height =
                    i32::try_from(content_size.height).unwrap_or(i32::MAX).max(rect.height);
                controls::set_content_size(content, to_px(width, density), to_px(height, density))?;
            }
        }
        for (id, (x, y), anew) in moves {
            let Some(object) = self.registry.get(id) else { continue };
            if anew {
                controls::rebase(&object.view, x, y)?;
            } else {
                controls::scroll_to(&object.view, x, y)?;
            }
        }
        if lists {
            self.update_visible_ranges();
        }
        Ok(())
    }

    /// Places `object`, the view of `node`, at `rect` (dp) in its parent:
    /// from where the parent's content view starts, if the parent scrolls.
    pub(super) fn place_view(
        &self,
        object: &HostObject,
        node: &TreeNode,
        mut rect: Rect,
    ) -> Result<(), Error> {
        let parent = node.parent.and_then(|parent| self.contents.get(&parent));
        rect.x = rect.x.saturating_add(parent.map_or(0, |place| place.inset));
        let density = self.density;
        let (left, top) = (to_px(rect.x, density), to_px(rect.y, density));
        let (right, bottom) = (
            to_px(rect.x.saturating_add(rect.width), density),
            to_px(rect.y.saturating_add(rect.height), density),
        );
        let (width, height) = (right.saturating_sub(left), bottom.saturating_sub(top));
        controls::place(object, left, top, width.max(0), height.max(0))
    }

    /// Runs layout in what the safe area leaves of `size`, and once more if
    /// measuring a virtual list's realized items moved any of its offsets.
    /// Returns the nodes the passes laid out or removed.
    fn lay_out(&mut self, size: Size) -> HashSet<NodeId> {
        let area = self.safe_area;
        let inner = Size::new(
            size.width.saturating_sub(area.horizontal()),
            size.height.saturating_sub(area.vertical()),
        );
        let measurer = AndroidMeasurer {
            activity: &self.activity,
            density: self.density,
            text_scale: self.text_scale,
            cache: &self.measurements,
        };
        let Self { engine, layout_cache, snapshot, virtual_lists, .. } = self;
        // Every diff was absorbed as it was applied, so no diff here: the
        // cache lays out only what those diffs can have moved (L3-F30).
        engine.relayout(layout_cache, snapshot, inner, &measurer, virtual_lists.extents(), None);
        let mut changed = layout_cache.changed().clone();
        let items = layout_cache.result().measured_items.clone();
        if virtual_lists.record(&items) {
            let extents = virtual_lists.extents();
            engine.relayout(layout_cache, snapshot, inner, &measurer, extents, None);
            changed.extend(layout_cache.changed().iter().copied());
        }
        changed
    }

    /// Scrolls the containers around `id` so that it is seen
    /// ([`scroll_into_view`]) when Android cannot: a scroll view goes no
    /// further than its content view is long, and a virtual list has the
    /// row that `id` is, or is in, past an end of it. The next
    /// [`Self::relayout`] lays the list out around there and scrolls; the
    /// visible ranges are those of there already. Whether it heads
    /// anywhere: the system scrolls to all else by itself.
    ///
    /// `again`, once it was there: also by what Android could, after rows
    /// that were never measured pushed it on.
    pub(crate) fn head_for(&mut self, id: NodeId, again: bool) -> bool {
        // From the window's root down to the node: where each is on the
        // screen, and what the node is seen through.
        let mut path = vec![id];
        while let Some(parent) =
            path.last().and_then(|id| self.snapshot.get(*id)).and_then(|node| node.parent)
        {
            path.push(parent);
        }
        if !path[1..].iter().any(|id| self.virtual_lists.extents().contains_key(id)) {
            return false;
        }
        path.reverse();
        let result = self.layout_cache.result();
        let mut origin = Point::new(0, 0);
        let mut around = Vec::new();
        for (depth, &id) in path.iter().enumerate() {
            let rect = result.physical_rect(&self.snapshot, self.direction, id);
            let (Some(rect), Some(node)) = (rect, self.snapshot.get(id)) else { return false };
            let at = origin.moved_by(Point::new(rect.x, rect.y));
            let direction = LayoutResult::direction_of(&self.snapshot, self.direction, id);
            let from = self.contents.get(&id).copied().unwrap_or_default().origin;
            let offset = self.scroll_offset(id);
            let beyond = path
                .get(depth + 1)
                .and_then(|child| index_of(&self.snapshot, *child))
                .map_or((0, 0), |index| self.virtual_lists.beyond(id, index, from));
            let viewport = Rect::new(at.x, at.y, rect.width, rect.height);
            let range = result.scroll_ranges.get(&id).copied().unwrap_or_default();
            let overflow = controls::overflow(node).unwrap_or_default();
            around.push((id, ScrollPort { viewport, direction, offset, beyond, range, overflow }));
            origin = at.moved_by(offset.physical_shift(from, direction));
        }
        let Some((_, target)) = around.pop() else { return false };
        around.reverse();
        let offsets = scroll_into_view(target.viewport, around.iter().map(|(_, port)| *port));
        let far = around
            .iter()
            .zip(&offsets)
            .any(|((id, port), to)| !self.reaches(*id, port.viewport.size(), *to));
        // From far away each goes there, also the one that stands there now:
        // Android may have it on its way to where the row was held.
        let heading: Vec<(NodeId, ScrollOffset)> = around
            .iter()
            .zip(offsets)
            .filter(|((_, port), to)| {
                port.overflow == Overflow::Scroll && (far || *to != port.offset)
            })
            .map(|((id, _), to)| (*id, to))
            .collect();
        if !far && (!again || heading.is_empty()) {
            return false;
        }
        self.heading.extend(heading);
        self.update_visible_ranges();
        true
    }

    /// Whether the content view of the container `id`, as it is laid out
    /// now, reaches as far as scrolling a virtual list to `offset` takes.
    /// The one of any other container never lies elsewhere.
    fn reaches(&self, id: NodeId, shown: Size, offset: ScrollOffset) -> bool {
        if !self.virtual_lists.extents().contains_key(&id) {
            return true;
        }
        let at = self.contents.get(&id).copied().unwrap_or_default().position(offset);
        let size = self.content_sizes.get(&id).copied().unwrap_or_default();
        let holds = |at: i32, content: u32, shown: u32| {
            u32::try_from(at).is_ok_and(|at| at <= content.saturating_sub(shown))
        };
        holds(at.x, size.width, shown.width) && holds(at.y, size.height, shown.height)
    }

    /// Whether [`Self::head_for`] still waits for a layout.
    pub(crate) fn is_heading(&self) -> bool {
        !self.heading.is_empty()
    }

    /// Where each scroll view is to stand, in pixels, and whether its
    /// content view lies elsewhere now: those of `counted_anew`, which are
    /// about to, the virtual lists whose anchored item moved, and what
    /// [`Self::head_for`] scrolls.
    ///
    /// A view goes by what its place in dp moved by: the pixels it stands
    /// away from a whole dp are kept, however often this happens.
    fn scroll_moves(
        &mut self,
        counted_anew: &[(NodeId, ContentPlace)],
    ) -> Vec<(NodeId, (i32, i32), bool)> {
        let Self { virtual_lists, snapshot, .. } = self;
        let anchored: HashMap<NodeId, ScrollOffset> =
            virtual_lists.resolve_anchors(|node| index_of(snapshot, node)).into_iter().collect();
        let anew: HashMap<NodeId, ContentPlace> = counted_anew.iter().copied().collect();
        let heading = std::mem::take(&mut self.heading);
        let ids: HashSet<NodeId> =
            anew.keys().chain(anchored.keys()).chain(heading.keys()).copied().collect();
        ids.into_iter()
            .filter_map(|id| {
                let view = &self.registry.get(id)?.view;
                let before = self.contents.get(&id).copied().unwrap_or_default();
                let offset = self.scroll_offset(id);
                let headed = heading.get(&id).copied();
                let target = anchored.get(&id).copied().or(headed).unwrap_or(offset);
                let place = anew.get(&id).copied();
                let to = place.unwrap_or(before).position(target);
                if headed.is_some() {
                    let stand = (to_px(to.x, self.density), to_px(to.y, self.density));
                    // As one counted anew, also where it stands there now:
                    // that ends a scroll of Android's own, which is on its
                    // way to where the row was held.
                    return Some((id, stand, true));
                }
                if place.is_none() && target == offset {
                    return None;
                }
                let from = before.position(offset);
                let (x, y) = controls::scroll_offset(view);
                let stand = (
                    moved_px(x, from.x, to.x, self.density),
                    moved_px(y, from.y, to.y, self.density),
                );
                Some((id, stand, place.is_some()))
            })
            .collect()
    }

    /// Recomputes every virtual list's visible range.
    pub(crate) fn update_visible_ranges(&mut self) {
        let offsets = self.scroll_offsets();
        let Self { virtual_lists, layout, .. } = self;
        virtual_lists.update_ranges(
            |id| layout.get(&id).copied(),
            |id| offsets.get(&id).copied().unwrap_or_default(),
        );
    }

    /// Where every virtual list is scrolled to.
    fn scroll_offsets(&self) -> HashMap<NodeId, ScrollOffset> {
        self.virtual_lists.extents().keys().map(|id| (*id, self.scroll_offset(*id))).collect()
    }

    /// Where the container realizing `id` is scrolled to, in dp: where its
    /// scroll view stands, by how its content view lies in the content, or
    /// is about to.
    fn scroll_offset(&self, id: NodeId) -> ScrollOffset {
        if let Some(offset) = self.heading.get(&id) {
            return *offset;
        }
        let place = self.contents.get(&id).copied().unwrap_or_default();
        let Some(object) =
            self.registry.get(id).filter(|object| object.java_kind == crate::protocol::SCROLL)
        else {
            return place.origin;
        };
        let (x, y) = controls::scroll_offset(&object.view);
        let density = f64::from(self.density.max(0.1));
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a scroll offset in pixels, rounded, and held at the ends of `i32`"
        )]
        let dp = |pixels: i32| (f64::from(pixels) / density).round() as i32;
        place.offset(Point::new(dp(x), dp(y)))
    }

    /// Virtual lists that need a different window of items.
    pub(crate) fn take_range_changes(&mut self) -> Vec<(NodeId, VirtualRange)> {
        self.virtual_lists.take_changes()
    }

    /// The nodes whose surface was taken back and that the tree shows
    /// again: Android may have kept the surface, and then says nothing.
    pub(crate) fn take_shown_again(&mut self) -> Vec<NodeId> {
        let Self { withdrawn, snapshot, .. } = self;
        withdrawn.retain(|id| snapshot.contains(*id));
        let shown: Vec<NodeId> =
            withdrawn.iter().copied().filter(|id| crate::surface::shown(snapshot, *id)).collect();
        for id in &shown {
            withdrawn.remove(id);
        }
        shown
    }

    /// Takes the focus from a view that went into something hidden: Android
    /// takes it from what it hides, and not from what is moved there. Asked
    /// once a render is over, when all is where it belongs and shown or
    /// hidden as the tree says.
    pub(crate) fn leave_hidden(&mut self, window_root: &JavaRef) -> Result<(), Error> {
        if !std::mem::take(&mut self.moved) {
            return Ok(());
        }
        call_static(
            Class::Layout,
            "leaveHidden",
            "(Landroid/view/ViewGroup;)V",
            &[Arg::Obj(window_root)],
        )
        .map(|_| ())
    }

    /// The node Android has the focus in, asked of its views.
    pub(crate) fn focused(&self, window_root: &JavaRef) -> Result<Option<NodeId>, Error> {
        let root = [Arg::Obj(window_root)];
        let tag = call_static(Class::Views, "focusedTag", "(Landroid/view/View;)I", &root)?.int();
        Ok(self.registry.node_for_tag(tag))
    }

    /// `id`'s surface came while the tree hides it: it is told when shown.
    pub(crate) fn withhold(&mut self, id: NodeId) {
        self.withdrawn.insert(id);
    }

    /// The view realizing `id`.
    pub(crate) fn view(&self, id: NodeId) -> Option<&JavaRef> {
        self.registry.get(id).map(|object| &object.view)
    }

    /// Releases every view.
    pub(crate) fn release(&mut self) {
        let ids: Vec<NodeId> = self.registry.iter().map(|(id, _)| id).collect();
        for id in ids {
            self.remove(id);
        }
        self.snapshot = TreeSnapshot::default();
        self.layout_cache.clear();
    }
}

/// Takes a row's look and visibility off its view, where a mapper may run
/// instead of the code that writes the next row's over them.
fn strip(object: &mut HostObject) {
    if object.style.take().is_some() {
        let host = crate::styling::StyleSpec::host_look();
        if let Err(error) = apply_style(&object.view, object.java_kind, &host) {
            rustnative_core::log::error(&format!(
                "a row's look stayed on its view ({error}); continuing"
            ));
        }
    }
    if let Err(error) = controls::set_visible(&object.view, true) {
        rustnative_core::log::error(&format!("a row's view stayed hidden ({error}); continuing"));
    }
    object.told = std::rc::Rc::default();
}

fn apply_style(
    view: &JavaRef,
    java_kind: i32,
    spec: &crate::styling::StyleSpec,
) -> Result<(), Error> {
    call_static(
        Class::Style,
        "apply",
        "(Landroid/view/View;I[I[FF[IFILjava/lang/String;)V",
        &[
            Arg::Obj(view),
            Arg::Int(java_kind),
            Arg::Ints(&spec.ints),
            Arg::Floats(&spec.floats),
            Arg::Float(spec.border_width),
            spec.padding.as_ref().map_or(Arg::Null, |padding| Arg::Ints(padding)),
            Arg::Float(spec.font_size),
            Arg::Int(spec.weight),
            Arg::OptStr(spec.family.as_deref()),
        ],
    )
    .map(|_| ())
}

/// Whether `node` is inside a virtual list in `snapshot`.
///
/// Of a row that left, only the row itself is: what it held is inside a row
/// `snapshot` no longer has, and its views are made anew. It stays so, as
/// most of what a person presses is in a row, not a row.
fn is_virtual_item(snapshot: &TreeSnapshot, node: &TreeNode) -> bool {
    let mut parent = node.parent;
    while let Some(id) = parent {
        let Some(ancestor) = snapshot.get(id) else { return false };
        if ancestor.virtualization.is_some() {
            return true;
        }
        parent = ancestor.parent;
    }
    false
}
