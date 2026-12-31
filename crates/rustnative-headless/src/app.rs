//! [`HeadlessApp`]: drive an application with synthetic input.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use rustnative_core::{
    AnimationRequest, Application, Component, ContentSize, Event, Executor, InputRequest, KeyCode,
    KeyModifiers, Lifecycle, ManualExecutor, MemoryStateStore, NodeId, NodeKind, NodeOverrides,
    Point, Rect, Services, Size, Theme, VirtualRange, Window, WindowId,
};

use crate::animation::{Animator, FRAME};
use crate::measure::HeadlessMeasurer;
use crate::platform::headless_capabilities;
use crate::query::{Query, QueryError, describe};
use crate::services::MockHttp;
use crate::tree::HeadlessTree;

/// How long a changed value waits before it is saved, as on every backend.
pub const STATE_FLUSH_DELAY: Duration = rustnative_core::persistence::SAVE_DELAY;

type Factory = Box<dyn Fn(Services, Theme, Arc<dyn Executor>) -> Application>;

/// A running application on the headless backend, driven the way a person
/// drives it.
///
/// Every interaction goes through the *real* input path: a click is
/// resolved to a node by hit-testing the realized layout, focus moves as a
/// host moves it, a keystroke in a text field becomes the same
/// `TextChanged` a native edit control reports — and only then does the
/// resulting [`Event`] reach [`Application::dispatch_to_window`]. Nothing
/// calls a component directly, so what a test exercises is what a person
/// exercises.
///
/// Time is virtual: tasks and delays run on a [`ManualExecutor`], and
/// nothing happens between interactions unless [`Self::advance`] moves the
/// clock.
///
/// ```
/// use rustnative_core::{AccessibilityRole, Component, Event, Node, NodeId, Size, Window};
/// use rustnative_headless::{HeadlessApp, Query};
///
/// struct Counter { count: u32 }
///
/// impl Component for Counter {
///     type Props = ();
///     type Message = ();
///     fn new((): ()) -> Self { Self { count: 0 } }
///     fn props(&self) -> &() { &() }
///     fn set_props(&mut self, (): ()) {}
///     fn view(&self) -> Node {
///         Node::column("root", [
///             Node::label("count", format!("Count: {}", self.count)),
///             Node::button("increment", "Increment"),
///         ])
///     }
///     fn update(&mut self, event: Event) {
///         if matches!(event, Event::Click { target } if target == NodeId::from_key("increment")) {
///             self.count += 1;
///         }
///     }
/// }
///
/// let mut app = HeadlessApp::launch(Window::new("Counter", Size::new(320, 200)), || Counter::new(()));
/// app.click(&Query::role(AccessibilityRole::Button).name("Increment"))?;
/// assert!(app.find(&Query::text("Count: 1")).is_ok());
///
/// // A fresh counter's view, in markup:
/// let markup = rustnative_core::rsx! {
///     <Column key="root">
///         <Label key="count" text="Count: 0" />
///         <Button key="increment" text="Increment" />
///     </Column>
/// };
/// assert_eq!(markup, Counter::new(()).view());
/// # Ok::<(), rustnative_headless::QueryError>(())
/// ```
pub struct HeadlessApp {
    factory: Factory,
    app: Application,
    executor: ManualExecutor,
    services: Services,
    theme: Theme,
    state: Arc<MemoryStateStore>,
    http: Option<MockHttp>,
    measurer: HeadlessMeasurer,
    trees: HashMap<WindowId, HeadlessTree>,
    input_requests: Vec<(WindowId, InputRequest)>,
    /// Where a component wants the focus, in which window, and where it was.
    focus_requests: HashMap<WindowId, (NodeId, Option<NodeId>)>,
    /// How many of these are being carried out, one because of the other.
    focus_answers: u8,
    animation_requests: Vec<(WindowId, AnimationRequest)>,
    animators: HashMap<WindowId, Animator>,
    /// When the next frame is due, while anything animates.
    next_frame: Option<Duration>,
    exhaustive: bool,
    window: WindowId,
}

impl std::fmt::Debug for HeadlessApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessApp")
            .field("windows", &self.app.window_ids())
            .field("now", &self.executor.now())
            .finish_non_exhaustive()
    }
}

impl HeadlessApp {
    /// Launches `root()` in a window described by `window`, with an
    /// in-memory state store and otherwise default services.
    pub fn launch<C, F>(window: Window, root: F) -> Self
    where
        C: Component,
        F: Fn() -> C + 'static,
    {
        Self::launch_with(window, Services::default(), Theme::default(), root)
    }

    /// Launches with explicit `services` and `theme`. A state store is added
    /// to `services` if it has none, so restoration can be tested.
    pub fn launch_with<C, F>(window: Window, services: Services, theme: Theme, root: F) -> Self
    where
        C: Component,
        F: Fn() -> C + 'static,
    {
        let factory: Factory = Box::new(move |services, theme, executor| {
            Application::with_executor(root(), window.clone(), services, theme, executor)
        });
        let state = Arc::new(MemoryStateStore::new());
        let services = if services.state_store().is_some() {
            services
        } else {
            services.with_state_store(Arc::clone(&state) as Arc<dyn rustnative_core::StateStore>)
        };
        Self::start(factory, services, theme, state, |_| {})
    }

    /// Launches the application; `prepare` is what the host has set up, or
    /// delivers, before it settles for the first time.
    fn start(
        factory: Factory,
        services: Services,
        theme: Theme,
        state: Arc<MemoryStateStore>,
        prepare: impl FnOnce(&mut Self),
    ) -> Self {
        use rustnative_core::perf::{self, StartupPhase};
        perf::mark(StartupPhase::RuntimeReady);
        let executor = ManualExecutor::new();
        let services = services.with_clock(Arc::new(executor.clone()));
        let mut app = factory(services.clone(), theme.clone(), Arc::new(executor.clone()));
        // Host-following tokens take the fixed reference palette, the same on
        // every machine (`docs/tokens.md`).
        app.set_host_palette(rustnative_core::HostPalette::default());
        app.set_environment(&rustnative_core::keys::CAPABILITIES, headless_capabilities());
        let mut headless = Self {
            factory,
            app,
            executor,
            services,
            theme,
            state,
            http: None,
            measurer: HeadlessMeasurer::new(),
            trees: HashMap::new(),
            input_requests: Vec::new(),
            focus_requests: HashMap::new(),
            focus_answers: 0,
            animation_requests: Vec::new(),
            animators: HashMap::new(),
            next_frame: None,
            exhaustive: false,
            window: WindowId::PRIMARY,
        };
        prepare(&mut headless);
        headless.settle();
        // The model is realized and settled: there is no paint, so the
        // first frame, first content, and interactive coincide here
        // (`rustnative_core::perf`).
        perf::mark(StartupPhase::FirstFrame);
        perf::mark(StartupPhase::FirstContent);
        perf::mark(StartupPhase::Interactive);
        headless
    }

    /// Replaces the HTTP service with `http` and relaunches, so every
    /// request the application makes is checked against the mock's script.
    #[must_use]
    pub fn with_http(mut self, http: MockHttp) -> Self {
        self.services = self.services.clone().with_http(Arc::new(http.clone()));
        self.http = Some(http);
        self.relaunch_fresh();
        self
    }

    /// Replaces the system service with `system` and relaunches, so the URLs
    /// the application opens (and those its policy refuses) and the
    /// notifications it posts can be read back from it.
    #[must_use]
    pub fn with_system(mut self, system: crate::RecordingSystem) -> Self {
        self.services = self.services.clone().with_system(Arc::new(system));
        self.relaunch_fresh();
        self
    }

    /// Uses `measurer` (for example a larger text scale) and re-realizes.
    #[must_use]
    pub fn with_measurer(mut self, measurer: HeadlessMeasurer) -> Self {
        self.measurer = measurer;
        self.realize_all();
        self
    }

    /// Turns on exhaustive mode (`C11`): when this value is dropped, any
    /// task still pending, any HTTP expectation unmet or request
    /// unexpected, and any input or animation request not consumed through
    /// [`Self::take_animation_requests`]/[`Self::take_input_requests`]
    /// fails the test.
    #[must_use]
    pub const fn exhaustive(mut self) -> Self {
        self.exhaustive = true;
        self
    }

