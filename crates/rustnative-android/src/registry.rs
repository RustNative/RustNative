//! Every window of the running application, and the work each one does:
//! the Android counterpart of the Linux backend's `WindowRegistry`.
//!
//! A window is an activity. The registry owns the application; an
//! activity is attached to its window when Android creates it and detached
//! when Android destroys it — the application, its components, and their
//! state outlive every activity.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rustnative_core::{Application, Event, Lifecycle, NodeId, Size, WindowId};

use crate::backend::{Flow, Work, post, post_later};
use crate::idle::idle_pass;
use crate::jni_host::{Arg, Class, JavaRef, Ret, call_static};
use crate::rendering::realization::Renderer;
use crate::{Error, NativeContext, protocol};

/// One window's native state.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent facts about one window, each changing on its own"
)]
pub(crate) struct WindowRuntime {
    pub(crate) id: WindowId,
    /// The activity showing it, while one does.
    pub(crate) activity: Option<JavaRef>,
    /// The number that activity, its views and its surfaces are known by
    /// (0: none is attached). It is [`next_identity`]'s, so what an
    /// activity says after Rust let it go finds no window: neither the one
    /// it showed nor one of an application started since.
    pub(crate) activity_id: u64,
    /// The number its activity was asked for under, which the intent
    /// carries to every activity the system makes of it (0: the launcher's).
    opened_as: u64,
    /// The activity's root `RnLayout`.
    pub(crate) root: Option<JavaRef>,
    /// The views (`None` until an activity is attached).
    pub(crate) renderer: Option<Renderer>,
    /// The content size the tree is laid out at (dp).
    pub(crate) size: Size,
    /// The root's size in pixels.
    pub(crate) pixels: (i32, i32),
    /// System bars, cutout, IME, and gesture insets, in pixels.
    pub(crate) insets: [i32; 16],
    pub(crate) density: f32,
    /// The application closed it, or its activity finished.
    pub(crate) destroyed: bool,
    /// An activity was asked for and has not arrived.
    pub(crate) opening: bool,
    /// Whether a wake is already on its way to the looper.
    wake_pending: Arc<AtomicBool>,
    /// Pointer, keyboard, and input-method state.
    pub(crate) input: crate::input::InputState,
    /// Whether the activity currently claims the system back gesture.
    pub(crate) back_claimed: bool,
    /// What the host last said of its activity.
    pub(crate) traits: Option<crate::host_traits::HostTraits>,
    /// Whether the activity is started (visible).
    pub(crate) started: bool,
    /// Whether the activity was stopped since it was last seen (a start then
    /// brings it forward, rather than creating it).
    pub(crate) backgrounded: bool,
    /// Whether the activity was stopped, and has not been started since nor
    /// followed by another.
    pub(crate) hidden: bool,
    /// Whether no window was in sight when this one's activity was asked for.
    pub(crate) asked_hidden: bool,
    /// The options menu last sent to the activity.
    pub(crate) menu: Option<Vec<crate::menus::Entry>>,
    /// Running animations and transitions (`animation`).
    pub(crate) animation: crate::animation::AnimationState,
    /// The inspection overlay over the window, while one shows.
    pub(crate) overlay: Option<JavaRef>,
}

impl std::fmt::Debug for WindowRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowRuntime")
            .field("id", &self.id)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl WindowRuntime {
    fn new(id: WindowId, density: f32) -> Self {
        Self {
            id,
            activity: None,
            activity_id: 0,
            opened_as: 0,
            root: None,
            renderer: None,
            size: Size::new(0, 0),
            pixels: (0, 0),
            insets: [0; 16],
            density,
            destroyed: false,
            opening: false,
            wake_pending: Arc::new(AtomicBool::new(false)),
            input: crate::input::InputState::default(),
            back_claimed: false,
            traits: None,
            started: false,
            backgrounded: false,
            hidden: false,
            asked_hidden: false,
            menu: None,
            animation: crate::animation::AnimationState::default(),
            overlay: None,
        }
    }

    /// The views are laid out at the size the activity has: from here on
    /// what moves, moves in sight.
    fn sized(&mut self) {
        if let (Some(renderer), true) =
            (self.renderer.as_mut(), self.size.width > 0 && self.size.height > 0)
        {
            renderer.sized = true;
        }
    }
}

/// Tells `window`'s components of `event` in the middle of a change to its
/// views; whether they heard. A panic they raise goes on in work of its own:
/// the policy may keep the window, whose views are then what its tree says.
pub(crate) fn tell(application: &RefCell<Application>, window: WindowId, event: Event) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        application.borrow_mut().dispatch_to_window(window, event)
    }))
    .unwrap_or_else(|payload| {
        post(Work::Panicked(window, payload.into()));
        false
    })
}

/// A number nothing in this process has had: window ids begin again with
/// each application, and a window has several activities over its life.
fn next_identity() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Every window of the application.
pub(crate) struct WindowRegistry {
    pub(crate) application: RefCell<Application>,
    pub(crate) windows: HashMap<WindowId, WindowRuntime>,
    /// The host's traits, last read.
    pub(crate) traits: crate::host_traits::HostTraits,
    /// What this backend realizes on the device, as last asked.
    pub(crate) capabilities: rustnative_core::PlatformCapabilities,
    /// An idle callback has been asked for and has not run: shared with
    /// every window's resume (`ask_idle`), so one is queued at a time for
    /// the whole application. Per registry, so an application started
    /// again in the same process begins clean (R8).
    pub(crate) idle_asked: Arc<AtomicBool>,
    /// Whether visible-range changes are being reported.
    reporting_ranges: bool,
    /// The application was told that it ends, which is said once.
    pub(crate) ended: bool,
    /// What the backend waits for, by token.
    pub(crate) timers: crate::timers::Timers,
}

