//! The renderer: applies a `TreeDiff` to GTK widgets, then lays the window
//! out with the portable engine and places every widget.
//!
//! The phases are the Windows renderer's, in the same order and for the
//! same reason — every widget that will exist this frame exists before any
//! of them is placed:
//!
//! ```text
//! render(root)
//!   ├─ snapshot the declarative tree, resolving theme styles
//!   ├─ diff against the previous snapshot
//!   ├─ apply each operation   → controls / styling
//!   ├─ put each touched container's children in declarative order
//!   └─ if the diff touched geometry, relayout
//!         ├─ run the platform-independent layout engine
//!         ├─ mirror right-to-left containers (GTK does not mirror a
//!         │  container it does not lay out)
//!         └─ place every widget in its container
//! ```

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gtk::prelude::*;
use rustnative_core::virtualization::{index_of, item_at};
use rustnative_core::{
    AnimatedOverrides, ContentSize, LayoutCache, LayoutDirection, LayoutEngine, LayoutResult,
    NodeId, NodeKind, Point, Rect, ScrollOffset, Size, Theme, TreeNode, TreeOp, TreeSnapshot,
    VirtualLists, VirtualRange,
};

use super::controls;
use super::styling::StyleSheet;
use super::{HostObject, NativeRegistry, unparent};
use crate::Error;
use crate::gtk::layout_widget::{RnLayout, RnList, from_right, offset_of, scroll_to};
use crate::gtk::measure::{GtkMeasurer, Prototypes};
use crate::mappers::MappedProperty;

/// The CSS cursor name for a portable cursor, which GDK resolves through
/// the desktop's cursor theme.
const fn cursor_name(cursor: rustnative_core::Cursor) -> &'static str {
    use rustnative_core::Cursor;
    match cursor {
        Cursor::Pointer => "pointer",
        Cursor::Text => "text",
        Cursor::Crosshair => "crosshair",
        Cursor::Move => "move",
        Cursor::NotAllowed => "not-allowed",
        Cursor::ResizeVertical => "ns-resize",
        Cursor::ResizeHorizontal => "ew-resize",
        Cursor::Wait => "wait",
        Cursor::Progress => "progress",
        Cursor::Help => "help",
        Cursor::Default => "default",
    }
}

/// Reconciles one window's widgets against the framework's tree.
pub(crate) struct Renderer {
    window: rustnative_core::WindowId,
    /// Every widget this window owns.
    pub(crate) registry: NativeRegistry,
    /// The tree currently realized, and the baseline the next render diffs
    /// against.
    pub(crate) snapshot: TreeSnapshot,
    /// Each node's rectangle in its native parent, as the engine computed
    /// it (logical: before right-to-left mirroring).
    layout: HashMap<NodeId, Rect>,
    /// What each widget was placed at (physical), before animation.
    pub(super) placed: HashMap<NodeId, Rect>,
    /// The last layout's content sizes (for the inspector and scrolling).
    content_sizes: HashMap<NodeId, ContentSize>,
    /// Where each virtual list's items are placed from
    /// (`LayoutResult::origin`).
    origins: HashMap<NodeId, ScrollOffset>,
    engine: LayoutEngine,
    /// What layout keeps between passes (L3-F30).
    layout_cache: LayoutCache,
    prototypes: Prototypes,
    pub(super) styles: Rc<RefCell<StyleSheet>>,
    pub(super) theme: Theme,
    direction: LayoutDirection,
    /// Which widgets read the other way since they were last placed.
    directions: rustnative_core::layout::Directions,
    /// Set when every node must be restyled (a text-scale change).
    restyle_all: bool,
    /// The portable accessibility model, applied to the widgets.
    pub(crate) accessibility: crate::gtk::accessibility::AccessibilityBridge,
    /// Per-frame animated values (`rustnative_core::AnimatedOverrides`).
    pub(super) animated: AnimatedOverrides,
    /// Transitions found, waiting for the window's timeline.
    pub(super) pending_transitions: Vec<rustnative_core::TransitionRequest>,
    /// Nodes removed, whose animations are over.
    pub(super) removed_nodes: Vec<NodeId>,
    /// Nodes whose rectangle counts from elsewhere, and by how much that
    /// changed it: their list's origin moved.
    pub(super) rebased: Vec<(NodeId, Point)>,
    /// Nodes arriving in place of one with the same shared identity.
    pub(super) matched: Vec<rustnative_core::MatchedGeometry>,
    /// The providers animated colours are applied through, per node.
    pub(super) animation_providers: HashMap<NodeId, gtk::CssProvider>,
    /// Every virtual list's extents and visible range
    /// (`rustnative_core::VirtualLists`).
    pub(crate) virtual_lists: VirtualLists,
    /// Widgets a virtual list's removed rows left, for the rows this same
    /// render inserts: keyed by the container they are in and their kind.
    pool: HashMap<(usize, NodeKind), Vec<super::HostObject>>,
}