    /// Answers `capabilities` to the application, as a backend of a host
    /// with exactly those would — to test how a component adapts where, say,
    /// there is no clipboard or a tray is available.
    #[must_use]
    pub fn with_capabilities(
        mut self,
        capabilities: rustnative_core::PlatformCapabilities,
    ) -> Self {
        self.app.set_environment(&rustnative_core::keys::CAPABILITIES, capabilities);
        self.settle();
        self
    }

    /// Emulates an iPad, for the portable halves of `PLAN.md` Milestone 70:
    /// the capabilities an iPad answers (touch, a pen, hover from a pointer,
    /// several windows), a share sheet presented from its source
    /// ([`crate::AnchoredShare`], which refuses a request with no anchor), and
    /// what a running iPad changes under the application — its window mode
    /// ([`Self::set_window_mode`]) and the keyboard's inset
    /// ([`Self::set_keyboard_inset`]). Returns the share sheet, to read what
    /// it showed.
    pub fn emulate_ipad(&mut self) -> crate::AnchoredShare {
        use rustnative_core::{Capability, PlatformCapabilities};
        let share = crate::AnchoredShare::new();
        self.services = self.services.clone().with_share(Arc::new(share.clone()));
        self.relaunch_fresh();
        self.app.set_environment(
            &rustnative_core::keys::CAPABILITIES,
            PlatformCapabilities::new([
                Capability::Touch,
                Capability::Pen,
                Capability::Hover,
                Capability::Cursors,
                Capability::MultipleWindows,
                Capability::WindowManagement,
                Capability::SystemShare,
                Capability::Clipboard,
                Capability::DragAndDrop,
                Capability::Ime,
                Capability::CommandShortcuts,
                Capability::StatePersistence,
                Capability::Lifecycle,
                Capability::HostTraits,
            ]),
        );
        self.settle();
        share
    }

    /// Changes the window's mode while the application runs (split view, an
    /// overlay window, full screen), as an iPad's multitasking does.
    pub fn set_window_mode(&mut self, mode: rustnative_core::WindowMode) {
        self.app.set_environment(&rustnative_core::keys::WINDOW_MODE, mode);
        self.settle();
    }

    /// Moves the software keyboard's inset to `height` (0: hidden): the
    /// window's safe area grows at its bottom edge by that much.
    pub fn set_keyboard_inset(&mut self, height: u32) {
        let safe = self.app.environment_for(self.window, &rustnative_core::keys::SAFE_AREA);
        let insets = rustnative_core::EdgeInsets::logical(safe.top, safe.end, height, safe.start);
        self.app.set_environment(&rustnative_core::keys::SAFE_AREA, insets);
        self.settle();
    }

    /// The surfaces beyond the window (tray, jump list, notifications,
    /// widgets) the application asked for since the last call — what a
    /// backend with them would apply.
    pub fn take_surface_commands(&mut self) -> Vec<rustnative_core::surfaces::SurfaceCommand> {
        self.app.services().surfaces().take()
    }

    fn relaunch_fresh(&mut self) {
        let capabilities =
            self.app.environment_for(WindowId::PRIMARY, &rustnative_core::keys::CAPABILITIES);
        self.app = (self.factory)(
            self.services.clone(),
            self.theme.clone(),
            Arc::new(self.executor.clone()),
        );
        self.app.set_environment(&rustnative_core::keys::CAPABILITIES, capabilities);
        self.trees.clear();
        self.animators.clear();
        self.settle();
    }

    // ------------------------------------------------------------------
    // Observation
    // ------------------------------------------------------------------

    /// The application being driven.
    #[must_use]
    pub const fn application(&self) -> &Application {
        &self.app
    }

    /// Mutable access, for what a host would do outside input (open a
    /// window programmatically, change the motion preference).
    pub const fn application_mut(&mut self) -> &mut Application {
        &mut self.app
    }

    /// The executor driving every task and delay.
    #[must_use]
    pub const fn executor(&self) -> &ManualExecutor {
        &self.executor
    }

    /// The durable state store: what survives [`Self::kill_and_restore`].
    #[must_use]
    pub fn state_store(&self) -> &MemoryStateStore {
        &self.state
    }

    /// Directs subsequent interactions and queries at window `id`.
    pub fn focus_window(&mut self, id: WindowId) {
        self.window = id;
    }

    /// The realized model of the current window.
    ///
    /// # Panics
    ///
    /// If the current window has been closed.
    #[must_use]
    #[allow(clippy::expect_used, reason = "documented: a closed window has no realized tree")]
    pub fn realized(&self) -> &HeadlessTree {
        self.trees.get(&self.window).expect("the current headless window is open")
    }

    /// The realized model of window `id`, if open.
    #[must_use]
    pub fn realized_window(&self, id: WindowId) -> Option<&HeadlessTree> {
        self.trees.get(&id)
    }

    /// Finds the one node matching `query` in the current window.
    ///
    /// # Errors
    ///
    /// See [`Query::one`].
    pub fn find(&self, query: &Query) -> Result<&crate::tree::RealizedNode, QueryError> {
        query.one(self.realized())
    }

    /// Every node matching `query` in the current window.
    #[must_use]
    pub fn find_all(&self, query: &Query) -> Vec<&crate::tree::RealizedNode> {
        query.all(self.realized())
    }