impl WindowRegistry {
    pub(crate) fn new(application: Application) -> Self {
        Self {
            application: RefCell::new(application),
            windows: HashMap::new(),
            traits: crate::host_traits::HostTraits::default(),
            capabilities: rustnative_core::PlatformCapabilities::default(),
            idle_asked: Arc::new(AtomicBool::new(false)),
            reporting_ranges: false,
            ended: false,
            timers: crate::timers::Timers::new(),
        }
    }

    /// Runs `f` against the application.
    ///
    /// # Panics
    ///
    /// Panics if `f` reaches the application again (the backend never
    /// nests work, so it cannot).
    pub(crate) fn with_application<R>(&self, f: impl FnOnce(&mut Application) -> R) -> R {
        f(&mut self.application.borrow_mut())
    }

    /// The window the activity numbered `activity` shows, while it does.
    pub(crate) fn window_shown_by(&self, activity: u64) -> Option<WindowId> {
        let shown = |runtime: &&WindowRuntime| activity != 0 && runtime.activity_id == activity;
        self.windows.values().find(shown).map(|runtime| runtime.id)
    }

    /// The window whose activity was asked for as `number`.
    pub(crate) fn window_opened_as(&self, number: u64) -> Option<WindowId> {
        let opened = |runtime: &&WindowRuntime| number != 0 && runtime.opened_as == number;
        self.windows.values().find(opened).map(|runtime| runtime.id)
    }

    /// What the backend does after a piece of work, whatever it was: says
    /// whether anything is left to run, and if so has it save what is due.
    pub(crate) fn flow(&mut self) -> Flow {
        let primary_gone =
            self.windows.get(&WindowId::PRIMARY).is_some_and(|runtime| runtime.destroyed);
        if primary_gone {
            return Flow::Finished;
        }
        crate::lifecycle::save_when_due(self);
        Flow::Continue
    }

    // ---- Activities. ----

    /// Attaches `activity` (with its root layout) to `window`: creates the
    /// window's views and shows its tree.
    pub(crate) fn attach_activity(
        &mut self,
        window: WindowId,
        activity: JavaRef,
        root: JavaRef,
        intent: Option<&JavaRef>,
    ) -> Result<(), Error> {
        if self.windows.get(&window).is_some_and(|runtime| runtime.renderer.is_some()) {
            // Another activity shows the window still: its views go with it.
            self.activity_gone(window);
        }
        let activity_id = next_identity();
        call_static(
            Class::Bridge,
            "attach",
            "(Landroid/app/Activity;Landroid/view/View;J)V",
            &[
                Arg::Obj(&activity),
                Arg::Obj(&root),
                Arg::Long(i64::try_from(activity_id).unwrap_or(0)),
            ],
        )?;
        let density = call_static(
            Class::Bridge,
            "density",
            "(Landroid/content/Context;)F",
            &[Arg::Obj(&activity)],
        )?
        .float()
        .max(0.1);
        let runtime =
            self.windows.entry(window).or_insert_with(|| WindowRuntime::new(window, density));
        runtime.activity_id = activity_id;
        runtime.activity = Some(activity.clone());
        runtime.root = Some(root);
        runtime.renderer = Some(Renderer::new(activity_id, activity, density));
        // A frame asked for through the last activity does not arrive.
        runtime.animation.frame_requested = false;
        runtime.density = density;
        runtime.opening = false;
        runtime.hidden = false;
        runtime.destroyed = false;
        runtime.back_claimed = false;
        runtime.menu = None;
        crate::posture::watch(runtime);
        let wake_pending = Arc::clone(&runtime.wake_pending);
        let idle_asked = Arc::clone(&self.idle_asked);
        // A task finishing on another thread wakes this window through the
        // main looper. A pump that leaves tasks ready goes on through an
        // idle handler instead: the looper runs those only once no input
        // or frame is waiting, where its own queue would run the pump
        // ahead of them (L3-F22; `Registry::idle` pumps every window).
        let host = rustnative_core::HostWake::new(
            move || {
                if !wake_pending.swap(true, Ordering::AcqRel) {
                    crate::looper::post(move || post(Work::Pump(window)));
                }
            },
            move || ask_idle(&idle_asked),
        );
        self.with_application(|application| {
            if let Some(scheduler) = application.scheduler_for(window) {
                scheduler.set_host(host);
            }
        });
        self.refresh_host_traits()?;
        // The root may have its size already (the activity was laid out
        // before the application attached): that is the window's size.
        let root_frame = self
            .windows
            .get(&window)
            .and_then(|runtime| runtime.root.as_ref())
            .map(crate::rendering::controls::frame);
        if let Some([_, _, width, height]) = root_frame
            && width > 0
            && height > 0
        {
            self.resized(window, width, height)?;
        }
        // The views about to be made are new: none has the focus yet.
        if let Some(runtime) = self.windows.get_mut(&window) {
            runtime.input.focused = None;
            // Nor is the keyboard shown for one of them.
            runtime.input.keyboard_shown = false;
        }
        self.with_application(|application| application.adopt_focus(window, None));
        self.render(window)?;
        if let Some(intent) = intent
            && window == WindowId::PRIMARY
        {
            self.intent(window, intent)?;
        }
        self.after_change(window)
    }

