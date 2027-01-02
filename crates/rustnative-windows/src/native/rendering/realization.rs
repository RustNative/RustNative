//! The renderer proper: applies a `TreeDiff` to native objects, then runs
//! layout and positions them.
//!
//! [`Renderer`] is a **coordinator**, in the sense the standards audit's
//! P1.21 finding uses the word: it sequences the phases of a render and
//! owns the state that spans them (the current snapshot, the layout
//! rectangles), and it delegates every phase's actual work to the module
//! that owns that phase's invariants. Control creation lives in
//! [`super::controls`], GDI resources in [`super::styling`], semantics in
//! [`super::accessibility`], viewport transforms in [`super::scrolling`].
//!
//! # Phase order
//!
//! ```text
//! render(root)
//!   ├─ snapshot the declarative tree, resolving theme styles
//!   ├─ diff against the previous snapshot
//!   ├─ apply each operation   → controls / styling / accessibility
//!   ├─ put what was made or moved where the tree has it among its siblings
//!   └─ if the diff touched geometry, relayout
//!         ├─ measure the window's client area
//!         ├─ run the platform-independent layout engine
//!         ├─ reconcile scroll offsets against the new ranges
//!         └─ position every native object
//! ```
//!
//! Layout deliberately runs *after* the whole native tree is reconciled,
//! never interleaved with it: every object that will exist this frame
//! exists before any of them is positioned, so geometry does not depend on
//! the order operations happened to arrive in.

use std::collections::{BTreeSet, HashMap, HashSet};

use rustnative_core::{
    AnimatedProperty, AnimatedValue, Control, ControlState, Frame, InputInterest, LayoutCache,
    LayoutEngine, LayoutResult, NodeId, NodeKind, Overflow, Point, Rect, Scalar, ScrollPort, Size,
    StyleOverride, Theme, TransitionRequest, TreeDiff, TreeNode, TreeOp, TreeSnapshot,
    VirtualRange, VisualStyle, scroll_into_view,
};
use windows_sys::Win32::Foundation::{HWND, WPARAM};
use windows_sys::Win32::Graphics::Gdi::HFONT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_PARENT, GWL_STYLE, GetAncestor, GetParent, GetWindowLongPtrW, HWND_TOP, SW_HIDE, SW_SHOWNA,
    SendMessageW, SetParent, ShowWindow, WM_GETFONT, WM_SETFONT, WS_VISIBLE,
};

use super::super::measure::WindowsIntrinsicMeasurer;
use super::super::registry::{NativeObject, NativeObjectRegistry};
use super::super::user_data::BackgroundColorSlot;
use super::super::util::{
    client_rect, enable_window, focus_window, focused_window, invalidate, is_empty_in_minimized,
    is_minimized, within,
};
use super::super::win32::{best_effort, informational};
use super::accessibility::AccessibilityBridge;
use super::animated::AnimatedOverrides;
use super::controls;
use super::placing::{HeldDrawing, put, put_all, put_all_behind};
use super::pool::ControlPool;
use super::scrolling::{ScrollState, dimension_to_u32};
use super::styling::{ControlStyle, StyleCache};
use super::virtual_list::VirtualLists;
use crate::Error;

/// Where a node's window is to be ([`Renderer::place_node`]).
struct Placed {
    hwnd: HWND,
    /// In device pixels, from where its parent's content host begins; none if
    /// it is there.
    to: Option<Rect>,
    /// Whether its window is another part of its container now.
    reshaped: bool,
    /// All of a container, in logical pixels.
    content: Option<Rect>,
    /// A list box that is to be moved and shows none of its entries yet.
    unseen_list: Option<HWND>,
}

impl Placed {
    fn to_move(&self) -> Option<(HWND, Rect)> {
        Some((self.hwnd, self.to?))
    }
}

/// Reconciles one window's native Win32 objects against the framework's
/// declarative tree.
#[derive(Debug)]
pub(crate) struct Renderer {
    /// Every native object this window owns, in both directions.
    pub(crate) registry: NativeObjectRegistry,
    /// Realized visual styles and live interaction state.
    pub(crate) styles: StyleCache,
    /// The tree currently realized natively, and the baseline the next
    /// render diffs against.
    pub(crate) snapshot: TreeSnapshot,
    /// Set while a render runs and cleared when it finishes: still set at
    /// the next render means a panic or an error interrupted the last one
    /// half-applied (L6-F23).
    interrupted: bool,
    /// Set when a window the keyboard was in was moved into another, until
    /// [`Renderer::take_keyboard_moved`].
    keyboard_moved: bool,
    layout: HashMap<NodeId, Rect>,
    /// The rectangle each object was last moved to, with the object it was
    /// — so a relayout moves only what moved. Moving every object on every
    /// relayout cost 4–10 ms a click on a form of forty rows (`PLAN.md`
    /// Milestone 42's input-latency budget).
    positioned: HashMap<NodeId, (isize, Rect)>,
    /// Where each container's content host was last moved to, in device
    /// pixels, with the host and how large the window around it was: a
    /// scroll that moves two thousand containers moves none of what is
    /// inside each.
    hosted: HashMap<NodeId, (isize, Rect, Size)>,
    /// Per-frame animated values — see `rendering::animated`.
    animated: AnimatedOverrides,
    /// Transitions the last render or layout pass found, waiting for
    /// `native::animation` to start them.
    pending_transitions: Vec<TransitionRequest>,
    /// Nodes that arrived in place of one with the same shared identity,
    /// waiting for layout to say where they move to (`C25`).
    matched: Vec<rustnative_core::MatchedGeometry>,
    /// Nodes removed since the last time animation state was reconciled.
    removed_nodes: Vec<NodeId>,
    /// Nodes whose rectangle counts from elsewhere since then, and by how
    /// much that changed it: their list's origin moved.
    rebased: Vec<(NodeId, Point)>,
    scroll: ScrollState,
    /// Each virtual list's measured extents and current visible range — see
    /// `rendering::virtual_list`.
    pub(crate) virtual_lists: VirtualLists,
    /// The windows of rows that left, for the rows that come — see
    /// `rendering::pool`.
    pool: ControlPool,
    /// The mappers that ever ran on a node's object, for each on which any
    /// did (`mappers::applying`).
    mapped: HashMap<NodeId, BTreeSet<u64>>,
    /// Each native surface's last reported size, so a relayout that did not
    /// change it does not tell the application to rebuild its swapchain.
    /// The size and DPI each surface was last reported at.
    surface_sizes: HashMap<NodeId, (Size, u32)>,
    /// The DPI the current layout was applied at (`crate::native::dpi`):
    /// layout is logical, native geometry is this many dots per 96.
    scale_dpi: u32,
    /// The width and height of the client area last laid out in, in device
    /// pixels: a minimized window has none, and comes back with what it had.
    client: (i32, i32),
    /// Set when the system settings styles follow changed.
    restyle_all: bool,
    /// Surface size changes not yet reported (see
    /// [`Renderer::take_surface_changes`]).
    surface_changes: Vec<SurfaceChange>,
    /// The semantic projection onto Win32 (tab stops, MSAA annotations) and
    /// UI Automation — see `rendering::accessibility` and `native::uia`.
    pub(crate) accessibility: AccessibilityBridge,
    layout_engine: LayoutEngine,
    /// What layout keeps between passes, so a render lays out only what
    /// its diff can have moved (L3-F30).
    layout_cache: LayoutCache,
    /// Right-to-left, as applied to the native objects (see
    /// `rendering::direction`).
    pub(crate) direction: super::direction::DirectionState,
    /// The nodes that take gamepad input (see `input::gamepad`).
    pub(crate) gamepad_nodes: std::collections::HashSet<NodeId>,
    /// The nodes whose windows this render made or moved, for
    /// [`Self::order_windows`].
    unordered: Vec<NodeId>,
}

impl Renderer {
    /// A node's laid-out size, if it has been laid out.
    pub(crate) fn layout_size(&self, id: NodeId) -> Option<Size> {
        self.layout.get(&id).copied().map(Rect::size)
    }

    /// Every laid-out node's rectangle, in its parent's coordinates.
    pub(crate) const fn layout_rects(&self) -> &HashMap<NodeId, Rect> {
        &self.layout
    }

    /// The snapshot currently realized.
    pub(crate) fn snapshot(&self) -> &TreeSnapshot {
        &self.snapshot
    }