    /// A stable description of every open window's realized tree, for a
    /// golden file.
    #[must_use]
    pub fn golden(&self) -> String {
        let mut out = String::new();
        let mut ids = self.app.window_ids();
        ids.sort_by_key(|id| id.get());
        for id in ids {
            if let (Some(window), Some(tree)) = (self.app.window_for(id), self.trees.get(&id)) {
                let size = tree.size();
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "formatting into a `String` cannot fail"
                )]
                let _ = writeln!(out, "window {:?} {}x{}", window.title(), size.width, size.height);
                out.push_str(&tree.describe());
            }
        }
        out
    }

    /// Input requests (pointer capture, drop feedback) components made,
    /// consumed so exhaustive mode does not report them.
    pub fn take_input_requests(&mut self) -> Vec<(WindowId, InputRequest)> {
        std::mem::take(&mut self.input_requests)
    }

    /// What is animating of the node matching `query`, as the last frame
    /// drew it: each property is `None` when nothing moves it and it is what
    /// the realized node says.
    ///
    /// # Errors
    ///
    /// See [`Query::one`].
    pub fn animated(&self, query: &Query) -> Result<NodeOverrides, QueryError> {
        let id = self.find(query)?.id;
        let animator = self.animators.get(&self.window);
        Ok(animator.map(|animator| animator.overrides.get(id)).unwrap_or_default())
    }

    /// Where the last frame drew the node matching `query`, in window
    /// coordinates: its realized [`crate::RealizedNode::window_rect`], moved
    /// by whatever animates it and what it is inside. Clicks and scrolling
    /// go by the realized rectangle, where it will come to rest.
    ///
    /// # Errors
    ///
    /// See [`Query::one`].
    pub fn drawn_rect(&self, query: &Query) -> Result<Rect, QueryError> {
        let node = self.find(query)?;
        let Some(animator) = self.animators.get(&self.window) else {
            return Ok(node.window_rect);
        };
        let own = animator.overrides.rect_for(node.id, node.rect);
        let mut drawn = Rect { width: own.width, height: own.height, ..node.window_rect };
        let mut within = Some(node);
        while let Some(node) = within {
            let moved = animator.overrides.rect_for(node.id, node.rect);
            drawn.x = drawn.x.saturating_add(moved.x.saturating_sub(node.rect.x));
            drawn.y = drawn.y.saturating_add(moved.y.saturating_sub(node.rect.y));
            within = node.parent.and_then(|parent| self.realized().get(parent));
        }
        Ok(drawn)
    }

    /// Animation requests components made, consumed so exhaustive mode does
    /// not report them.
    pub fn take_animation_requests(&mut self) -> Vec<(WindowId, AnimationRequest)> {
        std::mem::take(&mut self.animation_requests)
    }

    // ------------------------------------------------------------------
    // Input — through hit testing and host focus rules
    // ------------------------------------------------------------------

    /// Refuses what a person cannot do in the current window while a dialog
    /// is open over it: a host disables it until the dialog closes.
    fn reachable(&self) -> Result<(), QueryError> {
        let over = |id: &WindowId| {
            let state = self.app.window_state(*id);
            state.and_then(rustnative_core::WindowState::modal_parent) == Some(self.window)
        };
        let Some(dialog) = self.app.window_ids().into_iter().find(over) else { return Ok(()) };
        let title = |id| self.app.window_for(id).map_or("", Window::title);
        Err(QueryError::NotInteractable {
            node: format!("the window {:?}", title(self.window)),
            reason: format!(
                "the dialog {:?} is open over it (`focus_window` turns to the dialog)",
                title(dialog)
            ),
        })
    }

    /// The node matching `query`, in a window a person can use.
    fn reach(&self, query: &Query) -> Result<crate::tree::RealizedNode, QueryError> {
        self.reachable()?;
        self.find(query).cloned()
    }

    /// Whether `node` of `window` can still be used, once the events of the
    /// focus that came to it are answered: a component may have opened a
    /// dialog, or disabled or removed it.
    fn still_there(
        &self,
        window: WindowId,
        node: &crate::tree::RealizedNode,
    ) -> Result<(), QueryError> {
        let now = self.realized().get(node.id).filter(|_| self.window == window);
        let Some(now) = now else {
            return Err(not_interactable(node, "the application removed it meanwhile"));
        };
        self.reachable()?;
        if now.disabled || now.hidden {
            return Err(not_interactable(now, "the application disabled or hid it meanwhile"));
        }
        Ok(())
    }

    /// [`Self::still_there`], before what `node` holds is changed: nor may the
    /// application have made it read-only meanwhile.
    fn still_changeable(
        &self,
        window: WindowId,
        node: &crate::tree::RealizedNode,
    ) -> Result<(), QueryError> {
        self.still_there(window, node)?;
        changeable(self.realized().get(node.id).unwrap_or(node))
    }

    /// Clicks the node matching `query`, as a pointer would: the click lands
    /// at the centre of the node's visible area, is hit-tested, moves focus
    /// if the control takes it, and activates it.
    ///
    /// # Errors
    ///
    /// The query failed, or the node could not be clicked (disabled,
    /// hidden, scrolled out of view, covered, behind a dialog, or not a
    /// clickable control).
    pub fn click(&mut self, query: &Query) -> Result<(), QueryError> {
        let node = self.reach(query)?;
        if !node.is_interactable() {
            return Err(not_interactable(&node, "it is disabled, hidden, or has no visible area"));
        }
        self.click_at(node.center(), Some(node.id))
    }

    /// Clicks at `point` in window coordinates.
    ///
    /// # Errors
    ///
    /// Nothing clickable is at `point`, or a dialog is open over the window.
    pub fn click_point(&mut self, point: Point) -> Result<(), QueryError> {
        self.reachable()?;
        self.click_at(point, None)
    }

    fn click_at(&mut self, point: Point, expected: Option<NodeId>) -> Result<(), QueryError> {
        let hit = self.realized().hit_test(point).ok_or_else(|| QueryError::NotInteractable {
            node: format!("point {},{}", point.x, point.y),
            reason: "nothing is there".to_owned(),
        })?;
        if let Some(expected) = expected
            && hit != expected
            && !self.is_ancestor(expected, hit)
        {
            let covering = self.realized().get(hit).map_or_else(String::new, describe);
            let target = self.realized().get(expected).map_or_else(String::new, describe);
            return Err(QueryError::NotInteractable {
                node: target,
                reason: format!("it is covered by {covering}"),
            });
        }
        let target = expected.unwrap_or(hit);
        let node =
            self.realized().get(target).cloned().ok_or_else(|| QueryError::NotInteractable {
                node: format!("{target:?}"),
                reason: "it vanished".to_owned(),
            })?;
        if !node.is_interactable() {
            return Err(not_interactable(&node, "it is disabled or hidden"));
        }
        // What a click does to each kind of control on a native host: a
        // button or link activates, a toggle flips, a field takes focus. A
        // control a click does not operate is refused (L4-F3), not ignored,
        // and the refusal is decided before anything happens: a refused
        // click moves no focus.
        let event = match (node.kind, &node.control) {
            (NodeKind::Button, _) | (_, Some(rustnative_core::Control::Link { .. })) => {
                Some(Event::Click { target })
            }
            (_, Some(rustnative_core::Control::MultilineText { .. }))
            | (NodeKind::TextInput, None) => None,
            (_, Some(control)) => match toggled(control) {
                Some(_) if node.accessibility.is_read_only() => {
                    return Err(not_interactable(&node, READ_ONLY));
                }
                Some(on) => Some(Event::Toggled { target, on }),
                None => {
                    return Err(not_interactable(
                        &node,
                        "a click does not operate this control (use set_value, choose, \
                         pick_date, or type_text)",
                    ));
                }
            },
            _ if node.accessibility.is_focusable() => None,
            _ => {
                return Err(not_interactable(&node, "it is not a clickable control"));
            }
        };
        let window = self.window;
        if node.accessibility.is_focusable() || is_text_field(&node) {
            self.move_focus(Some(target), true);
        }
        if let Some(event) = event {
            if matches!(event, Event::Toggled { .. }) {
                self.still_changeable(window, &node)?;
            } else {
                self.still_there(window, &node)?;
            }
            self.dispatch(event);
        }
        Ok(())
    }

    fn is_ancestor(&self, ancestor: NodeId, mut node: NodeId) -> bool {
        while let Some(parent) = self.realized().get(node).and_then(|node| node.parent) {
            if parent == ancestor {
                return true;
            }
            node = parent;
        }
        false
    }

    /// The node matching `query`, which a pointer over the centre of its
    /// visible area belongs to: ask before you [dispatch](Self::dispatch)
    /// pointer events to it. As on every host they go to the innermost node
    /// there that takes any ([`rustnative_core::InputInterest`]), so what it
    /// contains does not cover it.
    ///
    /// # Errors
    ///
    /// The query failed, or no pointer reaches the node (it takes no pointer
    /// events, or is disabled, hidden, out of view, covered or behind a
    /// dialog).
    pub fn pointed_at(&self, query: &Query) -> Result<&crate::tree::RealizedNode, QueryError> {
        self.reachable()?;
        let node = self.find(query)?;
        let tree = self.realized();
        let wants = |id| tree.snapshot().get(id).is_some_and(|node| node.input.wants_pointer());
        if !wants(node.id) {
            return Err(not_interactable(node, "it takes no pointer events"));
        }
        if !node.is_interactable() {
            return Err(not_interactable(node, "it is disabled, hidden, or has no visible area"));
        }
        let hit = tree.hit_test(node.center()).and_then(|hit| tree.get(hit));
        let mut under = hit;
        while let Some(inner) = under.filter(|inner| !wants(inner.id)) {
            under = inner.parent.and_then(|parent| tree.get(parent));
        }
        if under.map(|under| under.id) != Some(node.id) {
            let covering = hit.map_or_else(String::new, describe);
            return Err(not_interactable(node, &format!("it is covered by {covering}")));
        }
        Ok(node)
    }

    /// Performs `action` on the node matching `query`, as assistive technology
    /// does, which reaches what is out of view or covered as well and moves no
    /// focus. A button or a link that is invoked is clicked, as a native one
    /// does by itself; of anything else the application hears
    /// [`Event::AccessibilityAction`].
    ///
    /// It acts on the node itself. An element inside a canvas
    /// ([`rustnative_core::VirtualElement`]) is acted on by the event itself,
    /// with [`dispatch`](Self::dispatch), which gives no reason when nothing
    /// comes of it.
    ///
    /// # Errors
    ///
    /// The query failed, or the node could not be acted on: it is disabled,
    /// hidden or behind a dialog, does not declare `action`
    /// ([`rustnative_core::AccessibilityInfo::action`]), or is read-only and
    /// `action` changes its value.
    pub fn perform(
        &mut self,
        query: &Query,
        action: rustnative_core::AccessibleAction,
    ) -> Result<(), QueryError> {
        use rustnative_core::AccessibleActionKind::Invoke;
        let node = self.reach(query)?;
        if node.disabled || node.hidden {
            return Err(not_interactable(&node, "it is disabled or hidden"));
        }
        let (target, kind) = (node.id, action.kind());
        let link = matches!(node.control, Some(rustnative_core::Control::Link { .. }));
        if kind == Invoke && (link || node.kind == NodeKind::Button) {
            self.dispatch(Event::Click { target });
            return Ok(());
        }
        if !node.accessibility.supports(kind) {
            let reason = format!(
                "it does not declare the action {kind:?} (what a native control does by itself \
                 arrives as its own event: use toggle, set_value, choose, pick_date or set_text)"
            );
            return Err(not_interactable(&node, &reason));
        }
        if kind.changes_value(node.accessibility.role()) {
            changeable(&node)?;
        }
        self.dispatch(Event::AccessibilityAction { target, element: None, action });
        Ok(())
    }

    /// Chooses tab `index` of the tab bar matching `query`.
    ///
    /// # Errors
    ///
    /// The query failed, the node is not a tab bar, or `index` is past its
    /// last tab.
    pub fn select_tab(&mut self, query: &Query, index: usize) -> Result<(), QueryError> {
        let node = self.reach(query)?;
        let Some(tabs) = &node.tabs else {
            return Err(not_interactable(&node, "it is not a tab bar"));
        };
        if index >= tabs.labels().len() || !node.is_interactable() {
            return Err(not_interactable(&node, "no such tab, or the tab bar is disabled"));
        }
        let window = self.window;
        self.move_focus(Some(node.id), true);
        self.still_there(window, &node)?;
        self.dispatch(Event::TabSelected { target: node.id, index });
        Ok(())
    }

    /// The control matching `query`, focused: by a press (`pressed`), or as
    /// the keyboard would.
    fn control_node(
        &mut self,
        query: &Query,
        pressed: bool,
    ) -> Result<(rustnative_core::Control, NodeId), QueryError> {
        let node = self.reach(query)?;
        let Some(control) = node.control.clone() else {
            return Err(not_interactable(&node, "it is not a native control"));
        };
        if !node.is_interactable() {
            return Err(not_interactable(&node, "it is disabled"));
        }
        changeable(&node)?;
        let window = self.window;
        self.move_focus(Some(node.id), pressed);
        self.still_changeable(window, &node)?;
        Ok((control, node.id))
    }

    /// Clicks the check box, switch, or radio button matching `query`, as
    /// the person would (Milestone 48).
    ///
    /// # Errors
    ///
    /// The query failed, or the node is not an enabled toggle.
    pub fn toggle(&mut self, query: &Query) -> Result<(), QueryError> {
        let (control, id) = self.control_node(query, true)?;
        let Some(on) = toggled(&control) else {
            return Err(not_interactable(self.find(query)?, "it is not a toggle"));
        };
        self.dispatch(Event::Toggled { target: id, on });
        Ok(())
    }

    /// Moves the slider or spinner matching `query` to `value`, clamped to
    /// its range.
    ///
    /// # Errors
    ///
    /// The query failed, or the node is not an enabled slider or spinner.
    pub fn set_value(&mut self, query: &Query, value: i64) -> Result<(), QueryError> {
        use rustnative_core::Control;
        let (control, id) = self.control_node(query, false)?;
        let value = match control {
            Control::Slider { min, max, .. } | Control::Spinner { min, max, .. } => {
                value.clamp(min, max)
            }
            _ => return Err(not_interactable(self.find(query)?, "it has no range")),
        };
        self.dispatch(Event::ValueChanged { target: id, value });
        Ok(())
    }

    /// Chooses item `index` of the select or list box matching `query`.
    ///
    /// # Errors
    ///
    /// The query failed, the node is not an enabled select or list box, or
    /// it has no such item.
    pub fn choose(&mut self, query: &Query, index: usize) -> Result<(), QueryError> {
        use rustnative_core::Control;
        let (control, id) = self.control_node(query, false)?;
        let count = match &control {
            Control::Select { options, .. } => options.len(),
            Control::ListBox { items, .. } => items.len(),
            _ => 0,
        };
        if index >= count {
            return Err(not_interactable(self.find(query)?, "no such item"));
        }
        self.dispatch(Event::SelectionChanged { target: id, index: Some(index) });
        Ok(())
    }

    /// Picks `date` in the date picker matching `query`.
    ///
    /// # Errors
    ///
    /// The query failed, or the node is not an enabled date picker.
    pub fn pick_date(
        &mut self,
        query: &Query,
        date: rustnative_core::CalendarDate,
    ) -> Result<(), QueryError> {
        let (control, id) = self.control_node(query, false)?;
        if !matches!(control, rustnative_core::Control::DatePicker { .. }) {
            return Err(not_interactable(self.find(query)?, "it is not a date picker"));
        }
        self.dispatch(Event::DateChanged { target: id, date });
        Ok(())
    }

    /// Types `text` into the field matching `query`, one character at a
    /// time, as a keyboard would — focusing it first.
    ///
    /// # Errors
    ///
    /// The query failed, or the node is not an enabled text field; also when
    /// it stops being one on the way, as the application answers a character:
    /// the rest of the text goes nowhere then, as on a host.
    pub fn type_text(&mut self, query: &Query, text: &str) -> Result<(), QueryError> {
        let (window, node) = self.enter_field(query)?;
        for (typed, character) in text.chars().enumerate() {
            self.takes_text(window, &node).map_err(|error| match error {
                QueryError::NotInteractable { node, reason } => QueryError::NotInteractable {
                    node,
                    reason: format!(
                        "{reason}; {typed} of {} characters were typed",
                        text.chars().count()
                    ),
                },
                other => other,
            })?;
            let mut value = self.field_text(node.id);
            value.push(character);
            self.edit(node.id, value);
        }
        Ok(())
    }

    /// Replaces the whole content of the field matching `query`, as
    /// select-all-and-type would.
    ///
    /// # Errors
    ///
    /// See [`Self::type_text`].
    pub fn set_text(&mut self, query: &Query, text: &str) -> Result<(), QueryError> {
        let (window, node) = self.enter_field(query)?;
        self.takes_text(window, &node)?;
        self.edit(node.id, text.to_owned());
        Ok(())
    }

    /// The enabled text field matching `query`, focused, and its window.
    fn enter_field(
        &mut self,
        query: &Query,
    ) -> Result<(WindowId, crate::tree::RealizedNode), QueryError> {
        let node = self.reach(query)?;
        if !is_text_field(&node) || !node.is_interactable() {
            return Err(not_interactable(&node, "it is not an enabled text field"));
        }
        changeable(&node)?;
        let window = self.window;
        self.move_focus(Some(node.id), false);
        Ok((window, node))
    }

    /// Whether what a person types goes into the field `node` of `window`.
    fn takes_text(
        &self,
        window: WindowId,
        node: &crate::tree::RealizedNode,
    ) -> Result<(), QueryError> {
        self.still_changeable(window, node)?;
        let tree = self.realized();
        if tree.focused() != Some(node.id) || !tree.get(node.id).is_some_and(is_text_field) {
            return Err(not_interactable(node, "the keyboard is not in it any more"));
        }
        Ok(())
    }

    /// What the text field `id` holds.
    fn field_text(&self, id: NodeId) -> String {
        let tree = self.realized();
        let shown = || {
            let node = tree.get(id)?;
            let control = || node.control.as_ref().and_then(rustnative_core::Control::text);
            node.text.clone().or_else(control)
        };
        tree.native_value(id).map(str::to_owned).or_else(shown).unwrap_or_default()
    }

    /// The person changes what the text field `id` holds to `value`.
    fn edit(&mut self, id: NodeId, value: String) {
        self.set_native_value(id, value.clone());
        self.dispatch(Event::TextChanged { target: id, value });
    }

    fn set_native_value(&mut self, id: NodeId, value: String) {
        if let Some(tree) = self.trees.get_mut(&self.window) {
            tree.set_native_value(id, value);
        }
    }

    /// Presses and releases `key` with `modifiers` on the focused node.
    ///
    /// A declared command whose shortcut matches takes the key first.
    /// Tab and Shift+Tab move focus through [`HeadlessTree::tab_order`]
    /// ([`HeadlessTree::next_focus`]). The application hears of any other
    /// key, and then the focused control does what it does with it on a host,
    /// which a component therefore never implements itself:
    ///
    /// - an arrow key goes from one radio button of a container to the next
    ///   and chooses it, and from one tab of a list or one button of a toolbar
    ///   to the next, which chooses a tab; unless it is a read-only radio
    ///   button, or the application takes it out of use, or opens a dialog, as
    ///   it gets the focus;
    /// - Enter and Space activate a button, Enter a link, and Space a check
    ///   box, a switch or a radio button;
    /// - a character, Backspace, and Enter in a field of several lines change
    ///   a text field, whose caret is always at the end;
    /// - elsewhere a character arrives as [`Event::TextInput`].
    ///
    /// No key changes a read-only control: the application hears of the key and
    /// of nothing else.
    ///
    /// # Panics
    ///
    /// When a dialog is open over the window: a person's keys go to the
    /// dialog ([`Self::focus_window`] turns to it). Also when the focused
    /// control would do something with the key that this driver does not do,
    /// or that hosts do not agree on; the message names what to call instead.
    pub fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) {
        if self.key_down(key, modifiers, false) {
            let focused = self.realized().focused();
            self.dispatch(Event::KeyUp { target: focused, key, modifiers });
        }
    }

    /// Repeats a press of `key` with `modifiers`, as a host does while the key
    /// is held down after [`Self::press`]. It is told apart from a press: a
    /// key that a dialog gives a command answers once for each press
    /// ([`rustnative_core::Application::repeat_shortcut`]), and so does a
    /// button, a link and a toggle.
    ///
    /// # Panics
    ///
    /// As [`Self::press`].
    pub fn hold(&mut self, key: KeyCode, modifiers: KeyModifiers) {
        self.key_down(key, modifiers, true);
    }

    /// Whether the key went to a node, which hears of its release too.
    fn key_down(&mut self, key: KeyCode, modifiers: KeyModifiers, repeated: bool) -> bool {
        if let Err(error) = self.reachable() {
            not_pressed(key, &error);
        }
        let (window, focused) = (self.window, self.realized().focused());
        if key == KeyCode::Tab && !modifiers.ctrl && !modifiers.alt {
            if let Some(next) = self.realized().next_focus(modifiers.shift) {
                self.move_focus(Some(next), false);
            }
            return false;
        }
        // A command's shortcut takes the key before the focused control
        // does, as it does on every desktop host.
        let taken = if repeated {
            self.app.repeat_shortcut(self.window, key, modifiers, focused)
        } else {
            self.app.handle_shortcut(self.window, key, modifiers, focused)
        };
        if taken {
            self.settle();
            return false;
        }
        let act = |app: &Self| match app.key_action(focused, key, modifiers) {
            Ok(event) => event,
            Err(error) => not_pressed(key, &error),
        };
        // Refused before the application hears of the key.
        act(self);
        self.dispatch(Event::KeyDown { target: focused, key, modifiers, repeated });
        // Nothing behind a dialog that the component opened on this key.
        if self.window == window && self.reachable().is_ok() {
            let tree = self.realized();
            // From a radio button that the component hid the arrow still goes
            // on, though the keyboard has left it.
            let next = focused.and_then(|from| tree.next_in_group(from, key, modifiers));
            if let Some((next, chosen)) = next {
                let node = tree.get(next).cloned();
                self.move_focus(Some(next), false);
                // Not behind a dialog that the application opened as it got the
                // focus. One that is read-only or out of use the core refuses.
                if let (Some(node), Some(chosen)) = (node, chosen)
                    && self.still_there(window, &node).is_ok()
                {
                    self.dispatch(chosen);
                }
            } else if tree.focused() == focused {
                match act(self) {
                    Some(Event::TextChanged { target, value }) => self.edit(target, value),
                    Some(Event::Click { .. } | Event::Toggled { .. }) if repeated => {}
                    Some(event) => self.dispatch(event),
                    None => {}
                }
            }
        }
        true
    }

    /// What the control `target`, which has the keyboard, does with `key`.
    fn key_action(
        &self,
        target: Option<NodeId>,
        key: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<Option<Event>, QueryError> {
        use KeyCode::{
            ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Character, End, Enter, Home, PageDown,
            PageUp, Space,
        };
        use rustnative_core::Control;
        let held = modifiers.ctrl || modifiers.alt || modifiers.meta;
        let text = match key {
            _ if held => None,
            Space => Some(" ".to_owned()),
            // Hosts report a letter's key in either case.
            Character(c) if modifiers.shift => Some(c.to_uppercase().collect()),
            Character(c) => Some(c.to_lowercase().collect()),
            _ => None,
        };
        let typed = |target| text.clone().map(|text| Event::TextInput { target, text });
        let node = target.and_then(|id| self.realized().get(id));
        let Some(node) = node.filter(|node| !node.disabled && !node.hidden) else {
            return Ok(typed(target));
        };
        // No host lets a key change it, so there is nothing to refuse either.
        if holds_value(node) && changeable(node).is_err() {
            return Ok(None);
        }
        let refuse = |why: &str| Err(not_interactable(node, why));
        let target = node.id;
        if is_text_field(node) {
            return self.key_in_field(node, key, modifiers, text);
        }
        let operates = !held
            && matches!(
                key,
                ArrowLeft
                    | ArrowRight
                    | ArrowUp
                    | ArrowDown
                    | Home
                    | End
                    | PageUp
                    | PageDown
                    | Space
                    | Enter
                    | Character(_)
            );
        Ok(match (node.kind, &node.control) {
            (NodeKind::Button, _) if matches!(key, Enter | Space) => Some(Event::Click { target }),
            (NodeKind::TabBar, _) if operates && text.is_none() && key != Enter => {
                return refuse("the driver does not move among tabs by key (use select_tab)");
            }
            (_, Some(Control::Link { .. })) if key == Enter => Some(Event::Click { target }),
            (_, Some(Control::Link { .. })) if key == Space => {
                return refuse("not every host follows a link on Space (press Enter)");
            }
            (_, Some(control)) if toggled(control).is_some() => match key {
                Space => toggled(control).map(|on| Event::Toggled { target, on }),
                Enter => return refuse("not every host changes it on Enter (press Space)"),
                _ => None,
            },
            (
                _,
                Some(
                    Control::Slider { .. }
                    | Control::Spinner { .. }
                    | Control::Select { .. }
                    | Control::ListBox { .. }
                    | Control::DatePicker { .. },
                ),
            ) => {
                if operates {
                    return refuse(
                        "the driver does not operate it by key (use set_value, choose, or \
                         pick_date)",
                    );
                }
                None
            }
            _ => typed(Some(target)),
        })
    }

    /// What `key`, which types `text`, does in the text field `node`.
    fn key_in_field(
        &self,
        node: &crate::tree::RealizedNode,
        key: KeyCode,
        modifiers: KeyModifiers,
        text: Option<String>,
    ) -> Result<Option<Event>, QueryError> {
        let refuse = |why: &str| Err(not_interactable(node, why));
        let command = modifiers.ctrl || modifiers.meta;
        let mut value = self.field_text(node.id);
        match key {
            KeyCode::Character(c) if modifiers.shift && !c.is_alphabetic() => {
                return refuse(
                    "what Shift makes of this key is the keyboard layout's to say (use type_text)",
                );
            }
            KeyCode::Character(c) if command && "axvyz".contains(c.to_ascii_lowercase()) => {
                return refuse(
                    "the driver has no selection, clipboard or undo in a field (use set_text)",
                );
            }
            KeyCode::Backspace if modifiers.ctrl || modifiers.alt || modifiers.meta => {
                return refuse("the driver deletes single characters (use set_text)");
            }
            // What a person counts as one character can be several.
            KeyCode::Backspace if !value.is_ascii() => {
                return refuse("the driver deletes from plain ASCII only (use set_text)");
            }
            KeyCode::Backspace if value.is_empty() => return Ok(None),
            KeyCode::Backspace => drop(value.pop()),
            KeyCode::Enter if node.kind != NodeKind::TextInput => value.push('\n'),
            _ => match text {
                Some(text) => value.push_str(&text),
                None => return Ok(None),
            },
        }
        Ok(Some(Event::TextChanged { target: node.id, value }))
    }

    /// Presses Tab.
    ///
    /// # Panics
    ///
    /// As [`Self::press`].
    pub fn tab(&mut self) {
        self.press(KeyCode::Tab, KeyModifiers::default());
    }

    /// Scrolls the container matching `query` by `dy` logical pixels.
    ///
    /// Scrolling is a viewport change and causes no render (`PLAN.md`
    /// 2.10); a virtual list whose visible range moves raises
    /// [`Event::VisibleRangeChanged`] — only then.
    ///
    /// # Errors
    ///
    /// The query failed, or the node does not scroll.
    pub fn scroll(&mut self, query: &Query, dy: i32) -> Result<(), QueryError> {
        self.scroll_by(query, 0, dy)
    }

    /// [`Self::scroll`] on both axes: `dx` logical pixels further from the
    /// content's start edge, which is the right one from right to left, and
    /// `dy` further down.
    ///
    /// # Errors
    ///
    /// As [`Self::scroll`].
    pub fn scroll_by(&mut self, query: &Query, dx: i32, dy: i32) -> Result<(), QueryError> {
        let node = self.reach(query)?;
        if node.scroll_range == ContentSize::default() && self.virtual_style(node.id).is_none() {
            return Err(not_interactable(&node, "it does not scroll"));
        }
        let offset = node.scroll.scrolled_by(dx, dy);
        if let Some(tree) = self.trees.get_mut(&self.window) {
            tree.scroll_to(node.id, offset);
        }
        self.settle();
        Ok(())
    }

    fn virtual_style(&self, id: NodeId) -> Option<rustnative_core::VirtualListStyle> {
        self.realized().snapshot().get(id).and_then(|node| node.virtualization)
    }

    /// Every virtual list's visible range that differs from what was last
    /// reported, from what each list measured and where it is scrolled —
    /// the rule every backend follows through
    /// [`rustnative_core::VirtualLists`]: the first frame reports,
    /// scrolling within a range reports nothing, moving past it reports
    /// once.
    fn range_changes(&mut self) -> Vec<(WindowId, NodeId, VirtualRange)> {
        let mut changes = Vec::new();
        for (window, tree) in &mut self.trees {
            changes
                .extend(tree.range_changes().into_iter().map(|(id, range)| (*window, id, range)));
        }
        changes
    }

    /// Moves the focus to `next`, and scrolls what it is in, in this window,
    /// until it is seen. Not for what is `pressed`: that is seen already, and
    /// must not move from under the pointer.
    fn move_focus(&mut self, next: Option<NodeId>, pressed: bool) {
        let previous = self.realized().focused();
        if previous == next {
            return;
        }
        if let Some(tree) = self.trees.get_mut(&self.window) {
            tree.set_focused(next);
        }
        if let Some(previous) = previous {
            self.dispatch(Event::FocusLost { target: previous });
        }
        if let Some(next) = next {
            self.dispatch(Event::FocusGained { target: next });
        }
        // After the events, whose render may have moved it, or the focus.
        let focused = self.realized().focused();
        if pressed || focused == previous {
            return;
        }
        let tree = self.trees.get_mut(&self.window);
        if tree.zip(focused).is_some_and(|(tree, focused)| tree.reveal(focused)) {
            self.settle();
        }
    }

    /// Resizes the current window's client area to `size`.
    pub fn resize(&mut self, size: Size) {
        self.dispatch(Event::WindowResized { window: self.window, size });
    }

    /// Delivers `url` as a deep link.
    pub fn open_url(&mut self, url: &str) {
        self.app.open_url(url);
        self.settle();
    }

    /// Reports a lifecycle transition, as a host does.
    ///
    /// # Errors
    ///
    /// Persisting state on the transition failed (L4-F6); the application
    /// has still seen it, and the model is settled.
    pub fn lifecycle(&mut self, lifecycle: Lifecycle) -> Result<(), rustnative_core::ServiceError> {
        let flushed = self.app.lifecycle(lifecycle);
        self.settle();
        flushed
    }

    /// Reports one window's own transition — backgrounded, foregrounded,
    /// discarded, or restored — as a host with several window roots (an
    /// Android activity, an iPad scene) does.
    ///
    /// # Errors
    ///
    /// Persisting the window's state on the transition failed.
    pub fn window_lifecycle(
        &mut self,
        window: rustnative_core::WindowId,
        phase: rustnative_core::WindowLifecycle,
    ) -> Result<(), rustnative_core::ServiceError> {
        let flushed = self.app.window_lifecycle(window, phase);
        self.settle();
        flushed
    }

    /// Dispatches `event` to the current window and settles. Prefer the
    /// interaction methods above: this bypasses hit-testing and focus.
    pub fn dispatch(&mut self, event: Event) {
        self.app.dispatch_to_window(self.window, event);
        self.settle();
    }

    /// Asks the current window to close, as its close button does, and
    /// returns whether it does: `false` when a component kept it open
    /// ([`rustnative_core::WindowRequests::keep_open`]).
    pub fn request_close(&mut self) -> bool {
        let window = self.window;
        self.app.dispatch_to_window(window, Event::WindowCloseRequested { window });
        let closes = self.app.close_answered(window);
        self.settle();
        closes
    }

    /// Whether a component asked the application to end since the last call
    /// ([`rustnative_core::WindowRequests::quit`]). A host then asks the
    /// primary window to close; here the test does, by
    /// [`Self::request_close`].
    pub fn take_quit_request(&mut self) -> bool {
        self.app.take_quit_request()
    }

    // ------------------------------------------------------------------
    // Inspection (`PLAN.md` Milestone 44)
    // ------------------------------------------------------------------

    /// Answers an inspection request with this backend's model, then
    /// settles (an edit renders).
    pub fn inspect(
        &mut self,
        request: &rustnative_core::inspect::Request,
    ) -> rustnative_core::inspect::Reply {
        let reply = self.app.inspect(request, &crate::HeadlessInspect::new(&self.trees));
        self.settle();
        reply
    }

    /// Each inspectable component's state in the current window, by key
    /// path relative to the root — what a recording's `final_state` is
    /// compared with.
    #[must_use]
    pub fn inspected_state(&self) -> std::collections::BTreeMap<String, serde_json::Value> {
        self.app
            .components_for(self.window)
            .map(rustnative_core::ComponentTree::relative_states)
            .unwrap_or_default()
    }

    /// The overlay over the current window, drawn over the realized
    /// model's window rectangles, or `None` when it is hidden.
    #[must_use]
    pub fn overlay(&self) -> Option<rustnative_core::DrawList> {
        let rects = crate::HeadlessInspect::new(&self.trees).window_rects(self.window);
        self.app.overlay_draw_list(self.window, &rects)
    }

    /// Replays `recording` deterministically: its HTTP responses become
    /// this app's (relaunching it with them, when there are any), and each
    /// input arrives after the virtual time it arrived after when recorded.
    /// Returns how many inputs were replayed.
    ///
    /// # Errors
    ///
    /// An input whose target is not in the tree when it is reached, or
    /// whose text was redacted.
    pub fn replay(
        &mut self,
        recording: &rustnative_core::inspect::Recording,
    ) -> Result<usize, rustnative_core::inspect::ReplayError> {
        if !recording.http.is_empty() {
            let http = MockHttp::new();
            for exchange in &recording.http {
                let method = exchange.method().map_err(|error| {
                    rustnative_core::inspect::ReplayError::Malformed(error.to_string())
                })?;
                match exchange.response() {
                    Ok(response) => http.expect(method, exchange.url.clone(), response),
                    Err(error) => http.expect_failure(method, exchange.url.clone(), error),
                }
            }
            self.services = self.services.clone().with_http(Arc::new(http.clone()));
            self.http = Some(http);
            self.relaunch_fresh();
        }
        let mut replayed = 0;
        let mut previous = 0;
        for input in &recording.inputs {
            self.advance(Duration::from_millis(input.at_ms.saturating_sub(previous)));
            previous = input.at_ms;
            let Some(tree) = self.app.components_for(self.window) else {
                return Err(rustnative_core::inspect::ReplayError::MissingWindow(self.window));
            };
            if let Some(event) = recording.event(tree, self.window, &input.event)? {
                self.dispatch(event);
                replayed += 1;
            }
        }
        Ok(replayed)
    }

    // ------------------------------------------------------------------
    // Time and settling
    // ------------------------------------------------------------------

    /// Moves virtual time forward by `duration`, firing every delay that
    /// comes due (and the persistence flush, if its debounce elapses), then
    /// settles.
    ///
    /// Time stops at each deadline on the way and the application settles
    /// there, so a delay armed in answer to one that fired — by a task on
    /// the window's thread, or by a component handling the message — fires
    /// within the same call, at its own time (M3), as on a real clock.
    /// While anything animates, it stops at each frame too ([`FRAME`]
    /// apart), and a component hears of its animations' ends.
    ///
    /// # Panics
    ///
    /// When a million deadlines in a row are due without the clock moving:
    /// a task that arms a zero delay forever.
    pub fn advance(&mut self, duration: Duration) {
        let target = self.executor.now().saturating_add(duration);
        let mut standing = 0_u32;
        loop {
            let delay = self.executor.next_deadline();
            let next = delay.into_iter().chain(self.next_frame).min();
            let Some(deadline) = next.filter(|due| *due <= target) else { break };
            let now = self.executor.now();
            standing = if deadline > now { 0 } else { standing + 1 };
            assert!(standing < 1_000_000, "delays are still due after a million steps");
            self.executor.advance(deadline.saturating_sub(now));
            let framed = self.next_frame.is_some_and(|due| due <= deadline) && self.frame();
            // A frame alone reaches no component, so it settles nothing.
            if framed || delay.is_some_and(|due| due <= deadline) {
                self.settle();
            }
        }
        self.executor.advance(target.saturating_sub(self.executor.now()));
        self.settle();
    }

    /// Draws one frame in every window; returns whether a component heard
    /// that an animation of its own ended.
    fn frame(&mut self) -> bool {
        rustnative_core::perf::frame();
        let now = self.executor.now();
        let mut ended = Vec::new();
        for id in self.app.window_ids() {
            let Some(animator) = self.animators.get_mut(&id) else { continue };
            ended.extend(animator.frame(now).into_iter().map(|finished| (id, finished)));
        }
        self.next_frame = None;
        self.schedule_frame();
        for (window, finished) in &ended {
            let (target, property) = (finished.node, finished.property);
            self.app.dispatch_to_window(*window, Event::AnimationFinished { target, property });
        }
        !ended.is_empty()
    }

    /// Asks for a frame if anything animates and none is due.
    fn schedule_frame(&mut self) {
        if !self.animators.values().any(Animator::is_active) {
            self.next_frame = None;
        } else if self.next_frame.is_none() {
            self.next_frame = Some(self.executor.now() + FRAME);
        }
    }

    /// Whether a task of the application is ready for its next pump.
    #[must_use]
    pub fn has_ready_tasks(&self) -> bool {
        self.app.has_ready_tasks()
    }

    /// Runs every ready task and delivers every result until nothing more
    /// happens, then realizes the result — what a host's loop does between
    /// two inputs.
    ///
    /// A task on the window's thread that keeps waking itself and changes
    /// nothing (a cooperative loop: `yield_now` between steps) is busy, not
    /// unsettled: once [`BUSY_ROUNDS`] rounds in a row deliver nothing,
    /// settling stops and leaves it running, as a host's loop would go back
    /// to its input.
    ///
    /// # Panics
    ///
    /// When the application does not settle within the bound — tasks still
    /// delivering, components that keep each other stale (named), a range or
    /// size that never stops moving. A harness that
    /// stopped quietly would make it look settled (L4-F4).
    pub fn settle(&mut self) {
        // Requests from an attached inspector are answered between inputs,
        // as a native host answers them when its loop is woken.
        self.app.poll_inspection(&crate::HeadlessInspect::new(&self.trees));
        let mut quiet = false;
        let mut unchanged = 0;
        for _ in 0..1_000 {
            self.executor.run_until_stalled();
            let changed = self.app.pump_tasks();
            self.executor.run_until_stalled();
            // Deferrable work only once nothing more urgent is left, as a
            // native host runs it when no input is waiting. A pump runs
            // passes within its budget (L3-F22): a task still ready after it
            // waits for the next round.
            if changed || self.app.pump_tasks() || self.app.pump_deferred() {
                unchanged = 0;
                continue;
            }
            unchanged += 1;
            if !self.app.has_ready_tasks() || unchanged >= BUSY_ROUNDS {
                quiet = true;
                break;
            }
        }
        assert!(
            quiet,
            "the application did not settle: tasks were still delivering after 1000 rounds"
        );
        self.assert_rendered();
        self.collect_requests();
        self.realize_all();
        // A range change renders new items, which can move the range again
        // (newly measured extents); two passes settle it in practice, and
        // a list still moving after the bound is a failure, not a result.
        // Eight rounds of change, and a ninth look to see the eighth settled.
        let mut ranged = false;
        for round in 0..=8 {
            let changes = self.range_changes();
            if changes.is_empty() {
                ranged = true;
                break;
            }
            if round == 8 {
                break;
            }
            for (window, target, range) in changes {
                self.app.dispatch_to_window(window, Event::VisibleRangeChanged { target, range });
            }
            self.executor.run_until_stalled();
            self.app.pump_tasks();
            self.collect_requests();
            self.realize_all();
        }
        assert!(
            ranged,
            "the application did not settle: a virtual list's range still moved after 8 rounds"
        );
        // Container sizes a component decides by (`C22`): a class change
        // re-renders the reader, which can change layout again.
        // Four rounds of change, and a fifth report to see the fourth settled.
        let mut resized = false;
        for round in 0..=4 {
            let mut changed = false;
            for id in self.app.window_ids() {
                let Some(tree) = self.trees.get(&id) else { continue };
                let sizes: Vec<_> = self
                    .app
                    .watched_nodes(id)
                    .into_iter()
                    .filter_map(|node| {
                        let rect = tree.get(node)?.rect;
                        Some((node, rect.size()))
                    })
                    .collect();
                changed |= self.app.report_sizes(id, sizes);
            }
            if !changed {
                resized = true;
                break;
            }
            if round == 4 {
                break;
            }
            // What a report left stale is rendered by the next pump.
            self.executor.run_until_stalled();
            self.app.pump_tasks();
            self.collect_requests();
            self.realize_all();
        }
        assert!(
            resized,
            "the application did not settle: container sizes still changed after 4 rounds"
        );
        // Again: a new range or size may be what sets components off.
        self.assert_rendered();
        self.schedule_flush();
        self.answer_focus_request();
    }

    /// Moves the focus where a component asked for it
    /// ([`InputRequest::Focus`]), as every host does once it has rendered.
    fn answer_focus_request(&mut self) {
        // The person does not work in another window, nor behind a dialog.
        let asked = std::mem::take(&mut self.focus_requests).remove(&self.window);
        let Some((node, from)) = asked else { return };
        if self.reachable().is_err() || self.realized().focused() != from {
            return;
        }
        self.focus_answers += 1;
        assert!(
            self.focus_answers <= 8,
            "the application did not settle: components moved the focus on 8 times as they got it"
        );
        self.move_focus(Some(node), false);
        self.focus_answers -= 1;
    }

    /// Panics if a window's components were left waiting to render.
    fn assert_rendered(&self) {
        for id in self.app.window_ids() {
            let tree = self.app.components_for(id);
            let unsettled = tree.and_then(rustnative_core::ComponentTree::unsettled);
            let error = unsettled.map(|error| error.to_string());
            assert!(
                error.is_none(),
                "the application did not settle: {}",
                error.unwrap_or_default()
            );
        }
    }

    fn collect_requests(&mut self) {
        for id in self.app.window_ids() {
            for request in self.app.take_input_requests(id) {
                if let InputRequest::Focus { node, from } = request {
                    self.focus_requests.insert(id, (node, from));
                } else {
                    self.input_requests.push((id, request));
                }
            }
            for request in self.app.take_animation_requests(id) {
                self.animators.entry(id).or_default().requests.push(request.clone());
                self.animation_requests.push((id, request));
            }
        }
    }

    #[allow(clippy::panic, reason = "a lost flush must fail the test, as it loses state")]
    fn schedule_flush(&mut self) {
        let now = self.executor.now();
        // Not `save_when_due`, whose thread no virtual time waits for.
        if self.app.next_save(now).is_some_and(|due| due <= now)
            && let Err(error) = self.app.flush_state()
        {
            panic!("persisting state after the debounce failed: {error}");
        }
    }

    fn realize_all(&mut self) {
        rustnative_core::perf::realized();
        let ids = self.app.window_ids();
        self.trees.retain(|id, _| ids.contains(id));
        self.animators.retain(|id, _| ids.contains(id));
        for id in ids {
            let (Some(view), Some(state)) = (self.app.view_for(id), self.app.window_state(id))
            else {
                continue;
            };
            let size = state.size();
            let theme = self.app.theme().clone();
            let direction = self.app.layout_direction(id);
            let safe_area = self.app.environment_for(id, &rustnative_core::keys::SAFE_AREA);
            let tree = self.trees.entry(id).or_default();
            tree.realize(&view, &theme, size, self.measurer, direction, safe_area);
            let motion = self.app.environment_for(id, &rustnative_core::keys::REDUCED_MOTION);
            let now = self.executor.now();
            self.animators.entry(id).or_default().after_realize(tree, motion, now);
        }
        self.schedule_frame();
        if !self.trees.contains_key(&self.window) {
            self.window = WindowId::PRIMARY;
        }
    }

    // ------------------------------------------------------------------
    // Process lifecycle
    // ------------------------------------------------------------------

    /// Every restart on what is stored comes through here: the application
    /// that the factory makes next is in another process than this one. A
    /// launch, and what completes one ([`Self::relaunch_fresh`]), stays in
    /// the process it is in, as two applications side by side do.
    fn begin_next_process(&mut self) -> Factory {
        rustnative_core::persistence::begin_another_process();
        std::mem::replace(&mut self.factory, Box::new(|_, _, _| unreachable_factory()))
    }

    /// Kills the process without warning — no flush, no lifecycle event, no
    /// destructor — and launches it again against the same durable state
    /// store. Only what was flushed before the kill survives, exactly as on
    /// a host that reclaims a background process: the killed application is
    /// leaked rather than dropped, so nothing a component does on unmount or
    /// in `Drop` can save state a real kill would lose (L4-F2). Tasks it
    /// handed to the shared thread pool are not cancelled and may still
    /// finish; their results reach nothing, but one that writes to the
    /// store itself would outlive the kill, which a real kill does not
    /// allow.
    ///
    /// What the killed process reserved in the store for some real time stays
    /// reserved, as after a real kill, but virtual time does not shorten it:
    /// a mutation that `rustnative_data`'s offline queue was sending is not
    /// sent again for up to 30 real seconds.
    #[must_use]
    pub fn kill_and_restore(self) -> Self {
        self.start_next_process(|_| {})
    }

    /// Ends this process as [`Self::kill_and_restore`] says and launches the
    /// next one: the one way every restart takes, so that none runs a
    /// destructor or forgets the host that the test set up (L4-F2). What the
    /// test changed while the application ran ([`Self::set_window_mode`],
    /// [`Self::set_keyboard_inset`], [`Self::application_mut`]) belongs to
    /// the process that ends.
    fn start_next_process(mut self, deliver: impl FnOnce(&mut Self)) -> Self {
        // The killed process's leftovers are not the test's; the new one's
        // are, so exhaustive mode carries over (L4-F21).
        let exhaustive = std::mem::take(&mut self.exhaustive);
        let factory = self.begin_next_process();
        let services = self.services.clone();
        let theme = self.theme.clone();
        let state = Arc::clone(&self.state);
        let http = self.http.take();
        let measurer = self.measurer;
        let capabilities =
            self.app.environment_for(WindowId::PRIMARY, &rustnative_core::keys::CAPABILITIES);
        std::mem::forget(self);
        Self::start(factory, services, theme, state, |next| {
            next.http = http;
            next.measurer = measurer;
            next.exhaustive = exhaustive;
            next.app.set_environment(&rustnative_core::keys::CAPABILITIES, capabilities);
            deliver(next);
        })
    }

    /// Terminates politely — `Lifecycle::Terminating`, which flushes — then
    /// launches again against the same state store.
    ///
    /// # Panics
    ///
    /// When the flush on termination fails: the state it would have kept
    /// is lost.
    #[must_use]
    #[allow(clippy::panic, reason = "a lost flush must fail the test, as it loses state")]
    pub fn terminate_and_relaunch(mut self) -> Self {
        if let Err(error) = self.lifecycle(Lifecycle::Terminating) {
            panic!("persisting state on termination failed: {error}");
        }
        self.kill_and_restore()
    }

    /// Kills the process as [`Self::kill_and_restore`] does and launches a
    /// new one against the same state store, delivering `url` before it has
    /// settled — a deep link arriving *during* restoration, the collision
    /// the lifecycle suite exists to test.
    #[must_use]
    pub fn relaunch_with_deep_link(self, url: &str) -> Self {
        self.start_next_process(|next| {
            next.app.open_url(url);
        })
    }

    /// Changes the theme — a configuration change — re-rendering and
    /// re-realizing without restarting.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme.clone();
        self.app.set_theme(theme);
        self.settle();
    }

    fn violations(&self) -> Vec<String> {
        let mut violations = Vec::new();
        let pending = self.executor.pending_task_count();
        if pending > 0 {
            violations.push(format!("{pending} task(s) still pending"));
        }
        if let Some(http) = &self.http {
            violations.extend(http.violations());
        }
        for (window, request) in &self.input_requests {
            violations.push(format!("unconsumed input request in {window:?}: {request:?}"));
        }
        for (window, request) in &self.animation_requests {
            violations.push(format!("unconsumed animation request in {window:?}: {request:?}"));
        }
        violations
    }
}