impl std::fmt::Debug for Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renderer").field("objects", &self.registry.len()).finish_non_exhaustive()
    }
}

/// Where a window's keyboard is before a render, or before a dialog opens
/// over the window.
pub(crate) struct Focus {
    pub(crate) node: NodeId,
    widget: gtk::Widget,
    /// What is selected in the text it is in, and that text.
    selection: Option<((i32, i32), gtk::glib::GString)>,
}

/// What is selected in `text`, or where its caret is.
fn selected(text: &gtk::Text) -> (i32, i32) {
    text.selection_bounds().unwrap_or((text.position(), text.position()))
}

impl Focus {
    fn of(registry: &NativeRegistry, window_root: &RnLayout) -> Option<Self> {
        Self::at(registry, RootExt::focus(&window_root.root()?)?)
    }

    /// The keyboard in `widget`, if that is in a node.
    pub(crate) fn at(registry: &NativeRegistry, widget: gtk::Widget) -> Option<Self> {
        let node = registry.node_for_widget(&widget)?;
        let selection =
            widget.downcast_ref::<gtk::Text>().map(|text| (selected(text), text.text()));
        Some(Self { node, widget, selection })
    }

    /// Whether the keyboard is in `widget` or something inside it.
    fn is_in(&self, widget: &gtk::Widget) -> bool {
        self.widget == *widget || self.widget.is_ancestor(widget)
    }

    /// Gives the keyboard back to the node that had it, if that node is
    /// still there: GTK takes it from a widget that leaves its container, be
    /// it only for another one, and a replaced widget is gone. The node hears
    /// nothing: the focus it is told of is where the render left it.
    fn restore(self, registry: &NativeRegistry, window_root: &RnLayout) {
        self.give_back(true, registry, window_root);
    }

    /// [`Self::restore`], after a dialog over the window. What had the
    /// keyboard may be closed since, as a date's calendar is behind a dialog:
    /// then its node has it as if the widget were gone.
    pub(crate) fn restore_behind(self, registry: &NativeRegistry, window_root: &RnLayout) {
        let open = self.widget.is_mapped();
        self.give_back(open, registry, window_root);
    }

    /// Gives the keyboard back, to the widget that had it if `open` and it is
    /// still the node's, else to what takes it in the node now.
    fn give_back(self, open: bool, registry: &NativeRegistry, window_root: &RnLayout) {
        let Some(root) = window_root.root() else { return };
        let within = |widget: &gtk::Widget| widget.root().as_ref() == Some(&root);
        let now = RootExt::focus(&root);
        if now.is_some_and(|now| now != self.widget && within(&now)) {
            return;
        }
        let Some(object) = registry.get(self.node) else { return };
        // (One that was taken from the node may serve another by now.)
        let its = registry.node_for_widget(&self.widget) == Some(self.node);
        let target = if open && its && within(&self.widget) {
            // GTK lets go of the selection of a text that leaves its
            // container, be it only for another one.
            if let (Some(text), Some((selection, content))) =
                (self.widget.downcast_ref::<gtk::Text>(), &self.selection)
                && selected(text) != *selection
                && text.text() == *content
            {
                // GDK takes the X server's word that the selection was
                // cleared for news when it was claimed again within the
                // same millisecond, and lets go of it once more.
                std::thread::sleep(std::time::Duration::from_millis(1));
                text.select_region(selection.0, selection.1);
            }
            self.widget
        } else if let Some(text) =
            object.widget.dynamic_cast_ref::<gtk::Editable>().and_then(super::secret::text_of)
        {
            if let Some(((start, end), _)) = self.selection {
                text.select_region(start, end);
            }
            text.upcast()
        } else {
            if !object.widget.grab_focus() {
                object.widget.child_focus(gtk::DirectionType::TabForward);
            }
            return;
        };
        root.set_focus(Some(&target));
        // GTK planned to move the focus on when the widget left, and forgets
        // that once asked for the widget that has it.
        root.set_focus(Some(&target));
    }
}