    pub(crate) fn new() -> Self {
        Self {
            registry: NativeObjectRegistry::default(),
            styles: StyleCache::default(),
            snapshot: TreeSnapshot::default(),
            interrupted: false,
            keyboard_moved: false,
            layout: HashMap::new(),
            positioned: HashMap::new(),
            hosted: HashMap::new(),
            animated: AnimatedOverrides::default(),
            pending_transitions: Vec::new(),
            matched: Vec::new(),
            removed_nodes: Vec::new(),
            rebased: Vec::new(),
            scroll: ScrollState::default(),
            virtual_lists: VirtualLists::default(),
            pool: ControlPool::default(),
            mapped: HashMap::new(),
            surface_sizes: HashMap::new(),
            scale_dpi: crate::native::dpi::BASELINE_DPI,
            client: (0, 0),
            restyle_all: false,
            surface_changes: Vec::new(),
            accessibility: AccessibilityBridge::default(),
            layout_engine: LayoutEngine,
            layout_cache: LayoutCache::default(),
            direction: super::direction::DirectionState::default(),
            gamepad_nodes: std::collections::HashSet::new(),
            unordered: Vec::new(),
        }
    }

    /// Reconciles the native tree against `root`, then relayouts if the
    /// change could have affected geometry.
    pub(crate) fn render(
        &mut self,
        root: &rustnative_core::Node,
        window: HWND,
        theme: &Theme,
    ) -> Result<(), Error> {
        // Which item each list is scrolled to, captured against the tree
        // that is still on screen, before the snapshot moves on: once the
        // operations below have run, the items that answered that question
        // may be gone.
        self.capture_anchors();
        // The snapshot is brought up to date in place, visiting only what
        // changed (L3-F30); on an error it stays as it was.
        let diff = self.snapshot.update(root, Some(theme)).map_err(|error| match error {
            rustnative_core::TreeError::DuplicateNodeId(id) => Error::DuplicateNodeId { node: id },
            rustnative_core::TreeError::TooDeep { limit } => Error::TreeTooDeep { limit },
        })?;
        self.layout_cache.absorb(&self.snapshot, &diff);

        self.interrupted = true;
        self.styles.set_theme(theme.clone());
        let restyle_all = std::mem::take(&mut self.restyle_all);
        let layout_invalidated = diff.invalidates_layout();
        if !layout_invalidated {
            // Nothing moved, so no list needs putting back.
            self.virtual_lists.forget_anchors();
        }
        // Before the operations: removing a node forgets its rectangle.
        self.matched = rustnative_core::matched_geometry_of(&diff, &self.layout, &self.snapshot);
        // The writes these make to the native controls are muted where they
        // happen (`controls::update_text`, `native_controls::sync`,
        // `tabs::select`); mappers and foreign factories run unmuted.
        let focused = self.holder_of_focus(window);
        // A node that stays may leave a container that goes or is replaced,
        // which Windows destroys with all that is inside: it is taken out
        // first, and put where it belongs at its own operation, the last.
        for operation in diff.operations() {
            if let TreeOp::Move { id, parent, .. } = operation
                && diff.previous(*id).is_some_and(|old| old.parent != *parent)
            {
                self.reparent(*id, None, window);
            }
        }
        let removed = diff
            .operations()
            .iter()
            .filter_map(|operation| match operation {
                TreeOp::Remove(node) => Some((node.id, node.parent)),
                _ => None,
            })
            .collect();
        self.pool.begin();
        let leaving = Leaving { resting: self.resting_rows(&diff, &removed), removed };
        for operation in diff.operations() {
            self.apply_operation(operation, &leaving, window)?;
        }
        self.settle_pool(window);
        self.order_windows();

        self.collect_appearance_transitions(&diff);
        // A system setting changed (high contrast, text scale): every
        // realized style follows it, on the objects that already exist.
        if restyle_all {
            for node in self.snapshot.nodes().cloned().collect::<Vec<_>>() {
                self.apply_control_style(&node);
            }
        }
        self.virtual_lists.sync_changes(&diff);
        self.direction.note(&diff);
        crate::native::input::gamepad::note(&mut self.gamepad_nodes, &diff);
        if self.accessibility.commit(window, &self.snapshot, &diff, &self.registry) {
            crate::native::uia::schedule(window);
        }
        // Interaction state (hover, press, focus) for nodes that no longer
        // exist would otherwise accumulate for the life of the window.
        let snapshot = &self.snapshot;
        self.styles.retain_interaction(|id| snapshot.contains(id));
        if layout_invalidated || restyle_all {
            self.relayout(window);
        }
        self.pool.swap();
        // The window has the keyboard when the node that had it can no longer
        // use it, as when that is gone (`destroy`), and `sync_focus` tells the
        // node. Windows leaves it in what a hidden or disabled container
        // holds, gives it to the container around a hidden control, and to
        // nobody when a control is disabled.
        if focused.is_some_and(|id| {
            self.snapshot.contains(id) && !crate::native::input::takes_keys(&self.snapshot, id)
        }) {
            focus_window(window);
        }
        self.interrupted = false;
        Ok(())
    }

    /// The node the keyboard is in, also where it is in a window its control
    /// has beside or inside its own. Only such a window costs a walk: every
    /// render asks this, mostly with the keyboard in `window` itself, in a
    /// node's control or in another window.
    fn holder_of_focus(&self, window: HWND) -> Option<NodeId> {
        let focus = focused_window();
        if within(window, std::iter::once(focus as isize)).is_empty() {
            return None;
        }
        self.registry.id_for_hwnd(focus).or_else(|| {
            let holds = |node: &&TreeNode| {
                let object = self.registry.get(node.id);
                object.is_some_and(|object| object.content_hwnd().is_none() && has_focus(object))
            };
            self.snapshot.nodes().find(holds).map(|node| node.id)
        })
    }

    /// Whether the last render stopped half-way, leaving native objects
    /// the snapshot may not describe.
    pub(crate) const fn interrupted(&self) -> bool {
        self.interrupted
    }

    /// Destroys every native object and forgets the realized tree, so the
    /// next render builds the window's content from nothing rather than
    /// diffing against a half-applied one (L6-F23, the L6-F2 shape). Keeps
    /// what belongs to the window rather than to its content: its DPI and its
    /// size.
    pub(crate) fn start_over(&mut self) {
        // Windows the application lent are handed back first: dropping the
        // registry destroys containers, and with them anything still
        // parented inside.
        self.registry.release_what_outlives_the_window();
        let (scale_dpi, client) = (self.scale_dpi, self.client);
        let fresh = Self { scale_dpi, client, ..Self::new() };
        // Dropping the old renderer's registry destroys its windows.
        *self = fresh;
    }

    /// Records the system settings styles follow; a change restyles every
    /// node and lays the window out again at the next render.
    pub(crate) fn set_host_settings(
        &mut self,
        host: super::styling::HostSettings,
        locale: rustnative_core::Locale,
    ) {
        let relocated = self.styles.set_locale(locale);
        if self.styles.set_host_settings(host) || relocated {
            self.restyle_all = true;
        }
    }

    /// Runs layout for the whole window and applies the result to every
    /// native object.
    pub(crate) fn relayout(&mut self, window: HWND) {
        let read_client_rect = client_rect(window);
        // Best effort: a zeroed `RECT` lays the tree out at zero size,
        // which is the correct result for a window with no client area
        // (mid-destruction) and self-corrects on the next `WM_SIZE`.
        best_effort(
            read_client_rect.is_some(),
            "GetClientRect(window)",
            "layout falls back to a zero-size client",
        );
        let client = read_client_rect.unwrap_or_default();
        let client = (client.right - client.left, client.bottom - client.top);
        if !is_minimized(window) && !is_empty_in_minimized(window, client) {
            self.client = client;
        }
        let (width, height) = self.client;

        // Win32 reports device pixels; layout runs in logical ones.
        let dpi = crate::native::dpi::dpi_of(window);
        self.set_scale_dpi(dpi);
        let size = Size::new(
            dimension_to_u32(crate::native::dpi::to_logical(width, dpi)),
            dimension_to_u32(crate::native::dpi::to_logical(height, dpi)),
        );
        let measurer =
            WindowsIntrinsicMeasurer { window, text_scale: self.styles.text_scale(), dpi };
        let mut changed = self.measure_and_lay_out(size, &measurer);
        // A pass that laid everything out (the first, or a new measurer)
        // places everything; otherwise only what it laid out can have moved.
        let everything = changed.len() >= self.snapshot.len() || self.positioned.is_empty();

        self.collect_geometry_transitions(&changed);
        let result = self.layout_cache.result();
        for id in &changed {
            match result.rects.get(id) {
                Some(rect) => {
                    self.layout.insert(*id, *rect);
                }
                None => {
                    self.layout.remove(id);
                }
            }
        }
        let snapshot = &self.snapshot;
        // Only a container this pass laid out can have a new range.
        self.scroll.adopt_changes(result, &changed, |id| snapshot.contains(id));
        if !self.virtual_lists.is_empty() {
            // Placed below, with what this pass laid out.
            changed.extend(self.resolve_anchors());
            self.update_visible_ranges();
        }

        // Direction before geometry: a parent's mirroring decides how the
        // positions given to its children are read.
        for id in self.direction.apply(window, &self.snapshot, &self.registry) {
            self.positioned.remove(&id);
            self.hosted.remove(&id);
            changed.insert(id);
        }

        // Layout is a distinct phase: only after the native tree is fully
        // reconciled do we apply geometry to every object. This makes layout
        // independent of reconciliation order.
        let ids: Vec<NodeId> = if everything {
            self.snapshot.nodes().map(|node| node.id).collect()
        } else {
            changed.into_iter().collect()
        };
        for id in &ids {
            self.position_node(*id);
        }
        // Only a node this pass laid out can be a surface whose size changed.
        self.collect_surface_changes_of(ids);
    }