#[allow(clippy::panic, reason = "unreachable by construction: the placeholder is never called")]
fn unreachable_factory() -> Application {
    panic!("a headless application's factory was used after it was moved")
}

impl Drop for HeadlessApp {
    #[allow(
        clippy::panic,
        reason = "exhaustive mode is an assertion; failing it must fail the test"
    )]
    fn drop(&mut self) {
        if self.exhaustive && !std::thread::panicking() {
            let violations = self.violations();
            assert!(
                violations.is_empty(),
                "exhaustive mode: the test left unasserted work:\n  {}",
                violations.join("\n  ")
            );
        }
    }
}

/// Whether typing reaches `node`: a text field, or a multi-line text
/// control (both report `Event::TextChanged`).
fn is_text_field(node: &crate::tree::RealizedNode) -> bool {
    node.kind == NodeKind::TextInput
        || matches!(node.control, Some(rustnative_core::Control::MultilineText { .. }))
}

/// Whether a person changes a value in `node`, unless it is read-only.
fn holds_value(node: &crate::tree::RealizedNode) -> bool {
    use rustnative_core::Control;
    let shown = |control: &Control| {
        matches!(
            control,
            Control::Link { .. }
                | Control::Progress { .. }
                | Control::Separator
                | Control::Image { .. }
        )
    };
    is_text_field(node) || node.control.as_ref().is_some_and(|control| !shown(control))
}