    /// Ends every activity (the application is over).
    pub(crate) fn finish_activities(&self) {
        for runtime in self.windows.values() {
            if let Some(activity) = &runtime.activity {
                crate::jni_host::best_effort(
                    Class::Bridge,
                    "finishWindow",
                    "(Landroid/app/Activity;)V",
                    &[Arg::Obj(activity)],
                );
            }
        }
    }

    /// Restores what the backend changed outside its own views (the soft
    /// keyboard, a back claim) — on a panic, and when the backend stops.
    pub(crate) fn restore_host_state(&mut self) {
        for runtime in self.windows.values_mut() {
            runtime.input.release();
            if runtime.back_claimed {
                if let Some(activity) = &runtime.activity {
                    crate::jni_host::best_effort(
                        Class::Bridge,
                        "setBackHandled",
                        "(Landroid/app/Activity;Z)V",
                        &[Arg::Obj(activity), Arg::Bool(false)],
                    );
                }
                runtime.back_claimed = false;
            }
        }
    }

    /// Releases every window's views.
    pub(crate) fn release_all(&mut self) {
        self.restore_host_state();
        for runtime in self.windows.values_mut() {
            if let Some(renderer) = runtime.renderer.as_mut() {
                renderer.release();
            }
            // The views' surfaces go with them; their destruction callbacks
            // reach a stopped backend, so they are released here.
            crate::surface::release_all(runtime.activity_id);
            runtime.activity_id = 0;
        }
    }

    // ---- Work. ----

    /// Runs one work item.
    pub(crate) fn handle(&mut self, work: Work) -> Result<Flow, Error> {
        match work {
            Work::Event(window, event) => self.dispatch(window, event)?,
            Work::Pump(window) => self.pump(window)?,
            Work::Resized(window, width, height) => self.resized(window, width, height)?,
            Work::Insets(window, insets) => self.insets_changed(window, insets)?,
            Work::Lifecycle(window, what, argument) => {
                return crate::lifecycle::step(self, window, what, argument);
            }
            Work::ViewEvent { window, tag, event, a, b, text } => {
                self.view_event(window, tag, event, a, b, text)?;
            }
            Work::Back { window, phase, progress, edge } => {
                crate::input::back(self, window, phase, progress, edge)?;
            }
            Work::Intent(window, intent) => self.intent(window, &intent)?,
            Work::Frame(window, nanos) => crate::animation::frame(self, window, nanos)?,
            Work::Idle => self.idle()?,
            Work::Timer(token) => crate::timers::fired(self, token)?,
            Work::CloseRequested(window) => self.close_requested(window)?,
            Work::FocusMoved(window) => self.sync_focus(window)?,
            Work::Call(call) => call(self),
            Work::Panicked(_, payload) => payload.resume(),
        }
        Ok(self.flow())
    }

    /// Delivers `event` to `window`'s components and realizes the result.
    pub(crate) fn dispatch(&mut self, window: WindowId, event: Event) -> Result<(), Error> {
        let handled =
            self.with_application(|application| application.dispatch_to_window(window, event));
        if handled {
            self.render(window)?;
        }
        self.after_change(window)
    }

    /// What follows every change the application made.
    pub(crate) fn after_change(&mut self, window: WindowId) -> Result<(), Error> {
        crate::input::apply_requests(self, window)?;
        crate::animation::apply_requests(self, window)?;
        crate::input::sync_back(self, window)?;
        // Through the window's one resume (R2): the idle handler serves both.
        self.with_application(|application| application.request_deferred_pump_for(window));
        self.sync()?;
        crate::surfaces::apply(self)?;
        if self.with_application(Application::take_quit_request) {
            // In a turn of the looper's own: this may be the answer to a
            // close request, and one that is always answered by asking again
            // must leave input and frames their turns.
            post_later(Work::CloseRequested(WindowId::PRIMARY));
        }
        Ok(())
    }

    /// The main thread is idle: run ready tasks and deferred work, one
    /// window at a time. This is every window's resume running (R2): all
    /// are reported before any is pumped, so a pump that leaves work ready
    /// asks for the next idle callback, only one is queued at a time, and
    /// a window's pump that unwinds leaves no other window's slot taken
    /// (S2). If one does unwind, idle is asked for again, so the windows
    /// after it still get their pump ([`idle_pass`]).
    fn idle(&mut self) -> Result<(), Error> {
        self.idle_asked.store(false, Ordering::Release);
        startup_settled();
        let windows: Vec<WindowId> = self.windows.keys().copied().collect();
        let asked = Arc::clone(&self.idle_asked);
        idle_pass(
            self,
            &windows,
            |registry, window| {
                registry.with_application(|application| application.resume_fired_for(window));
            },
            Self::idle_window,
            move || {
                let _resumed = ask_idle(&asked);
            },
        )
    }