    /// Queues a `SurfaceResized` for every native surface whose laid-out
    /// size or DPI differs from the one last reported (after a DPI change:
    /// every surface already reported).
    pub(crate) fn collect_surface_changes(&mut self) {
        let surfaces = self.surface_sizes.keys().copied().collect::<Vec<_>>();
        self.collect_surface_changes_of(surfaces);
    }

    /// [`Self::collect_surface_changes`] for the surfaces among `ids` —
    /// including a surface reported for the first time.
    fn collect_surface_changes_of(&mut self, ids: Vec<NodeId>) {
        let snapshot = &self.snapshot;
        self.surface_sizes.retain(|id, _| snapshot.contains(*id));
        for (id, object) in
            ids.into_iter().filter_map(|id| self.registry.get(id).map(|object| (id, object)))
        {
            let NativeObject::Surface { hwnd, id: surface } = object else {
                continue;
            };
            let Some(rect) = self.layout.get(&id) else {
                continue;
            };
            let size = rect.size();
            // What layout asks too: the size and the scale are of one DPI.
            let dpi = crate::native::dpi::dpi_of(*hwnd);
            // Reported again when either changes: a DPI change without a
            // size change still changes what a swapchain must render at.
            if self.surface_sizes.insert(id, (size, dpi)) == Some((size, dpi)) {
                continue;
            }
            #[allow(
                clippy::cast_precision_loss,
                reason = "a DPI value, far below f32's exact range"
            )]
            let scale = dpi as f32 / 96.0;
            self.surface_changes.push(SurfaceChange {
                node: id,
                surface: *surface,
                size,
                scale_factor: Scalar::new(scale),
            });
        }
    }

    /// The DPI native geometry is placed at; a change restyles every node,
    /// because fonts are realized at it, and moves every object again.
    fn set_scale_dpi(&mut self, dpi: u32) {
        if self.scale_dpi != dpi {
            self.scale_dpi = dpi;
            self.positioned.clear();
            self.hosted.clear();
            if self.styles.set_dpi(dpi) {
                for node in self.snapshot.nodes().cloned().collect::<Vec<_>>() {
                    self.apply_control_style(&node);
                }
            }
        }
        self.scroll.set_dpi(dpi);
    }

    /// The DPI native geometry is placed at.
    pub(crate) const fn scale_dpi(&self) -> u32 {
        self.scale_dpi
    }

    /// Native surfaces whose size changed, for the runtime to report.
    pub(crate) fn take_surface_changes(&mut self) -> Vec<SurfaceChange> {
        std::mem::take(&mut self.surface_changes)
    }

    /// Runs layout, and runs it once more if measuring the realized items
    /// of a virtual list moved any of that list's offsets.
    ///
    /// The second pass is bounded, not a loop: an item's measured extent
    /// does not depend on where the list decided to put it, so once those
    /// measurements are recorded, laying out again produces the same ones
    /// and the pass is idempotent. See
    /// [`rustnative_core::MeasuredItem`](rustnative_core::MeasuredItem).
    fn measure_and_lay_out(
        &mut self,
        size: Size,
        measurer: &WindowsIntrinsicMeasurer,
    ) -> std::collections::HashSet<NodeId> {
        let Self { layout_engine, layout_cache, snapshot, virtual_lists, .. } = self;
        // Every diff was absorbed as it was applied, so no diff here.
        layout_engine.relayout(
            layout_cache,
            snapshot,
            size,
            measurer,
            virtual_lists.extents(),
            None,
        );
        let mut changed = layout_cache.changed().clone();
        let items = layout_cache.result().measured_items.clone();
        if virtual_lists.record(&items) {
            let extents = virtual_lists.extents();
            layout_engine.relayout(layout_cache, snapshot, size, measurer, extents, None);
            changed.extend(layout_cache.changed().iter().copied());
        }
        changed
    }
    /// Remembers which item sits at the top of each virtual list's
    /// viewport, so the render about to run can be made to leave it there.
    fn capture_anchors(&mut self) {
        if self.virtual_lists.is_empty() {
            return;
        }
        let Self { virtual_lists, scroll, snapshot, .. } = self;
        virtual_lists
            .capture_anchors(|id| scroll.offset(id), |list, index| item_at(snapshot, list, index));
    }

    /// Puts each virtual list back where its anchored item is, now that the
    /// new tree is laid out.
    ///
    /// This is what makes an insertion above the viewport grow the list
    /// upward instead of sliding its content: the anchored node keeps its
    /// identity across the render, so the offset follows it to whatever
    /// item index it now occupies. Returns the lists it scrolled.
    fn resolve_anchors(&mut self) -> Vec<NodeId> {
        let Self { virtual_lists, snapshot, .. } = self;
        let mut offsets = virtual_lists.resolve_anchors(|node| index_of(snapshot, node));
        offsets.retain(|(id, offset)| self.scroll.scroll_to(*id, *offset));
        offsets.into_iter().map(|(id, _)| id).collect()
    }

    /// Puts the content host of the container `id`, laid out at `rect`, where
    /// it is scrolled to, and its children again if it begins elsewhere now.
    fn place_content(&mut self, id: NodeId, rect: Rect) {
        let Some(NativeObject::Container { viewport, content }) = self.registry.get(id) else {
            return;
        };
        let (viewport, content) = (*viewport, *content);
        let elsewhere = self.scroll.settle(id, rect);
        // Nobody sees the host at its new place and its children not.
        let held = elsewhere.then(|| HeldDrawing::of(viewport));
        let (host, around) = (self.scroll.host(id, rect), self.scroll.window_size(id, rect));
        let to = (content as isize, host, around);
        if self.hosted.get(&id) != Some(&to) {
            let moved = put(content, host);
            if moved {
                self.hosted.insert(id, to);
            } else {
                self.hosted.remove(&id);
            }
            // Best effort: a failed reposition leaves the content host where
            // it was, so the container shows a stale scroll position until the
            // next scroll or relayout — degraded, but not incorrect, and there
            // is no caller that could act on the failure.
            best_effort(moved, "SetWindowPos(scroll content)", "the viewport shows a stale offset");
        }
        if elsewhere {
            let children = self.snapshot.child_ids(id).to_vec();
            let placed: Vec<_> = children
                .into_iter()
                .filter_map(|child| Some((child, self.place_node(child)?)))
                .collect();
            let windows: Vec<_> =
                placed.iter().filter_map(|(_, placed)| placed.to_move()).collect();
            let moved = put_all(&windows);
            best_effort(moved, "SetWindowPos(layout)", "a control keeps its previous geometry");
            for (child, placed) in placed {
                self.follow(child, &placed);
            }
        }
        drop(held);
    }

    /// Recomputes every virtual list's visible range from where it is now
    /// scrolled and how big its viewport now is.
    fn update_visible_ranges(&mut self) {
        let Self { virtual_lists, scroll, layout, .. } = self;
        virtual_lists.update_ranges(|id| layout.get(&id).copied(), |id| scroll.offset(id));
    }

    /// Whether the virtual lists `id` is in show it.
    pub(crate) fn in_view(&self, id: NodeId) -> bool {
        self.virtual_lists.shows(
            &self.snapshot,
            id,
            |list| self.layout.get(&list).copied(),
            |list| self.scroll.offset(list),
        )
    }

    /// Virtual lists that need a different window of items realized, for
    /// the runtime to report to their components.
    ///
    /// Detecting this here is deliberate, for the same reason transitions
    /// are: this is the only place that knows both the scroll offsets and
    /// the laid-out viewports. Dispatching belongs to `native::virtual_list`.
    pub(crate) fn take_range_changes(&mut self) -> Vec<(NodeId, VirtualRange)> {
        self.virtual_lists.take_changes()
    }

    /// Scrolls a container by a wheel/keyboard delta, without rerendering.
    pub(crate) fn scroll_container(&mut self, id: NodeId, delta_x: i32, delta_y: i32) {
        if self.overflow_of(id) != Some(Overflow::Scroll) {
            return;
        }
        if self.scroll.scroll_by(id, delta_x, delta_y) {
            let Some(rect) = self.layout.get(&id).copied() else {
                return;
            };
            self.place_content(id, rect);
            // Scrolling inside a range changes nothing here; crossing out
            // of one queues the change the runtime then reports.
            if !self.virtual_lists.is_empty() {
                self.update_visible_ranges();
            }
        }
    }

    /// Scrolls the containers around `id` so that it is seen
    /// ([`scroll_into_view`]), without rerendering.
    pub(crate) fn reveal(&mut self, id: NodeId) {
        // From the window's root down to the node: where each is drawn on the
        // screen, mirrored where Windows mirrors it, and what the node is
        // seen through.
        let mut path = vec![id];
        while let Some(parent) =
            path.last().and_then(|id| self.snapshot.get(*id)).and_then(|node| node.parent)
        {
            path.push(parent);
        }
        path.reverse();
        let result = self.layout_cache.result();
        let base = self.direction.base();
        let mut origin = Point::new(0, 0);
        let mut around = Vec::new();
        for (depth, &id) in path.iter().enumerate() {
            let Some(rect) = result.physical_rect(&self.snapshot, base, id) else { return };
            let at = origin.moved_by(Point::new(rect.x, rect.y));
            let overflow = self.overflow_of(id).unwrap_or_default();
            let direction = LayoutResult::direction_of(&self.snapshot, base, id);
            let (offset, from) = (self.scroll.offset(id), self.scroll.origin(id));
            let range = self.scroll.range(id);
            let beyond = path
                .get(depth + 1)
                .and_then(|child| index_of(&self.snapshot, *child))
                .map_or((0, 0), |index| self.virtual_lists.beyond(id, index, from));
            let viewport = Rect::new(at.x, at.y, rect.width, rect.height);
            around.push((id, ScrollPort { viewport, direction, offset, beyond, range, overflow }));
            origin = at.moved_by(offset.physical_shift(from, direction));
        }
        let Some((_, target)) = around.pop() else { return };
        around.reverse();
        let offsets = scroll_into_view(target.viewport, around.iter().map(|(_, port)| *port));
        for ((id, port), offset) in around.into_iter().zip(offsets) {
            if offset != port.offset && self.scroll.scroll_to(id, offset) {
                self.place_content(id, port.viewport);
            }
        }
        if !self.virtual_lists.is_empty() {
            self.update_visible_ranges();
        }
    }

    /// Walks up from `hwnd` to the nearest node whose container is
    /// scrollable, which is the one a wheel event over `hwnd` should move.
    pub(crate) fn scrollable_ancestor(&self, hwnd: HWND) -> Option<NodeId> {
        let mut current = hwnd;
        while !current.is_null() {
            if let Some(id) = self.registry.id_for_hwnd(current)
                && self.overflow_of(id) == Some(Overflow::Scroll)
            {
                return Some(id);
            }
            // SAFETY: `current` was just checked non-null and is a live
            // HWND (either the caller's starting handle or a value
            // `GetParent` itself previously returned); a null return
            // (checked at the top of the loop) is the documented
            // "no parent" signal.
            current = unsafe { GetParent(current) };
        }
        None
    }

    /// The nearest scrollable container strictly between `hwnd` and the
    /// node `stop` (walking outward), if any — the one a wheel event over
    /// `hwnd` should scroll instead of reaching `stop`.
    pub(crate) fn scrollable_ancestor_below(&self, hwnd: HWND, stop: NodeId) -> Option<NodeId> {
        let mut current = hwnd;
        while !current.is_null() {
            if let Some(id) = self.registry.id_for_hwnd(current) {
                if id == stop {
                    return None;
                }
                if self.overflow_of(id) == Some(Overflow::Scroll) {
                    return Some(id);
                }
            }
            // SAFETY: `current` was just checked non-null and is a live
            // HWND (the caller's or one `GetParent` returned); a null return
            // ends the walk.
            current = unsafe { GetParent(current) };
        }
        None
    }

    /// Applies a live interaction transition (hover, press, focus) without
    /// rebuilding the declarative tree.
    ///
    /// Native focus and hover are transient interaction state, so a repaint
    /// caused by one must never cause an application render.
    pub(crate) fn set_control_state(&mut self, id: NodeId, state: ControlState) {
        let Some(node) = self.snapshot.get(id).cloned() else {
            return;
        };
        if node.disabled {
            return;
        }
        if self.styles.set_interaction(id, state) {
            self.apply_control_style(&node);
        }
    }

    /// A container node's overflow behavior, or `None` for anything that is
    /// not a container.
    fn overflow_of(&self, id: NodeId) -> Option<Overflow> {
        overflow(self.snapshot.get(id)?)
    }

    /// `removed` is the parent of each node the diff removes.
    fn apply_operation(
        &mut self,
        operation: &TreeOp,
        leaving: &Leaving,
        window: HWND,
    ) -> Result<(), Error> {
        match operation {
            TreeOp::Insert(node) => self.insert_node(node, window),
            TreeOp::Update(node) => self.update_node(node, window),
            TreeOp::Move { id, parent, .. } => {
                self.reparent(*id, *parent, window);
                self.unordered.push(*id);
                Ok(())
            }
            TreeOp::Remove(node) => {
                self.remove_or_park(node, leaving, window);
                Ok(())
            }
        }
    }

    fn insert_node(&mut self, node: &TreeNode, window: HWND) -> Result<(), Error> {
        self.unordered.push(node.id);
        let parent = self.native_parent(node, window);
        if self.reuse_node(node, parent)? {
            return Ok(());
        }
        // Most of the system's controls tell the window they are made in what
        // the person does, for as long as they live, and not the one they lie
        // in: made in the container, they would be heard no more once they
        // moved to another and that one is gone. `window` is there as long as
        // they are, and is where a container passes this on to.
        let tells = matches!(node.kind, NodeKind::TextInput | NodeKind::TabBar | NodeKind::Control);
        controls::create(&mut self.registry, node, if tells { window } else { parent })?;
        if tells {
            self.reparent(node.id, node.parent, window);
        }
        // A foreign object's accessibility is its own: no subclass.
        if let Some(object) = self.registry.get(node.id).filter(|_| node.foreign.is_none()) {
            AccessibilityBridge::attach(object, node);
        }
        self.apply_node(node, true)
    }

    /// Realizes `node` on a native window a removal in this same render
    /// parked, if one of the right kind lived under the same parent.
    ///
    /// The window keeps everything that is a property of the *window* — its
    /// class, its accessibility subclass, its UI Automation provider — and
    /// is given everything that is a property of the *node*: its text, its
    /// semantics, its style. Only the registry's idea of which node it
    /// belongs to changes, which is what makes a recycled row answer as the
    /// row it now is. What the last row put on it is off already
    /// ([`undress`]).
    fn reuse_node(&mut self, node: &TreeNode, parent: HWND) -> Result<bool, Error> {
        let mappers = crate::mappers::applying(node);
        let tag = node.control.as_ref().map(super::native_controls::tag);
        let Some(object) = self.pool.take(parent, node.kind, tag, &mappers) else {
            return Ok(false);
        };
        if let Err(error) = self.registry.insert(node.id, object) {
            // The id is already taken, which a diff cannot produce; the
            // window is this method's to destroy rather than leak.
            if let Some(object) = self.registry.remove(node.id) {
                object.destroy();
            }
            return Err(error);
        }
        self.apply_node(node, false)?;
        Ok(true)
    }

    /// Everything of `node`'s that its native object shows, on an object
    /// just created, taken back from the pool, or kept: one path, so no way
    /// to a control skips a mapper or a property. A `created` control was
    /// given its text already, so only the mappers registered for it run;
    /// not a text field, which is created empty (`controls::create_simple`).
    fn apply_node(&mut self, node: &TreeNode, created: bool) -> Result<(), Error> {
        let mappers = crate::mappers::applying(node);
        if !mappers.is_empty() {
            self.mapped.entry(node.id).or_default().extend(mappers);
        }
        self.apply_semantics_and_style(node);
        let Some(hwnd) = self.registry.get(node.id).map(NativeObject::hwnd) else {
            return Ok(());
        };
        let registry = &self.registry;
        if registry.get(node.id).is_some_and(controls::holds_typing) {
            super::native_controls::set_read_only(hwnd, node.accessibility.is_read_only());
        }
        let has_text = created && node.kind != NodeKind::TextInput;
        controls::mask(hwnd, node, || {
            // The `EN_CHANGE` this write sends is muted where it is written
            // (`controls::update_text`).
            crate::mappers::apply(hwnd, node, crate::MappedProperty::Text, Ok(false), || {
                if has_text { Ok(false) } else { controls::update_text(registry, node) }
            })
        })?;
        if let Some(NativeObject::Control { companion: Some(companion), .. }) =
            self.registry.get(node.id)
        {
            super::native_controls::follow(hwnd, *companion, node.control.as_ref());
        }
        Ok(())
    }

    fn update_node(&mut self, node: &TreeNode, window: HWND) -> Result<(), Error> {
        if controls::needs_replacement(&self.registry, node) {
            self.remove_node(node.id, window);
            self.direction.replaced(&self.snapshot, node.id);
            self.insert_node(node, window)?;
            // What lies in a control that is a container now was made before
            // it, in the window (`parent_hwnd`). Each is new or moved, so
            // [`Self::order_windows`] knows of it.
            for child in self.snapshot.child_ids(node.id).to_vec() {
                self.reparent(child, Some(node.id), window);
            }
            return Ok(());
        }
        self.apply_node(node, false)
    }

    /// Both post-realization passes every insert and update needs, in the
    /// order they must run: semantics first (which can change window
    /// styles), then appearance (which repaints).
    fn apply_semantics_and_style(&mut self, node: &TreeNode) {
        if let Some(hwnd) = self.registry.get(node.id).map(NativeObject::hwnd) {
            let accessibility = &mut self.accessibility;
            if node.foreign.is_none() {
                crate::mappers::apply(hwnd, node, crate::MappedProperty::Accessibility, (), || {
                    accessibility.apply(hwnd, node);
                });
            }
            let later = self.pool.shows_later(hwnd, node.hidden);
            crate::mappers::apply(hwnd, node, crate::MappedProperty::Visibility, (), || {
                if !later {
                    set_visible(hwnd, !node.hidden);
                }
            });
            crate::mappers::apply(hwnd, node, crate::MappedProperty::Style, (), || {
                self.apply_control_style(node);
            });
        }
        self.apply_opacity(node.id);
    }

    /// Removes `id`'s native object, destroying it.
    fn remove_node(&mut self, id: NodeId, window: HWND) {
        // Dropped after the window that uses it is gone.
        let _style = self.forget_node(id);
        if let Some(object) = self.registry.remove(id) {
            self.destroy(object, window);
        }
    }

    /// Destroys the native object of a node that is gone, and what is parked
    /// inside it.
    ///
    /// If the keyboard was in it, no node has focus afterwards, as in the
    /// headless, terminal and web backends: the window itself has the
    /// keyboard, so shortcuts and Tab still arrive. The control hears that
    /// it lost the keyboard while it still exists, which is where an input
    /// method ends its composition. What is inside a container is removed
    /// before it, or was taken out of it (`render`).
    fn destroy(&mut self, object: NativeObject, window: HWND) {
        if has_focus(&object) {
            focus_window(window);
        }
        let accessibility = &mut self.accessibility;
        if object.content_hwnd().is_some() {
            self.pool.discard_within(object.hwnd(), |hwnd| accessibility.forget(hwnd));
        }
        accessibility.forget(object.hwnd());
        object.destroy();
    }

    /// Removes `node`. Its native object goes with it, or to another row of its
    /// virtual list (`rendering::pool`): at once, or after it has rested.
    ///
    /// A window that another row gets keeps its accessibility subclass and
    /// provider, so this deliberately does not `forget` them: the same window
    /// is about to answer for a different row, and tearing that down only to
    /// build it again is the churn recycling exists to avoid.
    ///
    /// A surface goes to no other row: a render thread may hold its window
    /// (B2). Nor does a foreign object, whose kind is a surface's too, nor a
    /// control the keyboard is in: the next row would get the next key, the
    /// rest of a composition and the focus (re-review R3).
    fn remove_or_park(&mut self, node: &TreeNode, leaving: &Leaving, window: HWND) {
        let rests = leaving.resting.contains_key(&leaving.topmost(node.id));
        let at_once =
            !rests && handed_on_at_once(node) && self.is_virtual_item(node, &leaving.removed);
        if node.kind == NodeKind::Surface || !(rests || at_once) {
            self.remove_node(node.id, window);
            return;
        }
        let parent = self.native_parent(node, window);
        let mappers = self.mapped.remove(&node.id).unwrap_or_default();
        // Dropped after the window names its font no more, or is gone.
        let style = self.forget_node(node.id);
        let Some(object) = self.registry.remove(node.id) else { return };
        let mapped = !mappers.is_empty();
        if has_focus(&object) || !undress(&object, style.as_ref(), mapped, &mut self.accessibility)
        {
            self.destroy(object, window);
        } else if at_once {
            self.pool.put(parent, node.kind, object, mappers);
        } else {
            let row = leaving.resting.get(&node.id).cloned();
            self.pool.rest(parent, node.kind, object, mappers, row);
        }
    }

    /// The rows that leave a virtual list that stays and hold anything a
    /// message could be waiting for ([`handed_on_at_once`]), with their windows
    /// that are in use.
    fn resting_rows(
        &self,
        diff: &TreeDiff,
        removed: &HashMap<NodeId, Option<NodeId>>,
    ) -> HashMap<NodeId, Vec<HWND>> {
        let pressable = diff.operations().iter().filter_map(|operation| match operation {
            TreeOp::Remove(node) if !handed_on_at_once(node) => Some(node.id),
            _ => None,
        });
        let is_row = |id: &NodeId| {
            let list = removed.get(id).copied().flatten();
            list.and_then(|list| self.snapshot.get(list))
                .is_some_and(|list| list.virtualization.is_some())
        };
        let rows: HashSet<_> = pressable.map(|id| topmost(removed, id)).filter(is_row).collect();
        let used = |id| self.registry.get(id).map(super::pool::used_in).unwrap_or_default();
        rows.into_iter().map(|id| (id, used(id))).collect()
    }

    /// Ends what this render did with the pool: nothing it parked for itself
    /// is left, and the rows that left begin to rest.
    fn settle_pool(&mut self, window: HWND) {
        let Self { pool, accessibility, registry, snapshot, .. } = self;
        pool.settle(
            window,
            |parent| {
                let list = registry.id_for_hwnd(parent)?;
                Some(snapshot.child_ids(list).len())
            },
            |hwnd| accessibility.forget(hwnd),
        );
    }

    /// The messages that were waiting when the rows of `change` left have had
    /// their turn: those rows' windows can go to others.
    pub(crate) fn rested(&mut self, change: usize, window: HWND) {
        // One of those messages can have given a window that rests the
        // keyboard or the mouse, as a click does; no node has it.
        if self.pool.rests(focused_window()) {
            focus_window(window);
        }
        self.pool.rested(change);
    }

    /// Whether no window is kept for another node.
    #[cfg(test)]
    pub(crate) fn parks_nothing(&self) -> bool {
        self.pool.is_empty()
    }

    /// Whether `hwnd` is a window of a row that left, and of no other yet.
    pub(crate) fn rests(&self, hwnd: HWND) -> bool {
        self.pool.rests(hwnd)
    }

    /// Everything the renderer holds about a node that is leaving,
    /// independent of what happens to its native window. Returns the style
    /// that window still uses.
    #[must_use]
    fn forget_node(&mut self, id: NodeId) -> Option<ControlStyle> {
        self.animated.forget(id);
        self.removed_nodes.push(id);
        self.layout.remove(&id);
        self.positioned.remove(&id);
        self.hosted.remove(&id);
        self.mapped.remove(&id);
        self.styles.forget(id)
    }

    /// Whether `node`, which is being removed, was inside a virtual list
    /// that stays, and so interchangeable with the rows around it. The
    /// snapshot is already the next one: a row's own nodes are in `removed`.
    fn is_virtual_item(&self, node: &TreeNode, removed: &HashMap<NodeId, Option<NodeId>>) -> bool {
        let mut parent = node.parent;
        while let Some(id) = parent {
            if let Some(above) = removed.get(&id) {
                parent = *above;
                continue;
            }
            let Some(ancestor) = self.snapshot.get(id) else {
                return false;
            };
            if ancestor.virtualization.is_some() {
                return true;
            }
            parent = ancestor.parent;
        }
        false
    }

    /// Puts `id`'s window, and the one its control has beside it, into
    /// `parent`'s, or `window` itself. Windows takes the keyboard from a
    /// window it reparents, so it is given back. It keeps where the window
    /// was on the screen, so the node is placed again.
    fn reparent(&mut self, id: NodeId, parent: Option<NodeId>, window: HWND) {
        let Some(object) = self.registry.get(id) else {
            return;
        };
        let parent_hwnd = self.parent_hwnd(parent, window);
        // SAFETY: a live window of this renderer's registry; the call takes
        // no pointers.
        if unsafe { GetAncestor(object.hwnd(), GA_PARENT) } == parent_hwnd {
            return;
        }
        let focus = has_focus(object).then(focused_window);
        // SAFETY: both handles are live native windows owned by this
        // renderer's registry (or the top-level window it renders into).
        //
        // `SetParent` returns the *previous* parent handle, not a status.
        informational(unsafe { SetParent(object.hwnd(), parent_hwnd) });
        if let NativeObject::Control { companion: Some(companion), .. } = object {
            // SAFETY: as above.
            informational(unsafe { SetParent(*companion, parent_hwnd) });
        }
        self.positioned.remove(&id);
        if let Some(focus) = focus {
            focus_window(focus);
            self.keyboard_moved = true;
        }
    }

    /// Puts the windows this render made or moved where the tree has their
    /// nodes among their siblings, which is the order assistive technology
    /// reads them in. Windows puts a new one behind all others and one that
    /// comes from another parent before them.
    ///
    /// The others are in order still, as a diff names every node that is not
    /// ([`TreeOp::Move`]): each of these goes behind the one before it, from
    /// the first on, and all of one container in one go. A render that made
    /// and moved nothing asks Windows nothing.
    fn order_windows(&mut self) {
        let place = |id| self.snapshot.get(id).and_then(|node| Some((node.parent?, node.index)));
        let mut places: Vec<_> =
            std::mem::take(&mut self.unordered).into_iter().filter_map(place).collect();
        places.sort_unstable();
        places.dedup();
        // A control is one window or two, the second right behind it.
        let windows = |id: &NodeId| {
            let object = self.registry.get(*id)?;
            let beside = match object {
                NativeObject::Control { companion, .. } => *companion,
                _ => None,
            };
            Some((object.hwnd(), beside))
        };
        for siblings in places.chunk_by(|(one, _), (other, _)| one == other) {
            let mut order = Vec::new();
            for (parent, index) in siblings {
                let (before, from) = self.snapshot.child_ids(*parent).split_at(*index);
                let Some((hwnd, beside)) = from.first().and_then(windows) else { continue };
                let before = before.iter().rev().find_map(windows);
                let before = before.map_or(HWND_TOP, |(hwnd, beside)| beside.unwrap_or(hwnd));
                order.push((before, hwnd));
                order.extend(beside.map(|beside| (hwnd, beside)));
            }
            let there = put_all_behind(&order);
            best_effort(
                there,
                "SetWindowPos(order)",
                "assistive technology reads it out of its place",
            );
        }
    }

    /// Whether a window the keyboard was in was moved into another since the
    /// last call: what was composed in it is discarded (`container.rs`,
    /// `WM_KILLFOCUS`), though no node lost the focus.
    pub(crate) fn take_keyboard_moved(&mut self) -> bool {
        std::mem::take(&mut self.keyboard_moved)
    }

    /// Realizes `node`'s resolved `visual_style` (font, foreground, and
    /// background) on its native object, and its `disabled` flag as a
    /// native `EnableWindow` toggle. Called after both insertion and
    /// in-place update, since either can change a node's style.
    ///
    /// Labels, buttons, and text inputs are repainted through
    /// `WM_CTLCOLOR*`, handled by whichever ancestor window owns the style
    /// cache (see `message_loop::control_color`). Containers paint their own
    /// background directly through `WM_ERASEBKGND`; since that handler
    /// cannot reach this `Renderer`, the resolved background color is
    /// additionally cached on the container's own `GWLP_USERDATA`.
    fn apply_control_style(&mut self, node: &TreeNode) {
        let Some(object) = self.registry.get(node.id) else {
            return;
        };
        let hwnd = object.hwnd();
        let content_hwnd = object.content_hwnd();

        let style_override = self.animated_override(node);
        let (style, retired) =
            self.styles.realize(node.id, node.kind, &style_override, node.disabled);
        let font = style.font;
        let background = style.background;
        let (border, radius) = (style.border, style.radius);

        // A null font is the system's own: what a control that loses its
        // typography goes back to, never the font about to be freed
        // (L6-F27). One that had none keeps what it has, which for a
        // foreign object is its application's.
        if !font.is_null() || retired.as_ref().is_some_and(|style| !style.font.is_null()) {
            // `font` is kept alive in the style cache, and then by `retired`,
            // for as long as any control can still reference it.
            for hwnd in std::iter::once(hwnd).chain(content_hwnd) {
                set_font(hwnd, font, true);
            }
        }

        // No control names its font any more.
        drop(retired);

        match node.kind {
            // This container-only slot is reserved for the resolved
            // background `COLORREF` (read back by the `WM_ERASEBKGND`
            // handler in `container_proc`, through
            // `BackgroundColorSlot`), never aliased with the
            // `Runtime` pointer stored there for top-level windows — see
            // `user_data`'s module docs.
            NodeKind::Column | NodeKind::Row => {
                super::shape::set_shape(hwnd, border, radius);
                BackgroundColorSlot::set(hwnd, background);
                if let Some(content_hwnd) = content_hwnd {
                    BackgroundColorSlot::set(content_hwnd, background);
                }
            }
            // A canvas clears to its node's background before drawing, so
            // an unstyled canvas matches the container it sits in.
            NodeKind::Canvas => {
                let color = Some(colorref_to_color(background));
                crate::native::graphics::canvas::set_background(hwnd, color);
                crate::native::graphics::canvas::set_locale(hwnd, self.styles.locale());
            }
            // A leaf's own padding insets its text.
            NodeKind::Label | NodeKind::TextInput => super::padding::set(
                hwnd,
                node.visual_style.properties().padding_override(),
                node.kind == NodeKind::TextInput,
            ),
            NodeKind::Button => {
                super::padding::set_button(hwnd, node.visual_style.properties().padding_override());
            }
            NodeKind::TabBar | NodeKind::Control | NodeKind::Surface => {}
        }

        set_enabled(hwnd, !node.disabled);
        // A container is seen through its content's window, which lies over
        // all of it and is left out when the container alone is invalidated
        // (`WS_CLIPCHILDREN`). Best effort: a missed invalidation means the
        // control keeps its current pixels until something else repaints it.
        for hwnd in std::iter::once(hwnd).chain(content_hwnd) {
            best_effort(
                invalidate(hwnd, true),
                "InvalidateRect",
                "the control repaints on the next paint",
            );
        }
    }

    /// Moves the window of `id` to where it is laid out, and what is in it.
    fn position_node(&mut self, id: NodeId) {
        let Some(placed) = self.place_node(id) else { return };
        if let Some((hwnd, to)) = placed.to_move() {
            // Best effort: the control keeps its previous geometry until the
            // next layout pass, and there is no caller that could act on a
            // single control failing to move.
            let moved = put(hwnd, to);
            best_effort(moved, "SetWindowPos(layout)", "the control keeps its previous geometry");
        }
        self.follow(id, &placed);
    }

    /// Works out where the window of `id` is to be, for the caller to move it
    /// there and then have the rest [`follow`](Self::follow).
    fn place_node(&mut self, id: NodeId) -> Option<Placed> {
        let object = self.registry.get(id)?;
        let rect = self.layout.get(&id).copied()?;
        // Whatever is animating this node wins over the laid-out geometry
        // until its animation ends (see `rendering::animated`).
        let rect = self.animated.rect_for(id, rect);
        // The parent's content host does not begin at the parent's origin
        // when it is scrolled far (`ScrollState::base`).
        let parent = self.snapshot.get(id).and_then(|node| node.parent);
        let base = parent.map(|parent| self.scroll.base(parent)).unwrap_or_default();
        let rect = Rect::new(
            rect.x.saturating_sub(base.x),
            rect.y.saturating_sub(base.y),
            rect.width,
            rect.height,
        );
        let dpi = self.scale_dpi;
        let container = object.content_hwnd().is_some();
        // A container's window is the part of it that is near.
        let (window, reshaped) = if container {
            let window = self.scroll.place(id, parent, rect);
            let all = crate::native::dpi::rect_to_device(rect, dpi);
            let at = crate::native::dpi::rect_to_device(window, dpi);
            (window, super::shape::set_box(object.hwnd(), all, at))
        } else {
            (rect, false)
        };
        // The layout engine always returns rectangles relative to the native
        // parent. Scrolling is deliberately NOT part of those rectangles;
        // see `super::scrolling`.
        let placed = (object.hwnd() as isize, window);
        let moves = self.positioned.insert(id, placed) != Some(placed);
        let unseen_list = match object {
            NativeObject::Control { hwnd, tag: "listbox", .. } if moves => {
                Some(*hwnd).filter(|list| super::native_controls::shows_no_entry(*list))
            }
            _ => None,
        };
        Some(Placed {
            hwnd: object.hwnd(),
            to: moves.then(|| crate::native::dpi::rect_to_device(window, dpi)),
            reshaped,
            content: container.then_some(rect),
            unseen_list,
        })
    }

    /// Has what depends on the window of `id` follow it to where it was
    /// `placed`: its frame, the window beside it, and what is in it.
    fn follow(&mut self, id: NodeId, placed: &Placed) {
        // Another part of it may be in the same place.
        if placed.reshaped {
            super::shape::redraw(placed.hwnd);
        }
        if let Some(list) = placed.unseen_list {
            super::native_controls::show_chosen(list);
        }
        if placed.to.is_some()
            && let Some(NativeObject::Control { hwnd, companion: Some(companion), .. }) =
                self.registry.get(id)
        {
            super::native_controls::realign(*hwnd, *companion);
        }
        if let Some(rect) = placed.content {
            self.place_content(id, rect);
        }
    }

    /// A transition this renderer found: a property of a node that a
    /// render changed, and which the node asked to animate.
    ///
    /// Detecting it here is deliberate — this is the only place that knows
    /// both what was on screen and what the new tree says — while starting
    /// it belongs to `native::animation`, which owns the timeline.
    pub(crate) fn take_transitions(&mut self) -> Vec<TransitionRequest> {
        std::mem::take(&mut self.pending_transitions)
    }

    /// Nodes whose rectangle counts from elsewhere since this was last
    /// called, for what animates their position to be told of.
    pub(crate) fn take_rebased(&mut self) -> Vec<(NodeId, Point)> {
        std::mem::take(&mut self.rebased)
    }

    /// Nodes removed since this was last called, whose animations are over
    /// because the node is.
    pub(crate) fn forgotten_nodes(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.removed_nodes)
    }

    /// A property's value right now: what is animating, or what the
    /// rendered tree says. This is where an explicit animation starts from
    /// when it does not say.
    pub(crate) fn current_value(
        &self,
        node: NodeId,
        property: AnimatedProperty,
    ) -> Option<AnimatedValue> {
        let overrides = self.animated.get(node);
        let rendered = self.snapshot.get(node)?;
        Some(match property {
            AnimatedProperty::Position => {
                let rect = self.layout.get(&node).copied()?;
                AnimatedValue::Offset(overrides.position.unwrap_or(Point::new(rect.x, rect.y)))
            }
            AnimatedProperty::Size => {
                let rect = self.layout.get(&node).copied()?;
                AnimatedValue::Size(overrides.size.unwrap_or(rect.size()))
            }
            AnimatedProperty::Translation => {
                AnimatedValue::Offset(overrides.translation.unwrap_or(Point::new(0, 0)))
            }
            AnimatedProperty::Opacity => {
                AnimatedValue::Scalar(overrides.opacity.unwrap_or(rendered.opacity))
            }
            AnimatedProperty::Background => AnimatedValue::Color(
                overrides
                    .background
                    .or(rendered.visual_style.properties().background_override())?,
            ),
            AnimatedProperty::Foreground => AnimatedValue::Color(
                overrides
                    .foreground
                    .or(rendered.visual_style.properties().foreground_override())?,
            ),
            // A property this backend does not realize yet: nothing to
            // animate from, so the animation starts at its declared value.
            _ => return None,
        })
    }

    /// Applies one frame to its native object, if anything actually
    /// changed.
    pub(crate) fn apply_animation_frame(&mut self, frame: &Frame) {
        if !self.animated.set(frame.node, frame.property, frame.value) {
            return;
        }
        match frame.property {
            AnimatedProperty::Position | AnimatedProperty::Size | AnimatedProperty::Translation => {
                self.position_node(frame.node);
            }
            AnimatedProperty::Opacity => self.apply_opacity(frame.node),
            AnimatedProperty::Background | AnimatedProperty::Foreground => {
                if let Some(node) = self.snapshot.get(frame.node).cloned() {
                    self.apply_control_style(&node);
                }
            }
            // As in `current_value`: a property this backend does not
            // realize is not applied rather than applied wrongly.
            _ => {}
        }
    }

    /// Realizes a node's opacity — its own, or whatever is animating it —
    /// as a layered window.
    pub(crate) fn apply_opacity(&self, id: NodeId) {
        let Some(object) = self.registry.get(id) else {
            return;
        };
        let declared = self.snapshot.get(id).map_or(1.0, |node| node.opacity.get());
        let opacity = self.animated.get(id).opacity.map_or(declared, Scalar::get);
        super::styling::set_opacity(object.hwnd(), opacity);
    }

    /// Finds the appearance transitions a render started: a node that
    /// declared one, whose property the new tree changed.
    ///
    /// Only the nodes the diff updated can have changed, and the diff keeps
    /// what each was before (L3-F30); a node appearing does not transition:
    /// there is nothing on screen to move from.
    fn collect_appearance_transitions(&mut self, diff: &TreeDiff) {
        let found = self.animated.appearance_changes(diff);
        self.pending_transitions.extend(found);
    }

    /// Holds a transitioned property at the value it is animating *from*,
    /// so applying the new tree does not make it jump before the first
    /// frame arrives. The timeline takes over from here, and clears the
    /// override when it finishes.
    fn pin_transition_start(&mut self, request: &TransitionRequest) {
        self.animated.set(request.node, request.property, Some(request.from));
    }

    fn collect_geometry_transitions(&mut self, changed: &HashSet<NodeId>) {
        let result = self.layout_cache.result();
        let next = &result.rects;
        let mut geometry = Vec::new();
        // Only what this pass laid out can have moved.
        for node in changed.iter().filter_map(|id| self.snapshot.get(*id)) {
            // A virtual list's origin moves its items' rectangles and not
            // the items: where they were is told in the new numbers.
            let moved = node.parent.map_or_else(Point::default, |list| {
                result.origin(list).shift(self.scroll.origin(list))
            });
            if moved != Point::default() {
                self.animated.move_position(node.id, moved);
                self.rebased.push((node.id, moved));
            }
            if node.transitions.is_empty() {
                continue;
            }
            let (Some(previous), Some(new)) =
                (self.layout.get(&node.id).copied(), next.get(&node.id).copied())
            else {
                continue;
            };
            let at = Point::new(previous.x, previous.y).moved_by(moved);
            let previous = Rect::new(at.x, at.y, previous.width, previous.height);
            geometry.extend(self.animated.geometry_changes(node, previous, new));
        }
        // Matched geometry: Windows has no shared-element transition of its
        // own, so the arriving node's position and size animate from the
        // leaving node's rectangle like any other geometry transition.
        for matched in std::mem::take(&mut self.matched) {
            let Some(new) = next.get(&matched.node).copied() else { continue };
            let from = matched.from;
            // In the numbers of the list it left, if that is still there.
            let list = matched.parent.filter(|list| self.snapshot.contains(*list));
            let moved = list.map_or_else(Point::default, |list| {
                result.origin(list).shift(self.scroll.origin(list))
            });
            geometry.push(TransitionRequest {
                node: matched.node,
                property: AnimatedProperty::Position,
                from: AnimatedValue::Offset(Point::new(from.x, from.y).moved_by(moved)),
                to: AnimatedValue::Offset(Point::new(new.x, new.y)),
                transition: matched.transition,
            });
            geometry.push(TransitionRequest {
                node: matched.node,
                property: AnimatedProperty::Size,
                from: AnimatedValue::Size(from.size()),
                to: AnimatedValue::Size(new.size()),
                transition: matched.transition,
            });
        }
        for request in &geometry {
            self.pin_transition_start(request);
        }
        self.pending_transitions.extend(geometry);
    }

    /// The node's style override with any animated colors applied, which is
    /// what a frame of a color transition changes.
    fn animated_override(&self, node: &TreeNode) -> StyleOverride {
        let overrides = self.animated.get(node.id);
        if overrides.background.is_none() && overrides.foreground.is_none() {
            return node.style_override.clone();
        }
        let mut style: VisualStyle = node.style_override.properties().clone();
        if let Some(background) = overrides.background {
            style = style.background(background);
        }
        if let Some(foreground) = overrides.foreground {
            style = style.foreground(foreground);
        }
        StyleOverride::new(style).with_states(node.style_override.states().clone())
    }

    /// The native window a node's control should be created inside: its
    /// parent's *content* host if the parent is a scrollable container,
    /// otherwise the parent's own window, falling back to the top-level
    /// window for a root node.
    fn native_parent(&self, node: &TreeNode, window: HWND) -> HWND {
        self.parent_hwnd(node.parent, window)
    }

    /// The window that holds what lies in `parent`: `window` for the root,
    /// and while `parent` is still the control it was before it became a
    /// container, which takes what is in it along as it goes (`update_node`).
    fn parent_hwnd(&self, parent: Option<NodeId>, window: HWND) -> HWND {
        parent.and_then(|parent_id| self.registry.get(parent_id)?.content_hwnd()).unwrap_or(window)
    }
}