/// Gives `object` the text of `node`: a registered mapper does, or
/// `built_in`. Either writes for the framework, so what the widget says about
/// it is muted: a mapper's text is never reported as the person's, as on
/// Windows (L6-F21).
fn write_text(object: &HostObject, node: &TreeNode, built_in: impl FnOnce()) {
    object.quietly(|| {
        crate::mappers::apply(&object.widget, node, MappedProperty::Text, built_in);
    });
}

impl Renderer {
    pub(crate) fn new(window: rustnative_core::WindowId, styles: Rc<RefCell<StyleSheet>>) -> Self {
        Self {
            window,
            registry: NativeRegistry::default(),
            snapshot: TreeSnapshot::default(),
            layout: HashMap::new(),
            placed: HashMap::new(),
            content_sizes: HashMap::new(),
            origins: HashMap::new(),
            engine: LayoutEngine,
            layout_cache: LayoutCache::default(),
            prototypes: Prototypes::default(),
            styles,
            theme: Theme::default(),
            direction: LayoutDirection::Ltr,
            directions: rustnative_core::layout::Directions::default(),
            restyle_all: false,
            accessibility: crate::gtk::accessibility::AccessibilityBridge::default(),
            animated: AnimatedOverrides::default(),
            pending_transitions: Vec::new(),
            removed_nodes: Vec::new(),
            rebased: Vec::new(),
            matched: Vec::new(),
            animation_providers: HashMap::new(),
            virtual_lists: VirtualLists::default(),
            pool: HashMap::new(),
        }
    }

    /// Every laid-out node's rectangle in its parent (logical), for the
    /// inspector.
    pub(crate) const fn layout_rects(&self) -> &HashMap<NodeId, Rect> {
        &self.layout
    }

    /// A node's laid-out size, if it has been laid out.
    pub(crate) fn layout_size(&self, id: NodeId) -> Option<Size> {
        self.layout.get(&id).map(|rect| rect.size())
    }

    /// Every laid-out node's rectangle, in its parent's coordinates
    /// (physical: as placed).
    #[cfg(test)]
    pub(crate) const fn placed_rects(&self) -> &HashMap<NodeId, Rect> {
        &self.placed
    }

    /// The measurer's revision: advanced whenever what was measured stops
    /// holding, which the layout cache sees too.
    #[cfg(test)]
    pub(crate) fn measurer_revision(&self) -> u64 {
        self.prototypes.revision()
    }

    /// Asks for every node to be restyled on the next render.
    pub(crate) fn restyle_all(&mut self) {
        self.restyle_all = true;
    }