    /// One window's share of the idle pass: its ready tasks and the results
    /// that came while it was pumped, whose wakes were held back for this,
    /// then one slice of its deferred work.
    fn idle_window(&mut self, window: WindowId) -> Result<(), Error> {
        self.pump(window)?;
        if self.with_application(|application| application.pump_deferred_for(window)) {
            self.render(window)?;
        }
        self.after_change(window)
    }

    fn pump(&mut self, window: WindowId) -> Result<(), Error> {
        if let Some(runtime) = self.windows.get(&window) {
            runtime.wake_pending.store(false, Ordering::Release);
        }
        let inspected = crate::inspect::poll(self, window);
        if self.with_application(|application| application.pump_tasks_for(window)) || inspected {
            self.render(window)?;
        }
        self.after_change(window)
    }

    fn resized(&mut self, window: WindowId, width: i32, height: i32) -> Result<(), Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        runtime.pixels = (width, height);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "a window's size in pixels over its density"
        )]
        let dp = |pixels: i32| (pixels.max(0) as f32 / runtime.density).floor() as u32;
        let size = Size::new(dp(width), dp(height));
        if runtime.size == size || runtime.destroyed {
            runtime.sized();
            return Ok(());
        }
        runtime.size = size;
        crate::environment::window_changed(self, window);
        self.with_application(|application| {
            application.dispatch_to_window(window, Event::WindowResized { window, size });
        });
        self.render(window)?;
        self.relayout(window)?;
        if let Some(runtime) = self.windows.get_mut(&window) {
            runtime.sized();
        }
        self.after_change(window)
    }

    fn insets_changed(&mut self, window: WindowId, insets: [i32; 16]) -> Result<(), Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        if runtime.insets == insets {
            return Ok(());
        }
        runtime.insets = insets;
        crate::environment::window_changed(self, window);
        self.render(window)?;
        // The root is laid out inside the safe area, which just changed.
        self.relayout(window)?;
        self.after_change(window)
    }

    /// A view reported something: translated into the portable event for
    /// its node.
    fn view_event(
        &mut self,
        window: WindowId,
        tag: i32,
        event: i32,
        a: i64,
        b: i64,
        text: Option<String>,
    ) -> Result<(), Error> {
        if tag == protocol::MENU_TAG {
            let id = text.unwrap_or_default();
            return crate::menus::chosen(self, window, &id, a == 1);
        }
        if event == protocol::EV_FOCUS || event == protocol::EV_BLUR {
            return self.sync_focus(window);
        }
        if event == protocol::EV_KEYBOARD {
            // The person may have tapped what a render gave the focus, before
            // that was told.
            self.sync_focus(window)?;
            crate::input::keyboard_asked(self, window);
            return Ok(());
        }
        let node = self
            .windows
            .get(&window)
            .and_then(|runtime| runtime.renderer.as_ref())
            .and_then(|renderer| renderer.registry.node_for_tag(tag));
        if event == protocol::EV_SURFACE {
            // Its node may be gone already: removing it is what destroyed it.
            return crate::surface::changed(self, window, node, tag, a, b);
        }
        let Some(node) = node else { return Ok(()) };
        if event == protocol::EV_SCROLL {
            return self.list_scrolled(window);
        }
        if event == protocol::EV_REVEAL {
            return self.reveal(window, node);
        }
        if event == protocol::EV_ACCESSIBILITY {
            let Some(action) = crate::accessibility::action_of(a, text.as_deref()) else {
                return Ok(());
            };
            let element = self
                .windows
                .get(&window)
                .and_then(|runtime| runtime.renderer.as_ref())
                .and_then(|renderer| renderer.accessibility.elements.get(&node)?.named(b));
            if b >= 0 && element.is_none() {
                // Meant for an element that is gone: not for what held it.
                return Ok(());
            }
            return self
                .dispatch(window, Event::AccessibilityAction { target: node, element, action });
        }
        if event == protocol::EV_DRAG {
            return self.drag(window, node, a, b, text.as_deref());
        }
        let Some(portable) = translate_view_event(node, event, a, b, text) else { return Ok(()) };
        let controlled = matches!(
            portable,
            Event::Toggled { .. }
                | Event::ValueChanged { .. }
                | Event::SelectionChanged { .. }
                | Event::DateChanged { .. }
                | Event::TabSelected { .. }
        );
        self.dispatch(window, portable)?;
        if controlled {
            // A controlled control shows what the component decided, not
            // what the person did, when the two differ.
            self.resync_node(window, node)?;
        }
        Ok(())
    }

    /// Tells the components where the focus went, if it is not where they
    /// were last told: once for each move, whoever made it. Android is asked
    /// who has it. What its views report says only that it moved: a render
    /// mutes them (`echo`), and one that waits its turn may be out of date.
    fn sync_focus(&mut self, window: WindowId) -> Result<(), Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        let (Some(renderer), Some(root)) = (runtime.renderer.as_ref(), runtime.root.as_ref())
        else {
            return Ok(());
        };
        let now = renderer.focused(root)?;
        let before = std::mem::replace(&mut runtime.input.focused, now);
        runtime.input.fell = None;
        if before == now {
            // The render that took what had the focus forgot it already.
            return match now {
                Some(_) => Ok(()),
                None => crate::input::focus_gone(self, window),
            };
        }
        crate::input::focus_moved(self, window, now)?;
        // Not one that is gone, before or since: core has nobody to tell.
        let shown = |registry: &Self, node: &NodeId| {
            let runtime = registry.windows.get(&window);
            let renderer = runtime.and_then(|runtime| runtime.renderer.as_ref());
            renderer.is_some_and(|renderer| renderer.snapshot.contains(*node))
        };
        if let Some(target) = before.filter(|node| shown(self, node)) {
            self.dispatch(window, Event::FocusLost { target })?;
        }
        if let Some(target) = now.filter(|node| shown(self, node)) {
            self.dispatch(window, Event::FocusGained { target })?;
            self.reveal(window, target)?;
        }
        Ok(())
    }

    /// Scrolls to `node` if it is, or is in, a row that a virtual list keeps
    /// realized further away than Android scrolls
    /// ([`Renderer::head_for`]).
    fn reveal(&mut self, window: WindowId, node: NodeId) -> Result<(), Error> {
        // The rows around it may turn out longer than was said, more than
        // once: each pass realizes and measures those the last one led to.
        const MAX_PASSES: usize = 4;
        for pass in 0..MAX_PASSES {
            let headed = |registry: &mut Self, f: &dyn Fn(&mut Renderer) -> bool| {
                let runtime = registry.windows.get_mut(&window);
                runtime.and_then(|runtime| runtime.renderer.as_mut()).is_some_and(f)
            };
            if !headed(self, &|renderer| renderer.head_for(node, pass > 0)) {
                break;
            }
            // What answers realizes the rows there, which lays the list out;
            // nothing may.
            self.report_ranges(window)?;
            if headed(self, &|renderer| renderer.is_heading()) {
                self.relayout(window)?;
                self.report_ranges(window)?;
            }
        }
        Ok(())
    }

    /// Re-applies `node`'s declared content to its view.
    fn resync_node(&self, window: WindowId, node: NodeId) -> Result<(), Error> {
        let Some(renderer) =
            self.windows.get(&window).and_then(|runtime| runtime.renderer.as_ref())
        else {
            return Ok(());
        };
        let (Some(object), Some(tree_node)) =
            (renderer.registry.get(node), renderer.snapshot.get(node))
        else {
            return Ok(());
        };
        let _muted = crate::echo::Muted::new();
        crate::rendering::controls::update(object, tree_node)
    }

    /// A step of a drag over a drop target (`RnViews.setDropTarget`).
    fn drag(
        &mut self,
        window: WindowId,
        node: NodeId,
        step: i64,
        packed: i64,
        data: Option<&str>,
    ) -> Result<(), Error> {
        let density = self.windows.get(&window).map_or(1.0, |runtime| runtime.density);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            reason = "a position in pixels over the density"
        )]
        let dp = |pixels: i64| (pixels as f32 / density.max(0.1)).round() as i32;
        #[allow(clippy::cast_possible_truncation, reason = "the low half is the y position")]
        let y = i64::from(packed as i32);
        let position = rustnative_core::Point::new(dp(packed >> 32), dp(y));
        let data = crate::intents::drop_data(data.unwrap_or_default());
        let event = match step {
            1 => Event::DragEnter { target: node, data, position },
            2 => Event::DragOver { target: node, data, position },
            3 => Event::DragLeave { target: node },
            _ => Event::Drop { target: node, data, position },
        };
        self.dispatch(window, event)
    }

    fn list_scrolled(&mut self, window: WindowId) -> Result<(), Error> {
        if let Some(renderer) =
            self.windows.get_mut(&window).and_then(|runtime| runtime.renderer.as_mut())
        {
            renderer.update_visible_ranges();
        }
        self.report_ranges(window)
    }

    /// An intent: a deep link (`ACTION_VIEW`) or a share (`ACTION_SEND`).
    pub(crate) fn intent(&mut self, window: WindowId, intent: &JavaRef) -> Result<(), Error> {
        match crate::intents::read(intent) {
            crate::intents::Incoming::DeepLink(url) => {
                self.dispatch(WindowId::PRIMARY, Event::DeepLink { url })?;
            }
            crate::intents::Incoming::Share(share) => {
                self.dispatch(WindowId::PRIMARY, Event::ShareReceived { share })?;
            }
            crate::intents::Incoming::Nothing => {}
        }
        let _ = window;
        Ok(())
    }

    /// The person, or the application itself, asked for `window` to close:
    /// its components may keep it open (L6-F38).
    pub(crate) fn close_requested(&mut self, window: WindowId) -> Result<(), Error> {
        self.dispatch(window, Event::WindowCloseRequested { window })?;
        if !self.with_application(|application| application.close_answered(window)) {
            return Ok(());
        }
        if window == WindowId::PRIMARY {
            // The primary window's close is the application's end.
            self.lifecycle(Lifecycle::Terminating)?;
            self.close(window);
            Ok(())
        } else {
            self.sync()
        }
    }

    /// Realizes `window`'s current view.
    pub(crate) fn render(&mut self, window: WindowId) -> Result<(), Error> {
        let Some((tree, theme, direction, text_scale)) = self.with_application(|application| {
            let text_scale =
                application.environment_for(window, &rustnative_core::keys::TEXT_SCALE).get();
            application.view_for(window).map(|tree| {
                (
                    tree,
                    application.theme().clone(),
                    application.layout_direction(window),
                    text_scale,
                )
            })
        }) else {
            return Ok(());
        };
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        if runtime.destroyed {
            return Ok(());
        }
        let Some(renderer) = runtime.renderer.as_mut() else { return Ok(()) };
        renderer.set_scales(runtime.density, text_scale);
        let told = self
            .realize(window, &tree, &theme, direction)
            .map_err(|error| error.or_context(NativeContext::none().with_window(window)))?;
        if told {
            // Ends: a surface taken back is not held, so it is told once.
            return self.render(window);
        }
        crate::accessibility::after_render(self, window)?;
        crate::input::after_render(self, window)?;
        self.report_container_sizes(window)?;
        crate::animation::after_render(self, window)?;
        self.report_ranges(window)?;
        rustnative_core::perf::realized();
        Ok(())
    }

    /// Brings `window`'s views to `tree`. The surfaces it does not show are
    /// taken back first, while Android still has them: each handle is
    /// released and its node told, then the views change. Whether a
    /// component heard of one, so the tree may have changed again.
    fn realize(
        &mut self,
        window: WindowId,
        tree: &rustnative_core::Node,
        theme: &rustnative_core::Theme,
        direction: rustnative_core::LayoutDirection,
    ) -> Result<bool, Error> {
        let Self { application, windows, .. } = self;
        let Some(runtime) = windows.get_mut(&window) else { return Ok(false) };
        let (activity, density, size) = (runtime.activity_id, runtime.density, runtime.size);
        let (Some(renderer), Some(root)) = (runtime.renderer.as_mut(), runtime.root.as_ref())
        else {
            return Ok(false);
        };
        let mut told = false;
        let had = renderer.focused(root)?;
        let realized = renderer.render(tree, theme, direction, root, size, |tree, views| {
            let tell = |event| told |= tell(application, window, event);
            crate::surface::withdraw(activity, tree, |tag| views.node_for_tag(tag), density, tell)
        });
        let shown_again = renderer.take_shown_again();
        realized?;
        renderer.leave_hidden(root)?;
        // Hiding or replacing a view takes its focus, and outside touch mode
        // Android gives it to a view that can take it again while none has
        // it. Nobody heard: said in a later turn, so that a component whose
        // answer moves the focus again, for ever, leaves input its turns.
        let focused = renderer.focused(root)?;
        if focused != had {
            runtime.input.fell = Some(crate::input::Fell(focused));
        }
        if focused != runtime.input.focused {
            post_later(Work::FocusMoved(window));
        }
        for node in shown_again {
            post_later(Work::Call(Box::new(move |registry| {
                if let Err(error) = crate::surface::shown_again(registry, window, node) {
                    rustnative_core::log::error(&format!("a surface was not given back: {error}"));
                }
            })));
        }
        Ok(told)
    }

    /// Reports every virtual list whose visible range changed.
    fn report_ranges(&mut self, window: WindowId) -> Result<(), Error> {
        const MAX_PASSES: usize = 8;
        if self.reporting_ranges {
            return Ok(());
        }
        self.reporting_ranges = true;
        let mut outcome = Ok(());
        for _ in 0..MAX_PASSES {
            let changes = self
                .windows
                .get_mut(&window)
                .and_then(|runtime| runtime.renderer.as_mut())
                .map(Renderer::take_range_changes)
                .unwrap_or_default();
            if changes.is_empty() {
                break;
            }
            for (target, range) in changes {
                if let Err(error) =
                    self.dispatch(window, Event::VisibleRangeChanged { target, range })
                {
                    outcome = Err(error);
                    break;
                }
            }
            if outcome.is_err() {
                break;
            }
        }
        self.reporting_ranges = false;
        outcome
    }

    /// Lays `window` out again at its current size.
    pub(crate) fn relayout(&mut self, window: WindowId) -> Result<(), Error> {
        if let Some(runtime) = self.windows.get_mut(&window)
            && let (Some(renderer), Some(root)) = (runtime.renderer.as_mut(), runtime.root.clone())
        {
            renderer.relayout(&root, runtime.size)?;
        }
        self.report_container_sizes(window)?;
        crate::animation::after_render(self, window)
    }

    /// Reports the laid-out sizes of nodes a component decides by.
    fn report_container_sizes(&mut self, window: WindowId) -> Result<(), Error> {
        let watched = self.with_application(|application| application.watched_nodes(window));
        if watched.is_empty() {
            return Ok(());
        }
        let Some(renderer) =
            self.windows.get(&window).and_then(|runtime| runtime.renderer.as_ref())
        else {
            return Ok(());
        };
        let sizes: Vec<_> = watched
            .into_iter()
            .filter_map(|node| renderer.layout_size(node).map(|size| (node, size)))
            .collect();
        if self.with_application(|application| application.report_sizes(window, sizes)) {
            let refreshed = self.with_application(|application| {
                application.view_for(window).map(|tree| {
                    (tree, application.theme().clone(), application.layout_direction(window))
                })
            });
            if let Some((tree, theme, direction)) = refreshed
                && self.realize(window, &tree, &theme, direction)?
            {
                return self.render(window);
            }
        }
        Ok(())
    }

    /// Brings the activities in line with the application's windows: a new
    /// window asks for an activity; a closed one finishes its activity.
    pub(crate) fn sync(&mut self) -> Result<(), Error> {
        let desired = self.with_application(|application| application.window_ids());
        let closing: Vec<WindowId> = self
            .windows
            .iter()
            .filter(|(id, runtime)| !runtime.destroyed && !desired.contains(id))
            .map(|(id, _)| *id)
            .collect();
        for id in closing {
            self.close(id);
        }
        for id in desired {
            if id != WindowId::PRIMARY && !self.windows.contains_key(&id) {
                let runtime = WindowRuntime {
                    opening: true,
                    opened_as: next_identity(),
                    ..WindowRuntime::new(id, 1.0)
                };
                self.windows.insert(id, runtime);
                self.open(id)?;
            }
        }
        crate::menus::sync(self)
    }

    /// Asks Android for the activity of window `id`, which is entered as
    /// opening, from that of another one: one in sight if there is any, and
    /// the first window's if it can.
    fn open(&mut self, id: WindowId) -> Result<(), Error> {
        let from = self
            .windows
            .iter()
            .filter_map(|(id, runtime)| Some(((runtime.hidden, *id), runtime.activity.clone()?)))
            .min_by_key(|(order, _)| *order);
        let Some(runtime) = self.windows.get_mut(&id) else { return Ok(()) };
        // Without a window in sight Android may refuse, and does not say so.
        // Without any activity, as between two of a window's own, nobody is
        // asked at all. Both are asked again (`open_the_refused`).
        runtime.asked_hidden = from.as_ref().is_none_or(|((hidden, _), _)| *hidden);
        let opened_as = runtime.opened_as;
        let Some((_, activity)) = from else { return Ok(()) };
        let title = self
            .with_application(|application| {
                application.window_for(id).map(|definition| definition.title().to_owned())
            })
            .unwrap_or_default();
        call_static(
            Class::Bridge,
            "openWindow",
            "(Landroid/app/Activity;JLjava/lang/String;)V",
            &[
                Arg::Obj(&activity),
                Arg::Long(i64::try_from(opened_as).unwrap_or(0)),
                Arg::Str(&title),
            ],
        )?;
        Ok(())
    }

    /// A window is in front: asks again for those that were asked for while
    /// none was in sight, and have not come.
    pub(crate) fn open_the_refused(&mut self) -> Result<(), Error> {
        let refused: Vec<WindowId> = self
            .windows
            .iter()
            .filter(|(_, runtime)| runtime.opening && runtime.asked_hidden)
            .map(|(id, _)| *id)
            .collect();
        for id in refused {
            self.open(id)?;
        }
        Ok(())
    }

    /// Closes window `id`: its views go, and its activity finishes.
    pub(crate) fn close(&mut self, id: WindowId) {
        if self.windows.get(&id).is_none_or(|runtime| runtime.destroyed) {
            return;
        }
        crate::surface::take_all(self, id);
        let Some(runtime) = self.windows.get_mut(&id) else { return };
        runtime.destroyed = true;
        runtime.activity_id = 0;
        runtime.input.release();
        if let Some(renderer) = runtime.renderer.as_mut() {
            renderer.release();
        }
        if let Some(activity) = runtime.activity.take() {
            crate::jni_host::best_effort(
                Class::Bridge,
                "finishWindow",
                "(Landroid/app/Activity;)V",
                &[Arg::Obj(&activity)],
            );
        }
        runtime.root = None;
        if id != WindowId::PRIMARY {
            // Nothing asks for it again: ids are not used twice (L6-F42).
            // The primary one stays, to say that the application ended.
            self.windows.remove(&id);
        }
    }

    /// An activity was destroyed without finishing (the system will make a
    /// new one): its views go; the window stays.
    pub(crate) fn activity_gone(&mut self, id: WindowId) {
        crate::surface::take_all(self, id);
        if let Some(runtime) = self.windows.get_mut(&id) {
            runtime.activity_id = 0;
            runtime.input.release();
            if let Some(mut renderer) = runtime.renderer.take() {
                renderer.release();
            }
            runtime.activity = None;
            runtime.root = None;
            runtime.started = false;
            runtime.back_claimed = false;
        }
    }

    /// Reads the host's traits and capabilities, feeds them into the
    /// environment, and realizes what that changed in every window. Each
    /// window has the traits of its own activity, which may be on another
    /// display; the application has one environment, and the first window's
    /// stand in it.
    pub(crate) fn refresh_host_traits(&mut self) -> Result<(), Error> {
        let mut shown: Vec<(WindowId, JavaRef)> = self
            .windows
            .iter()
            .filter_map(|(id, runtime)| Some((*id, runtime.activity.clone()?)))
            .collect();
        shown.sort_unstable_by_key(|(id, _)| *id);
        let mut read = HashMap::new();
        let mut everywhere = false;
        for (at, (id, activity)) in shown.iter().enumerate() {
            let traits = crate::host_traits::read(activity)?;
            if at == 0 {
                everywhere = traits != self.traits;
                self.traits = traits.clone();
                self.with_application(|application| {
                    crate::host_traits::apply(application, &traits);
                });
            }
            read.insert(*id, traits);
        }
        if read.is_empty() {
            return Ok(());
        }
        let capabilities = crate::capabilities::current();
        let other = capabilities != self.capabilities;
        self.capabilities = capabilities.clone();
        self.with_application(|application| {
            application.set_environment(&rustnative_core::keys::CAPABILITIES, capabilities);
        });
        let windows: Vec<WindowId> = self.windows.keys().copied().collect();
        for window in windows {
            let mut changed = everywhere;
            if let (Some(runtime), Some(traits)) =
                (self.windows.get_mut(&window), read.remove(&window))
            {
                changed |= runtime.traits.as_ref().is_some_and(|before| *before != traits);
                runtime.density = traits.density;
                if let Some(renderer) = runtime.renderer.as_mut() {
                    renderer.styles.set_baseline(
                        rustnative_core::Theme::default().with_host_palette(&traits.palette),
                    );
                    if changed {
                        renderer.restyle_all();
                    }
                }
                runtime.traits = Some(traits);
            }
            crate::environment::window_changed(self, window);
            if changed || other {
                self.render(window)?;
            }
        }
        Ok(())
    }

    /// Reports one activity's own transition to its window
    /// (`WindowLifecycle`), logging a flush that failed.
    pub(crate) fn window_lifecycle(
        &mut self,
        window: WindowId,
        phase: rustnative_core::WindowLifecycle,
    ) {
        let flushed =
            self.with_application(|application| application.window_lifecycle(window, phase));
        if let Err(error) = flushed {
            rustnative_core::log::error(&format!("the window's state was not flushed: {error}"));
        }
    }

    /// Delivers a lifecycle event (state is flushed first by the core).
    pub(crate) fn lifecycle(&mut self, lifecycle: Lifecycle) -> Result<(), Error> {
        if lifecycle == Lifecycle::Terminating && std::mem::replace(&mut self.ended, true) {
            return Ok(());
        }
        let flushed = self.with_application(|application| application.lifecycle(lifecycle));
        if let Err(error) = flushed {
            rustnative_core::log::error(&format!("state was not flushed: {error}"));
        }
        if self.ended {
            // Its views go: showing what it changed would tell its components
            // more, of a size or a surface, and that is saved by nobody.
            return Ok(());
        }
        let windows: Vec<WindowId> = self.windows.keys().copied().collect();
        for window in windows {
            self.render(window)?;
        }
        Ok(())
    }
}