/// As [`Renderer::overflow_of`].
fn overflow(node: &TreeNode) -> Option<Overflow> {
    match node.kind {
        NodeKind::Column => node.column_style.map(|style| style.overflow),
        NodeKind::Row => node.row_style.map(|style| style.overflow),
        NodeKind::Label
        | NodeKind::Button
        | NodeKind::TextInput
        | NodeKind::TabBar
        | NodeKind::Control
        | NodeKind::Canvas
        | NodeKind::Surface => None,
    }
}

/// Shows or hides a node's native window.
///
/// Hiding the window hides everything inside it with no further calls —
/// Win32 does not draw a child of an invisible window — which is why a
/// hidden node's descendants need no flag of their own.
///
/// Decided by the window's *own* `WS_VISIBLE` bit, not `IsWindowVisible`,
/// which also answers "no" for every child of a window not yet shown — as
/// every window is during its first render, which is exactly when a hidden
/// screen most needs hiding.
pub(super) fn set_visible(hwnd: HWND, visible: bool) {
    if is_shown(hwnd) == visible {
        return;
    }
    // SAFETY: as above; `ShowWindow` returns the previous visibility, not
    // a status.
    informational(unsafe { ShowWindow(hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) });
}

/// Whether `hwnd` itself is shown, whatever it is in (see [`set_visible`]).
pub(crate) fn is_shown(hwnd: HWND) -> bool {
    // SAFETY: `hwnd` is a live window owned by the renderer's registry;
    // `GWL_STYLE` is a documented index.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    #[allow(clippy::cast_possible_wrap, reason = "a single fixed style bit")]
    let visible = style & (WS_VISIBLE as isize) != 0;
    visible
}