    /// Reconciles the widgets against `root`, then relayouts if the change
    /// could have moved anything. Returns whether it relaid out.
    pub(crate) fn render(
        &mut self,
        root: &rustnative_core::Node,
        theme: &Theme,
        direction: LayoutDirection,
        window_root: &RnLayout,
        size: Size,
    ) -> Result<bool, Error> {
        // Which item each list is scrolled to, captured against the tree
        // still on screen, before the snapshot moves on: the operations
        // below may remove the items that answer it.
        if !self.virtual_lists.is_empty() {
            let Self { virtual_lists, snapshot, registry, .. } = self;
            virtual_lists.capture_anchors(
                |id| scroll_offset(registry, id),
                |list, index| item_at(snapshot, list, index),
            );
        }
        // The snapshot is brought up to date in place, visiting only what
        // changed (L3-F30); on an error it stays as it was.
        let diff = self.snapshot.update(root, Some(theme)).map_err(|error| match error {
            rustnative_core::TreeError::DuplicateNodeId(id) => Error::DuplicateNodeId { node: id },
            rustnative_core::TreeError::TooDeep { limit } => Error::TreeTooDeep { limit },
        })?;
        self.layout_cache.absorb(&self.snapshot, &diff);
        self.directions.note(&diff);
        if !diff.invalidates_layout() {
            // Nothing moved, so no list needs putting back.
            self.virtual_lists.forget_anchors();
        }
        // Before the operations: they apply the new tree, and a transition
        // must start from what is on screen.
        self.matched = rustnative_core::matched_geometry_of(&diff, &self.placed, &self.snapshot);
        self.collect_appearance_transitions(&diff);
        let theme_changed = &self.theme != theme;
        self.theme = theme.clone();
        self.styles.borrow_mut().set_theme(theme);
        let direction_changed = std::mem::replace(&mut self.direction, direction) != direction;
        let restyle_all = std::mem::take(&mut self.restyle_all) || theme_changed;
        if restyle_all {
            // Fonts or the theme changed: what was measured no longer holds.
            self.prototypes.forget();
        }

        let mut touched_parents: HashSet<Option<NodeId>> = HashSet::new();
        let mut replaced = false;
        let mut moved = false;
        // Nodes with a widget that is new here: no group has it yet.
        let mut made: Vec<NodeId> = Vec::new();
        let focus = Focus::of(&self.registry, window_root);
        // The snapshot answers "what are this node's children" while
        // operations run; the diff answers "what was it".
        for operation in diff.operations() {
            rustnative_core::perf::visit(1);
            match operation {
                TreeOp::Insert(node) => {
                    touched_parents.insert(node.parent);
                    if !self.reuse(node, window_root) {
                        self.insert(node, window_root)?;
                        made.push(node.id);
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
                        made.push(node.id);
                        replaced = true;
                    } else if let Some(object) = self.registry.get(node.id) {
                        write_text(object, node, || controls::update(object, node));
                        self.apply_appearance(node);
                    }
                }
                TreeOp::Move { id, parent, .. } => {
                    let before = diff.previous(*id).and_then(|node| node.parent);
                    touched_parents.insert(*parent);
                    touched_parents.insert(before);
                    let radio = self.snapshot.get(*id).filter(|node| is_radio(node)).cloned();
                    if let Some(node) = radio.filter(|_| before != *parent) {
                        // To another group, which only a new widget can join
                        // ([`Self::group_radios`]).
                        self.replace(&node, window_root)?;
                        made.push(node.id);
                        replaced = true;
                    } else {
                        self.reparent(*id, *parent, window_root);
                    }
                    moved = true;
                }
                TreeOp::Remove(node) => {
                    // What stays but leaves a container that goes is kept by
                    // the registry, and put where it belongs at its own
                    // operation, the last.
                    touched_parents.insert(node.parent);
                    // A widget with the keyboard is no other row's to have.
                    let keyboard = self.registry.get(node.id).is_some_and(|object| {
                        focus.as_ref().is_some_and(|focus| focus.is_in(&object.widget))
                    });
                    if is_virtual_item(&self.snapshot, node) && !keyboard {
                        self.park(node, window_root);
                    } else {
                        self.remove(node.id);
                    }
                }
            }
        }
        // A parked widget no row took back is gone with the render.
        for object in std::mem::take(&mut self.pool).into_values().flatten() {
            unparent(&object.widget);
            self.registry.destroyed += 1;
        }
        self.virtual_lists.sync_changes(&diff);
        if restyle_all {
            for node in self.snapshot.nodes().cloned().collect::<Vec<_>>() {
                self.apply_appearance(&node);
            }
        }
        for parent in touched_parents {
            self.reorder(parent, window_root);
        }
        if let Some(focus) = focus.filter(|_| moved || replaced) {
            focus.restore(&self.registry, window_root);
        }
        self.group_radios(&made);
        self.accessibility.commit(&self.snapshot, &diff, &self.registry, self.window);
        self.styles.borrow_mut().flush();
        let relayout = diff.invalidates_layout() || replaced || direction_changed || restyle_all;
        if relayout {
            self.relayout(window_root, size);
        }
        Ok(relayout)
    }

    /// The container widget a node's children go into.
    pub(super) fn content_of(&self, parent: Option<NodeId>, window_root: &RnLayout) -> RnLayout {
        parent
            .and_then(|parent| self.registry.get(parent))
            .and_then(|object| object.content.clone())
            .unwrap_or_else(|| window_root.clone())
    }

    /// Parks a removed virtual-list row's widget for a row this render
    /// inserts into the same list. Only a widget that reports nothing is
    /// parked: a handler is connected for the node it was created for.
    fn park(&mut self, node: &TreeNode, window_root: &RnLayout) {
        let parked = self
            .registry
            .get(node.id)
            .is_some_and(|object| object.signals.is_empty() && object.drop.is_none());
        if !parked {
            self.remove(node.id);
            return;
        }
        let container = self.content_of(node.parent, window_root);
        // Parked, not destroyed: the census counts it if no row takes it.
        let object = self.registry.take(node.id);
        self.layout.remove(&node.id);
        self.placed.remove(&node.id);
        self.animated.forget(node.id);
        self.removed_nodes.push(node.id);
        self.animation_providers.remove(&node.id);
        if let Some(object) = object {
            let key = (container.as_ptr() as usize, slot(node.kind));
            self.pool.entry(key).or_default().push(object);
        }
    }