/// Why nothing a person does changes a read-only control
/// ([`rustnative_core::AccessibilityInfo::read_only`]).
const READ_ONLY: &str = "it is read-only";

/// Refuses a control that nothing a person does changes.
fn changeable(node: &crate::tree::RealizedNode) -> Result<(), QueryError> {
    if node.accessibility.is_read_only() { Err(not_interactable(node, READ_ONLY)) } else { Ok(()) }
}

/// Ends a test whose `key` a person could not have pressed, or that nothing
/// here would act on.
#[allow(
    clippy::panic,
    reason = "documented at `HeadlessApp::press`: such a key must fail the test"
)]
fn not_pressed(key: KeyCode, error: &QueryError) -> ! {
    panic!("{key:?} was not pressed: {error}")
}

fn not_interactable(node: &crate::tree::RealizedNode, reason: &str) -> QueryError {
    QueryError::NotInteractable { node: describe(node), reason: reason.to_owned() }
}

/// The state a click or [`HeadlessApp::toggle`] gives a toggle: a check box
/// and a switch flip, a radio button turns on; `None` for anything else.
fn toggled(control: &rustnative_core::Control) -> Option<bool> {
    use rustnative_core::Control;
    match control {
        Control::Checkbox { checked, .. } => Some(!checked),
        Control::Toggle { on, .. } => Some(!on),
        Control::Radio { .. } => Some(true),
        _ => None,
    }
}

/// Rounds in a row that deliver nothing, with tasks still ready, after which
/// [`HeadlessApp::settle`] takes those tasks for busy and stops: each round
/// gives them two pumps of up to 64 passes, so a finite cooperative loop of
/// some thousands of steps still finishes inside one settle (L7).
pub const BUSY_ROUNDS: u32 = 100;