/// Gives `hwnd` a font to draw with, unless it has it; a null one is the
/// system's own. A combo box closes its open list with every font it is sent,
/// the same one too, and a control is styled anew as the pointer comes or goes.
fn set_font(hwnd: HWND, font: HFONT, redraw: bool) {
    // A window that does not know the question answers 0: it is sent every font,
    // the null one too, as the one it has is freed after that.
    if !font.is_null() && super::native_controls::send(hwnd, WM_GETFONT, 0, 0) == font as isize {
        return;
    }
    // SAFETY: a live window owned by the renderer's registry. The message
    // returns nothing.
    let sent = unsafe { SendMessageW(hwnd, WM_SETFONT, font as WPARAM, isize::from(redraw)) };
    informational(sent);
}

/// Whether the person can use `hwnd`.
pub(super) fn set_enabled(hwnd: HWND, enabled: bool) {
    enable_window(hwnd, enabled);
}

/// What a render takes out of the tree: each node with its parent, and those
/// of them that are rows whose windows rest, with those that are in use.
struct Leaving {
    removed: HashMap<NodeId, Option<NodeId>>,
    resting: HashMap<NodeId, Vec<HWND>>,
}

impl Leaving {
    fn topmost(&self, id: NodeId) -> NodeId {
        topmost(&self.removed, id)
    }
}