/// The first idle after the first frame: the content has been drawn (the
/// looper drew it before going idle) and nothing is left to do. Logs the
/// startup trace once, as one line `rustnative bench --target android`
/// reads from logcat.
fn startup_settled() {
    use rustnative_core::perf::{self, StartupPhase};
    if !perf::reached(StartupPhase::FirstFrame) {
        return;
    }
    perf::mark(StartupPhase::FirstContent);
    if perf::mark(StartupPhase::Interactive) {
        let trace = perf::startup_trace();
        let ms =
            |phase| trace.get(phase).map_or(-1.0, |at: std::time::Duration| at.as_secs_f64() * 1e3);
        crate::log::info(&format!(
            "rustnative startup: {{\"runtime_ready_ms\":{:.1},\"first_frame_ms\":{:.1},\"first_content_ms\":{:.1},\"interactive_ms\":{:.1}}}",
            ms(StartupPhase::RuntimeReady),
            ms(StartupPhase::FirstFrame),
            ms(StartupPhase::FirstContent),
            ms(StartupPhase::Interactive),
        ));
    }
}

/// The portable event a view's report stands for.
fn translate_view_event(
    node: NodeId,
    event: i32,
    a: i64,
    _b: i64,
    text: Option<String>,
) -> Option<Event> {
    let index = |value: i64| usize::try_from(value).ok();
    Some(match event {
        protocol::EV_CLICK => Event::Click { target: node },
        protocol::EV_TEXT => Event::TextChanged { target: node, value: text.unwrap_or_default() },
        protocol::EV_TOGGLED => Event::Toggled { target: node, on: a != 0 },
        protocol::EV_VALUE => Event::ValueChanged { target: node, value: a },
        protocol::EV_SELECTION => Event::SelectionChanged { target: node, index: index(a) },
        protocol::EV_DATE => {
            let year = i32::try_from(a / 10000).ok()?;
            let month = u8::try_from((a / 100) % 100).ok()?;
            let day = u8::try_from(a % 100).ok()?;
            Event::DateChanged {
                target: node,
                date: rustnative_core::CalendarDate::new(year, month, day)?,
            }
        }
        protocol::EV_TAB => Event::TabSelected { target: node, index: index(a)? },
        _ => return None,
    })
}

/// A window's resume ([`rustnative_core::HostWake`]), which its deferred
/// work shares: asks the main looper, once until it runs, for the idle
/// callback (`Registry::idle`), which runs after the input and frames
/// already waiting. `RnBridge.scheduleIdle` also posts an empty message, so
/// a looper already blocked waiting sees the handler (R1). Called on the
/// main thread.
///
/// An idle callback already asked for serves every window, so this one's
/// resume is queued with it. A failed `scheduleIdle` is refused (S1): the
/// scheduler frees the window's slot and wakes it, and the pump that wake
/// posts asks again.
fn ask_idle(asked: &AtomicBool) -> rustnative_core::Resumed {
    if asked.swap(true, Ordering::AcqRel) {
        return rustnative_core::Resumed::Queued;
    }
    match call_static(Class::Bridge, "scheduleIdle", "()Z", &[]) {
        Ok(Ret::Bool(true)) => rustnative_core::Resumed::Queued,
        failed => {
            asked.store(false, Ordering::Release);
            rustnative_core::log::error(&format!(
                "the idle callback was not queued ({failed:?}); the window is woken to ask again"
            ));
            rustnative_core::Resumed::Refused
        }
    }
}