    /// Realizes `node` on a parked widget of the same shape in the same
    /// list, if there is one; the widget is given everything that is the
    /// node's (text, style, accessible properties).
    fn reuse(&mut self, node: &TreeNode, window_root: &RnLayout) -> bool {
        if node.foreign.is_some() || !is_virtual_item(&self.snapshot, node) {
            return false;
        }
        let container = self.content_of(node.parent, window_root);
        let key = (container.as_ptr() as usize, slot(node.kind));
        let Some(index) = self.pool.get(&key).and_then(|parked| {
            parked.iter().position(|object| !controls::needs_replacement(object, node))
        }) else {
            return false;
        };
        let Some(object) = self.pool.get_mut(&key).map(|parked| parked.swap_remove(index)) else {
            return false;
        };
        write_text(&object, node, || controls::update(&object, node));
        self.registry.adopt(node.id, object);
        self.apply_appearance(node);
        true
    }

    fn insert(&mut self, node: &TreeNode, window_root: &RnLayout) -> Result<(), Error> {
        let object = controls::create(node, self.window)?;
        self.content_of(node.parent, window_root).append(&object.widget);
        // Created with its text; a registered mapper has its say now.
        write_text(&object, node, || {});
        self.registry.insert(node.id, object);
        self.apply_appearance(node);
        Ok(())
    }

    /// Replaces a node's widget with a new one of the right type, moving
    /// its children's widgets into the new container.
    fn replace(&mut self, node: &TreeNode, window_root: &RnLayout) -> Result<(), Error> {
        let children: Vec<NodeId> =
            self.snapshot.children_of(node.id).map(|child| child.id).collect();
        let old = self.registry.remove(node.id);
        if let Some(old) = &old {
            unparent(&old.widget);
        }
        self.insert(node, window_root)?;
        if let Some(old) = &old {
            self.stay_scrolled(node.id, old);
        }
        let content = self.content_of(Some(node.id), window_root);
        for child in children {
            if let Some(object) = self.registry.get(child) {
                unparent(&object.widget);
                content.append(&object.widget);
            }
        }
        // Told its direction and placed again, with what went into it.
        self.directions.replaced(&self.snapshot, node.id);
        self.placed.remove(&node.id);
        Ok(())
    }

    /// Has the container realizing `id` be where `old` was, which realized it
    /// until now: what goes on scrolling stays, as on the other hosts, whose
    /// container is the same one still. The adjustments are taken over, which
    /// say how far there is to scroll too, and those who watch them.
    fn stay_scrolled(&self, id: NodeId, old: &super::HostObject) {
        let scrolled = |object: &super::HostObject| {
            object.content.as_ref()?;
            object.widget.clone().downcast::<gtk::ScrolledWindow>().ok()
        };
        let Some(object) = self.registry.get(id) else { return };
        let (Some(from), Some(to)) = (scrolled(old), scrolled(object)) else { return };
        // They count from the left, whichever way their container reads.
        controls::turn(object, from.direction());
        to.set_hadjustment(Some(&from.hadjustment()));
        to.set_vadjustment(Some(&from.vadjustment()));
    }

    fn reparent(&mut self, id: NodeId, parent: Option<NodeId>, window_root: &RnLayout) {
        let content = self.content_of(parent, window_root);
        if let Some(object) = self.registry.get(id)
            && object.widget.parent().as_ref() != Some(content.upcast_ref())
        {
            unparent(&object.widget);
            content.append(&object.widget);
            self.placed.remove(&id);
        }
    }

    fn remove(&mut self, id: NodeId) {
        if let Some(object) = self.registry.remove(id) {
            unparent(&object.widget);
        }
        self.layout.remove(&id);
        self.origins.remove(&id);
        self.placed.remove(&id);
        self.animated.forget(id);
        self.removed_nodes.push(id);
        self.animation_providers.remove(&id);
    }