/// The uppermost of the `removed` nodes around `id`, or `id`.
fn topmost(removed: &HashMap<NodeId, Option<NodeId>>, mut id: NodeId) -> NodeId {
    while let Some(Some(parent)) = removed.get(&id)
        && removed.contains_key(parent)
    {
        id = *parent;
    }
    id
}

/// Whether the window of `node`, which leaves a virtual list, may be another
/// row's in the same render: nobody can press it, type into it, drop on it,
/// scroll it or call an action of it. A message that waits for it then reaches
/// no component by way of it: a mouse message goes to the nearest node around
/// the window that asks for those (`input::pointer::interested_ancestor`),
/// which is the list or what it is in, for either row. Only the look of the
/// node under the pointer follows the window, and its next move corrects that.
///
/// This is the one place that decides it. A kind of node or control that is
/// not named here rests first (`rendering::pool`).
fn handed_on_at_once(node: &TreeNode) -> bool {
    let inert = match node.kind {
        NodeKind::Column | NodeKind::Row => {
            node.virtualization.is_none()
                && matches!(overflow(node), None | Some(Overflow::Visible | Overflow::Clip))
        }
        NodeKind::Label => true,
        NodeKind::Control => matches!(
            node.control,
            Some(Control::Progress { .. } | Control::Separator | Control::Image { .. })
        ),
        _ => false,
    };
    let semantics = &node.accessibility;
    inert
        && node.foreign.is_none()
        && node.input == InputInterest::new()
        && !semantics.is_focusable()
        && semantics.actions().next().is_none()
        && semantics.elements().is_empty()
}

/// Whether the keyboard is in `object`: in its own windows, or in any inside
/// them.
fn has_focus(object: &NativeObject) -> bool {
    let focus = focused_window();
    if focus.is_null() {
        return false;
    }
    let companion = match object {
        NativeObject::Control { companion, .. } => *companion,
        _ => None,
    };
    [Some(object.hwnd()), companion].contains(&Some(focus))
        || !within(object.hwnd(), std::iter::once(focus as isize)).is_empty()
}

/// Takes off `object` what the node leaving it put on it, before another
/// node may have it, and answers whether one may. Not a mapper's to skip
/// (reviews B1 and B5): a Replace mapper runs instead of the code that would
/// write over the last row's.
///
/// Always: the font, which is freed with `style` (`L6-F27`), and what was
/// typed, which may be a secret (`L6-F28`). A field that keeps it is not
/// given away. A native control's last state is forgotten, so that the next
/// row's is written even where it is the same: the person may have scrolled
/// its list since. The rest where `mapped`, that is, where a mapper ran and
/// will run again (`pool`); elsewhere the built-in code writes all of it.
fn undress(
    object: &NativeObject,
    style: Option<&ControlStyle>,
    mapped: bool,
    accessibility: &mut AccessibilityBridge,
) -> bool {
    let hwnd = object.hwnd();
    if style.is_some_and(|style| !style.font.is_null()) {
        for hwnd in std::iter::once(hwnd).chain(object.content_hwnd()) {
            set_font(hwnd, std::ptr::null_mut(), false);
        }
    }
    super::native_controls::forget(hwnd);
    if !mapped {
        return !controls::holds_typing(object) || controls::empty(object);
    }
    accessibility.clear(hwnd);
    set_visible(hwnd, true);
    set_enabled(hwnd, true);
    match object {
        NativeObject::Container { viewport, content } => {
            super::shape::set_shape(*viewport, None, 0);
            for hwnd in [*viewport, *content] {
                BackgroundColorSlot::set(hwnd, 0);
            }
        }
        NativeObject::Canvas(_) => crate::native::graphics::canvas::set_background(hwnd, None),
        NativeObject::Label(_) | NativeObject::TextInput(_) => {
            super::padding::set(hwnd, None, matches!(object, NativeObject::TextInput(_)));
        }
        NativeObject::Button(_) => super::padding::set_button(hwnd, None),
        _ => {}
    }
    controls::empty(object) || !controls::holds_typing(object)
}

/// A native surface's new size, waiting to be reported to its component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SurfaceChange {
    pub(crate) node: NodeId,
    pub(crate) surface: rustnative_core::SurfaceId,
    pub(crate) size: Size,
    pub(crate) scale_factor: Scalar,
}

/// A GDI `COLORREF` (`0x00BBGGRR`) as a portable color.
fn colorref_to_color(color: u32) -> rustnative_core::Color {
    let [red, green, blue, _] = color.to_le_bytes();
    rustnative_core::Color::rgb(red, green, blue)
}

/// The node realizing item `index` of the virtual list `list`, if it is
/// realized at all.
fn item_at(snapshot: &TreeSnapshot, list: NodeId, index: usize) -> Option<NodeId> {
    rustnative_core::virtualization::item_at(snapshot, list, index)
}

/// Which item of its virtual list `node` realizes.
fn index_of(snapshot: &TreeSnapshot, node: NodeId) -> Option<usize> {
    rustnative_core::virtualization::index_of(snapshot, node)
}