    /// Puts a container's children in declarative order, which is also the
    /// order GTK — and so AT-SPI — reports them in.
    fn reorder(&self, parent: Option<NodeId>, window_root: &RnLayout) {
        let content = self.content_of(parent, window_root);
        let mut children: Vec<&TreeNode> = match parent {
            Some(parent) => self.snapshot.children_of(parent).collect(),
            // A snapshot has one parentless node, its root.
            None => self.snapshot.root().into_iter().collect(),
        };
        children.sort_by_key(|node| node.index);
        let mut previous: Option<gtk::Widget> = None;
        for child in children {
            let Some(object) = self.registry.get(child.id) else { continue };
            if object.widget.parent().as_ref() != Some(content.upcast_ref()) {
                continue;
            }
            let in_place = match &previous {
                Some(previous) => object.widget.prev_sibling().as_ref() == Some(previous),
                None => object.widget.prev_sibling().is_none(),
            };
            if !in_place {
                object.widget.insert_after(&content, previous.as_ref());
            }
            previous = Some(object.widget.clone());
        }
    }

    /// Has the radio buttons among `made`, the nodes whose widget this render
    /// made, join the GTK group of their container, so they draw as radios and
    /// AT-SPI reads them as one set.
    ///
    /// A widget joins once and never leaves: GTK does not look whether it is
    /// in a group already, and joining again ties the group's list into a ring
    /// that the next choice goes round for ever. It takes a widget out when
    /// that is disposed of; asked to, it also makes a check box of it.
    fn group_radios(&self, made: &[NodeId]) {
        let radio = |id: NodeId| {
            let node = self.snapshot.get(id).filter(|node| is_radio(node))?;
            let object = self.registry.get(id)?;
            Some((node.parent?, object, object.widget.downcast_ref::<gtk::CheckButton>()?))
        };
        let mut waiting: HashSet<NodeId> = made.iter().copied().collect();
        let mut groups: HashMap<NodeId, gtk::CheckButton> = HashMap::new();
        for id in made {
            let Some((parent, object, check)) = radio(*id) else { continue };
            // A node may have been given two widgets; this is the last.
            if !waiting.remove(id) {
                continue;
            }
            let member = groups.get(&parent).cloned().or_else(|| {
                self.snapshot
                    .children_of(parent)
                    .filter(|node| node.id != *id && !waiting.contains(&node.id))
                    .find_map(|node| radio(node.id).map(|(.., check)| check.clone()))
            });
            if let Some(member) = &member {
                object.quietly(|| check.set_group(Some(member)));
            }
            groups.entry(parent).or_insert_with(|| member.unwrap_or_else(|| check.clone()));
        }
    }

    /// Realizes a node's style, visibility, sensitivity, and opacity.
    fn apply_appearance(&mut self, node: &TreeNode) {
        match self.registry.get(node.id).map(|object| object.widget.clone()) {
            Some(widget) => {
                crate::mappers::apply(&widget, node, MappedProperty::Style, || {
                    self.apply_style_class(node);
                });
            }
            None => self.apply_style_class(node),
        }
        self.apply_opacity(node.id);
        let Some(object) = self.registry.get(node.id) else { return };
        crate::mappers::apply(&object.widget, node, MappedProperty::Visibility, || {
            // Its own, not whether it shows: that is also its parents'.
            if object.widget.get_visible() == node.hidden {
                object.widget.set_visible(!node.hidden);
            }
        });
        if object.widget.get_sensitive() == node.disabled {
            object.widget.set_sensitive(!node.disabled);
        }
        // GTK clips a container's content unless it is told not to.
        if let Some(overflow) = super::controls::overflow_of(node) {
            let overflow = if overflow == rustnative_core::Overflow::Visible {
                gtk::Overflow::Visible
            } else {
                gtk::Overflow::Hidden
            };
            if object.widget.overflow() != overflow {
                object.widget.set_overflow(overflow);
            }
        }
        // A widget without a cursor of its own shows its parent's, which is
        // "the nearest declared cursor walking up" by construction.
        let cursor = node.cursor.map(cursor_name);
        if object.widget.cursor().and_then(|cursor| cursor.name()).as_deref() != cursor {
            object.widget.set_cursor_from_name(cursor);
        }
        // A container that declares itself focusable takes focus like a
        // control does: from Tab (GTK's traversal) and from a click.
        if Self::is_container(node.kind) {
            let focusable = node.accessibility.is_focusable() && !node.disabled;
            let focus_target =
                object.content.as_ref().map_or(&object.widget, |content| content.upcast_ref());
            if focus_target.is_focusable() != focusable {
                focus_target.set_focusable(focusable);
                focus_target.set_focus_on_click(focusable);
            }
        } else if is_pressed(node) {
            // Of these GTK's own widget has the focus itself, whatever the node
            // says of it: as a row of which only the current one takes it.
            let focusable = node.accessibility.is_focusable();
            if object.widget.is_focusable() != focusable {
                object.widget.set_focusable(focusable);
            }
        }
        let window = self.window;
        if let Some(object) = self.registry.get_mut(node.id) {
            crate::gtk::input::sync_drop_target(object, node, window);
        }
    }

    /// Lays the window out at `size` and places the widgets whose geometry
    /// the pass may have changed (every widget after a full pass), and
    /// those whose direction changed (L3-F30).
    pub(crate) fn relayout(&mut self, window_root: &RnLayout, size: Size) {
        let changed = self.lay_out(size);
        let lists = !self.virtual_lists.is_empty();
        let turned = self.directions.settle(&self.snapshot, self.direction);
        let everything = self.placed.is_empty() || changed.len() >= self.snapshot.len();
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
        let output = self.layout_cache.result();
        for id in &changed {
            rustnative_core::perf::visit(1);
            match output.rects.get(id) {
                Some(rect) => self.layout.insert(*id, *rect),
                None => self.layout.remove(id),
            };
            match output.content_sizes.get(id) {
                Some(size) => self.content_sizes.insert(*id, *size),
                None => self.content_sizes.remove(id),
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
        // Layout is where a node's position and size change, so it is where
        // their transitions begin.
        self.collect_geometry_transitions(&physical, &rebased);
        for node in ids.iter().filter_map(|id| self.snapshot.get(*id)) {
            rustnative_core::perf::visit(1);
            let Some(object) = self.registry.get(node.id) else { continue };
            // The layout engine mirrors where widgets go; GTK mirrors what
            // is drawn inside each one (text alignment, a check box's side).
            let direction = LayoutResult::direction_of(&self.snapshot, self.direction, node.id);
            let text =
                if direction.is_rtl() { gtk::TextDirection::Rtl } else { gtk::TextDirection::Ltr };
            // An adjustment counts from the left whichever way its container
            // reads: how far it is scrolled from its start is read before the
            // container turns, and said again once it has.
            let kept = (object.content.is_some() && object.widget.direction() != text)
                .then(|| scroll_offset(&self.registry, node.id));
            controls::turn(object, text);
            let Some(rect) = physical.get(&node.id).copied() else { continue };
            let container = self.content_of(node.parent, window_root);
            // Whatever animates the node's geometry wins until it ends.
            container.place(&object.widget, self.animated.rect_for(node.id, rect));
            self.placed.insert(node.id, rect);
            if let (Some(content), true) = (&object.content, controls::scrolls(node)) {
                let content_size = self.content_sizes.get(&node.id).copied().unwrap_or_default();
                if let Some(list) = content.downcast_ref::<RnList>() {
                    let origin = self.origins.get(&node.id).copied().unwrap_or_default();
                    list.set_extent(content_size, origin);
                    let held = self.snapshot.children_of(node.id).filter_map(|child| {
                        let index = child.item_index.unwrap_or(child.index);
                        let by = self.virtual_lists.beyond(node.id, index, origin);
                        let widget = &self.registry.get(child.id)?.widget;
                        (by != (0, 0)).then(|| (widget.downgrade(), by))
                    });
                    list.set_beyond(held.collect());
                } else {
                    content.set_inset(self.layout_cache.result().host_inset(node.id, direction));
                    content.set_content_size(Some((
                        i32::try_from(content_size.width).unwrap_or(i32::MAX).max(rect.width),
                        i32::try_from(content_size.height).unwrap_or(i32::MAX).max(rect.height),
                    )));
                }
            }
            if let (Some(offset), Some(scrolled)) = (kept, self.scrolled(node.id)) {
                scroll_to(&scrolled.hadjustment(), offset.x, from_right(&scrolled));
            }
        }
        if lists {
            self.resolve_anchors();
            self.update_visible_ranges();
        }
    }

    /// Runs layout, and once more if measuring a virtual list's realized
    /// items moved any of its offsets (bounded: a measurement does not
    /// depend on where the item was placed).
    /// Returns the nodes the passes laid out or removed.
    fn lay_out(&mut self, size: Size) -> HashSet<NodeId> {
        let measurer = GtkMeasurer::new(&self.prototypes, &self.styles);
        let Self { engine, layout_cache, snapshot, virtual_lists, .. } = self;
        // Every diff was absorbed as it was applied, so no diff here: the
        // cache lays out only what those diffs can have moved (L3-F30).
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

    /// Scrolls each virtual list back to its anchored item, now that the
    /// new tree is laid out: an insertion above the viewport grows the list
    /// upward instead of sliding what the person is looking at.
    fn resolve_anchors(&mut self) {
        let Self { virtual_lists, snapshot, .. } = self;
        let offsets = virtual_lists.resolve_anchors(|node| index_of(snapshot, node));
        for (id, offset) in offsets {
            let Some(scrolled) = self.scrolled(id) else { continue };
            // The adjustments already reach as far as the list does now
            // (`RnList::set_extent`).
            scroll_to(&scrolled.hadjustment(), offset.x, from_right(&scrolled));
            scroll_to(&scrolled.vadjustment(), offset.y, false);
        }
    }

    /// Recomputes every virtual list's visible range from where it is now
    /// scrolled and how big its viewport is; changes wait in
    /// [`Self::take_range_changes`].
    pub(crate) fn update_visible_ranges(&mut self) {
        let Self { virtual_lists, layout, registry, .. } = self;
        virtual_lists
            .update_ranges(|id| layout.get(&id).copied(), |id| scroll_offset(registry, id));
    }

    /// Whether the virtual lists `id` is in show it.
    pub(crate) fn in_view(&self, id: NodeId) -> bool {
        self.virtual_lists.shows(
            &self.snapshot,
            id,
            |list| self.layout.get(&list).copied(),
            |list| scroll_offset(&self.registry, list),
        )
    }

    /// Virtual lists that need a different window of items, for the
    /// registry to report to their components.
    pub(crate) fn take_range_changes(&mut self) -> Vec<(NodeId, VirtualRange)> {
        self.virtual_lists.take_changes()
    }

    /// The scrolled window realizing `id`, if it scrolls.
    fn scrolled(&self, id: NodeId) -> Option<gtk::ScrolledWindow> {
        self.registry.get(id)?.widget.clone().downcast::<gtk::ScrolledWindow>().ok()
    }

    /// Has the widget of `id` show what its node says, after a person changed
    /// it and the component may have decided otherwise.
    pub(crate) fn show_again(&self, id: NodeId) {
        let Some(node) = self.snapshot.get(id) else { return };
        let show = |node: &TreeNode| {
            if let Some(object) = self.registry.get(node.id) {
                controls::update(object, node);
            }
        };
        show(node);
        // Choosing a radio button took the choice from another.
        if let Some(parent) = node.parent.filter(|_| is_radio(node)) {
            self.snapshot.children_of(parent).filter(|other| is_radio(other)).for_each(show);
        }
    }

    /// The widget realizing `id`.
    pub(crate) fn widget(&self, id: NodeId) -> Option<&gtk::Widget> {
        self.registry.get(id).map(|object| &object.widget)
    }

    /// Releases every widget.
    pub(crate) fn release(&mut self) {
        let ids: Vec<NodeId> = self.registry.iter().map(|(id, _)| id).collect();
        for id in ids {
            self.remove(id);
        }
        self.snapshot = TreeSnapshot::default();
        self.layout_cache.clear();
    }

    /// Whether `kind` is a container (its focusability is the framework's).
    pub(crate) const fn is_container(kind: NodeKind) -> bool {
        matches!(kind, NodeKind::Column | NodeKind::Row)
    }
}

/// Which parked widgets a node can take back: a row and a column are the
/// same widget.
const fn slot(kind: NodeKind) -> NodeKind {
    match kind {
        NodeKind::Row => NodeKind::Column,
        other => other,
    }
}

/// Whether `node` is a button, a check box or a radio button. (GTK's switch is
/// inside the widget of its node.)
fn is_pressed(node: &TreeNode) -> bool {
    use rustnative_core::Control::{Checkbox, Radio};
    node.kind == NodeKind::Button || matches!(node.control, Some(Checkbox { .. } | Radio { .. }))
}

fn is_radio(node: &TreeNode) -> bool {
    matches!(node.control, Some(rustnative_core::Control::Radio { .. }))
}

/// Whether `node` is inside a virtual list in `snapshot`, and so
/// interchangeable with the rows around it.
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

/// Where the container realizing `id` is scrolled to.
fn scroll_offset(registry: &super::NativeRegistry, id: NodeId) -> ScrollOffset {
    let Some(scrolled) = registry
        .get(id)
        .and_then(|object| object.widget.downcast_ref::<gtk::ScrolledWindow>().cloned())
    else {
        return ScrollOffset::default();
    };
    ScrollOffset::new(
        offset_of(&scrolled.hadjustment(), from_right(&scrolled)),
        offset_of(&scrolled.vadjustment(), false),
    )
}
