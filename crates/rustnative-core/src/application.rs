//! Multi-window orchestration: opening/closing windows, routing events and
//! task completions to the right window's [`ComponentTree`], and applying
//! deferred window-open/close requests queued by components (see
//! [`crate::component::WindowRequests`]).
//!
//! This is a distinct responsibility from [`crate::window`] (which owns
//! what a window *is* and its live state) and from [`crate::component`]
//! (which owns one window's tree in isolation): coordinating *several*
//! independent trees, each with their own scheduler and services handle, is
//! its own concern — see the standards audit's P1.21 finding on module
//! boundaries for why this split exists.

mod answer;
mod recording;

use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::component::{Component, ComponentTree, RenderError, RootTree, WindowCommand};
use crate::event::Event;
use crate::identity::WindowId;
use crate::node::Node;
use crate::panic::{Kept, PanicAction, PanicPolicy, PanicReport};
use crate::scheduler::Scheduler;
use crate::services::Services;
use crate::style::Theme;
use crate::window::{Window, WindowState, apply_window_event, event_window_id};

type SharedState = std::rc::Rc<std::cell::RefCell<crate::persistence::StateCache>>;

struct WindowEntry {
    window: Window,
    state: WindowState,
    components: ComponentTree,
    /// The key path root its persisted state is under, if it persists.
    state_root: Option<String>,
}

/// The most windows one transaction opens. A window whose first render
/// opens more like itself would never stop.
const WINDOWS_AT_ONCE: usize = 64;

/// The root of what [`Application::take`] leaves behind: nothing.
struct Vacant;

impl Component for Vacant {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self
    }

    fn props(&self) -> &() {
        &()
    }

    fn set_props(&mut self, (): ()) {}

    fn view(&self) -> Node {
        Node::column("vacant", [])
    }

    fn update(&mut self, _: Event) {}
}

/// Owns every open window's component tree and routes events, task
/// completions, and deferred window-open/close requests between them.
///
/// # Example
///
/// ```
/// use rustnative_core::{
///     Application, Component, Event, Node, PanicPolicy, Size, Window, WindowId,
/// };
/// # struct Counter { count: u32 }
/// # impl Component for Counter {
/// #     type Props = ();
/// #     type Message = ();
/// #     fn new((): Self::Props) -> Self { Self { count: 0 } }
/// #     fn props(&self) -> &Self::Props { &() }
/// #     fn set_props(&mut self, (): Self::Props) {}
/// #     fn view(&self) -> Node { Node::button("increment", "Increment") }
/// #     fn update(&mut self, event: Event) {
/// #         if let Event::Click { .. } = event { self.count += 1; }
/// #     }
/// # }
///
/// let mut application = Application::new(
///     Counter::new(()),
///     Window::new("Counter", Size::new(400, 300)),
/// );
///
/// // A component panic would otherwise end the application; this one would
/// // rather lose a single window.
/// application.set_panic_policy(PanicPolicy::CloseWindow);
///
/// // Secondary windows get their own component tree and their own scheduler.
/// let second = application.open_window(
///     Counter::new(()),
///     Window::new("Another Counter", Size::new(300, 200)),
///     None,
/// );
/// assert_eq!(application.window_ids(), vec![WindowId::PRIMARY, second]);
///
/// // Events are routed per window; each tree keeps its own state.
/// application.dispatch_to_window(second, Event::Click {
///     target: rustnative_core::NodeId::from_key("increment"),
/// });
///
/// application.close_window(second);
/// assert_eq!(application.window_ids(), vec![WindowId::PRIMARY]);
/// ```
///
/// A platform backend takes it from here: `WindowsPlatform::run(&mut application)`
/// creates the native windows, runs the message loop, and feeds real input
/// back through `dispatch_to_window`.
pub struct Application {
    windows: HashMap<WindowId, WindowEntry>,
    primary_window: WindowId,
    next_window_id: u64,
    services: Kept<Services>,
    theme: Theme,
    panic_policy: PanicPolicy,
    /// Makes each window's scheduler, when the host supplied a way
    /// ([`Self::with_executor`], [`Self::with_host`]); otherwise each
    /// window's scheduler uses the shared default.
    schedulers: Option<std::rc::Rc<dyn Fn(WindowId) -> Scheduler>>,
    /// The proof of the thread this application was built on: the only
    /// thread it can be used on, since it is `!Send` (Review Focus 5).
    ui_thread: crate::UiThread,
    /// The environment every window's root starts from.
    environment: crate::environment::Environment,
    /// Tracing, history, recording, the overlay, and the inspection
    /// server (`crate::inspect`).
    inspection: crate::inspect::Inspection,
    /// The host's colors, once a backend has read them.
    host_palette: Option<crate::style::HostPalette>,
    /// Persisted-state buffers of closed windows whose last flush failed:
    /// retried by every later [`Self::flush_state`] rather than dropped
    /// with their trees. Each is under its window's state key, and the
    /// next window that opens with that key takes it over: there is one
    /// buffer for a key, and it holds the latest value.
    orphaned_state: std::collections::BTreeMap<String, SharedState>,
    /// Windows a component asked to keep open in answer to the close
    /// request being handled ([`Self::close_answered`]).
    kept_open: HashSet<WindowId>,
}

impl fmt::Debug for Application {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Application")
            .field("windows", &self.windows.len())
            .field("primary_window", &self.primary_window)
            .finish_non_exhaustive()
    }
}

/// Every window goes, whatever a component of another does as it goes: left
/// to the map, the first panic would leave the rest neither unmounted nor
/// dropped.
impl Drop for Application {
    fn drop(&mut self) {
        let mut failures = Vec::new();
        for id in self.window_ids() {
            let entry = self.windows.remove(&id);
            failures.extend(crate::panic::catch(false, || drop(entry)).err());
        }
        crate::panic::conclude("the application", failures);
    }
}

impl Application {
    /// Creates an application with a single primary window, default
    /// services, and the default theme.
    pub fn new<C: Component>(component: C, window: Window) -> Self {
        Self::with_services_and_theme(component, window, Services::default(), Theme::default())
    }

    /// Creates an application with a single primary window and `services`,
    /// using the default theme.
    pub fn with_services<C: Component>(component: C, window: Window, services: Services) -> Self {
        Self::with_services_and_theme(component, window, services, Theme::default())
    }

    /// Creates an application with a single primary window, `services`, and
    /// `theme`.
    pub fn with_services_and_theme<C: Component>(
        component: C,
        window: Window,
        services: Services,
        theme: Theme,
    ) -> Self {
        Self::build(component, window, services, theme, None)
    }

    /// Creates an application whose every window schedules its tasks on
    /// `executor`, shared by them all: an executor with its own threads
    /// (`TokioExecutor::dedicated`), or a [`crate::ManualExecutor`] so that
    /// a test controls every task and every delay. An executor its host
    /// drives needs one per window, each with that window's wake: use
    /// [`Self::with_host`].
    ///
    /// # Panics
    ///
    /// When the host drives `executor` ([`crate::Executor::driven_by_host`],
    /// a [`crate::HostExecutor`]), at once rather than at the first window
    /// (R5): shared by every window, it would keep only one window's wake.
    pub fn with_executor<C: Component>(
        component: C,
        window: Window,
        services: Services,
        theme: Theme,
        executor: std::sync::Arc<dyn crate::Executor>,
    ) -> Self {
        assert!(
            !executor.driven_by_host(),
            "a host-driven executor needs one per window with its wake: use Application::with_host"
        );
        let schedulers =
            move |_: WindowId| Scheduler::with_executor(std::sync::Arc::clone(&executor));
        let schedulers: std::rc::Rc<dyn Fn(WindowId) -> Scheduler> = std::rc::Rc::new(schedulers);
        Self::build(component, window, services, theme, Some(schedulers))
    }

    /// Creates an application whose every window gets its own executor
    /// together with that window's host wake: `host` makes both for a
    /// window, and the scheduler is built with them
    /// ([`Scheduler::with_host`]), so no window's executor runs a moment
    /// without its wake or shares another window's (R5, H3).
    pub fn with_host<C: Component>(
        component: C,
        window: Window,
        services: Services,
        theme: Theme,
        host: impl Fn(WindowId) -> (std::sync::Arc<dyn crate::Executor>, crate::HostWake) + 'static,
    ) -> Self {
        let schedulers = move |id: WindowId| {
            let (executor, wake) = host(id);
            Scheduler::with_host(executor, wake)
        };
        let schedulers: std::rc::Rc<dyn Fn(WindowId) -> Scheduler> = std::rc::Rc::new(schedulers);
        Self::build(component, window, services, theme, Some(schedulers))
    }

    fn scheduler_for_new_window(
        schedulers: Option<&std::rc::Rc<dyn Fn(WindowId) -> Scheduler>>,
        id: WindowId,
    ) -> Scheduler {
        schedulers.map_or_else(Scheduler::new, |schedulers| schedulers(id))
    }

    /// The buffer of a window that cannot persist (`why`): its values last
    /// as long as the window, and when the application has a store, the
    /// first one used is reported by the next flush.
    fn unpersisted(
        services: &Services,
        window: &Window,
        why: &str,
    ) -> crate::persistence::StateCache {
        if services.state_store().is_none() {
            return crate::persistence::StateCache::new(None);
        }
        crate::persistence::StateCache::unpersisted(format!(
            "window `{}` does not persist its state: {why}; its values last as long as it does",
            window.title()
        ))
    }

    fn build<C: Component>(
        component: C,
        window: Window,
        services: Services,
        theme: Theme,
        schedulers: Option<std::rc::Rc<dyn Fn(WindowId) -> Scheduler>>,
    ) -> Self {
        let services = Kept::new("the services", services);
        let primary_window = WindowId::PRIMARY;
        let key = window.state_key().unwrap_or(crate::window::MAIN).to_owned();
        let (state_root, state) = if crate::window::usable_state_key(&key) {
            // State saved before keys were window keys is under the root
            // type's name: read once and moved (L3-F10).
            let state = crate::persistence::StateCache::new(services.state_store().cloned())
                .with_legacy_root(key.clone(), std::any::type_name::<C>().to_owned());
            (Some(key), state)
        } else {
            (None, Self::unpersisted(&services, &window, "its state key is not usable"))
        };
        let entry = WindowEntry {
            state: WindowState::new(window.size()),
            components: ComponentTree::with_state(
                component,
                services.clone(),
                theme.clone(),
                Self::scheduler_for_new_window(schedulers.as_ref(), primary_window),
                state_root.clone().unwrap_or_default(),
                SharedState::new(state.into()),
            ),
            window,
            state_root,
        };
        let mut windows = HashMap::new();
        windows.insert(primary_window, entry);
        let mut application = Self {
            windows,
            primary_window,
            next_window_id: 1,
            services,
            theme,
            panic_policy: PanicPolicy::default(),
            schedulers,
            ui_thread: crate::UiThread::claim(),
            environment: crate::environment::Environment::new(),
            inspection: crate::inspect::Inspection::default(),
            host_palette: None,
            orphaned_state: std::collections::BTreeMap::new(),
            kept_open: HashSet::new(),
        };
        application.update_size_class(WindowId::PRIMARY);
        // A component may request another window from its first render. The
        // root tree is rendered while this Application is being
        // constructed, so drain those requests only after the primary
        // entry is installed.
        application.apply_queued_window_commands();
        application
    }

    /// Moves the application out, leaving an empty one in its place.
    ///
    /// For a host whose loop the application cannot block in: Android's
    /// main thread belongs to the host's own loop, so its backend's
    /// `Platform::run` adopts the application it was handed and returns,
    /// and the host's loop drives it from then on. What is left behind is
    /// an application like any other, with default services and one window
    /// that shows nothing, so nothing that can be asked of an application
    /// fails on it; dropping it does nothing.
    ///
    /// ```
    /// use rustnative_core::{Application, Component, Event, Node, Size, Window};
    /// # struct Root;
    /// # impl Component for Root {
    /// #     type Props = ();
    /// #     type Message = ();
    /// #     fn new((): Self::Props) -> Self { Self }
    /// #     fn props(&self) -> &Self::Props { &() }
    /// #     fn set_props(&mut self, (): Self::Props) {}
    /// #     fn view(&self) -> Node { Node::label("greeting", "Hello") }
    /// #     fn update(&mut self, _event: Event) {}
    /// # }
    /// let mut application = Application::new(Root, Window::new("Root", Size::new(320, 200)));
    /// let adopted = application.take();
    /// assert_eq!(adopted.window_ids().len(), 1);
    /// assert_eq!(application.window().title(), "");
    /// assert_eq!(application.view().depth(), 1);
    /// ```
    #[must_use]
    pub fn take(&mut self) -> Self {
        let vacant = Self::new(Vacant, Window::new("", crate::layout::Size::new(0, 0)));
        let mut taken = std::mem::replace(self, vacant);
        // The host it is taken to starts with nothing focused.
        for window in taken.window_ids() {
            taken.adopt_focus(window, None);
        }
        taken
    }

    /// Tells window `id` which of its nodes has the focus, as a host shows
    /// it in UI that is there already or made anew
    /// ([`ComponentTree::adopt_focus`]).
    pub fn adopt_focus(&mut self, id: WindowId, node: Option<crate::identity::NodeId>) {
        let Some(entry) = self.windows.get_mut(&id) else { return };
        for event in entry.components.focus_changes(node) {
            self.dispatch_to_window(id, event);
        }
    }

    /// Ends the composition in progress in window `id`, as its node losing
    /// the focus would: what was composed so far is committed there, or
    /// cancelled if the node no longer takes text. Without one, nothing.
    /// Returns whether a component handled it.
    ///
    /// For a host whose input method lost the text while the node kept the
    /// focus, as when Windows moves its window into another. The text is
    /// core's to know, so a host cannot say this with an event:
    /// [`crate::Composition::Cancelled`] would drop it, and focus events
    /// would tell components of a move that did not happen.
    pub fn end_composition(&mut self, id: WindowId) -> bool {
        let Some(entry) = self.windows.get_mut(&id) else { return false };
        let mut handled = false;
        for event in entry.components.finish_composition() {
            handled |= self.dispatch_one(id, event);
        }
        handled
    }

    /// Dispatches `event` to the primary window. Returns whether it was
    /// handled.
    pub fn dispatch(&mut self, event: Event) -> bool {
        self.dispatch_to_window(self.primary_window, event)
    }

    /// Dispatches `event` to window `id`. Returns whether it was handled;
    /// returns `false` without effect if `event` names a different window,
    /// or if `id` does not name an open window.
    pub fn dispatch_to_window(&mut self, id: WindowId, event: Event) -> bool {
        // One input can be several events (`Composition`'s contract), each
        // recorded and traced as itself: a recording holds composed text as
        // it holds typing.
        let Some(entry) = self.windows.get_mut(&id) else { return false };
        let mut handled = false;
        for event in entry.components.follow_composition(event) {
            handled |= self.dispatch_one(id, event);
        }
        handled
    }

    /// Dispatches one event, recorded and traced while inspected.
    fn dispatch_one(&mut self, id: WindowId, event: Event) -> bool {
        if !self.inspection.active() {
            return self.dispatch_untraced(id, event);
        }
        let started = self.scheduler_for(id).map_or_else(Default::default, Scheduler::now);
        self.record_input(id, &event);
        let (description, target) = crate::inspect::describe_event(&event);
        let handled = self.dispatch_untraced(id, event);
        self.trace_change(id, started, |pass| crate::inspect::TraceKind::Event {
            event: description,
            handled,
            pass: handled.then_some(pass),
            target,
        });
        self.trace_failures();
        handled
    }

    /// Traces the failures each window's error boundaries contained, and
    /// the errors its renders found, since the last call. Every window's:
    /// one window's event can open another, whose first render has its own.
    pub(crate) fn trace_failures(&mut self) {
        for id in self.window_ids() {
            let Some(entry) = self.windows.get_mut(&id) else { continue };
            for failure in entry.components.take_failures() {
                self.inspection.push(
                    id.get(),
                    0,
                    crate::inspect::TraceKind::Failure {
                        component: failure.component,
                        // A panic's text is free text (U37 fix round 4).
                        message: crate::inspect::REDACTED.to_owned(),
                        attempt: failure.attempt,
                    },
                );
            }
            for error in entry.components.take_render_errors() {
                let message = error.to_string();
                self.inspection.push(
                    id.get(),
                    0,
                    crate::inspect::TraceKind::RenderError { message },
                );
            }
        }
    }

    fn dispatch_untraced(&mut self, id: WindowId, event: Event) -> bool {
        if event_window_id(&event).is_some_and(|event_window| event_window != id) {
            return false;
        }
        if matches!(event, Event::WindowCloseRequested { .. }) {
            // An answer to an earlier request is not one to this.
            self.kept_open.remove(&id);
        }
        // A minimized window's components keep their state and stop their
        // deferrable work (`PLAN.md` Milestone 54).
        if let Event::WindowStateChanged { state, .. } = &event {
            if let Some(entry) = self.windows.get_mut(&id) {
                entry
                    .components
                    .set_backgrounded(*state == crate::window::WindowPresentation::Minimized);
            }
        }

        let Some(entry) = self.windows.get_mut(&id) else {
            return false;
        };
        // A menu item bound to a command invokes it, for whatever the
        // person was working in when they opened the menu.
        if let Event::MenuAction { item, .. } = &event {
            // Disabled while the choice was on its way (L3-F12).
            if entry.window.menu().is_some_and(|menu| menu.refuses(*item)) {
                return false;
            }
            let command = entry
                .window
                .menu()
                .and_then(|menu| menu.find(*item))
                .and_then(crate::menu::MenuItem::bound_command);
            if let Some(command) = command {
                let focused = entry.components.focused();
                return self.invoke_command(id, command, focused);
            }
        }
        let resized = matches!(event, Event::WindowResized { .. });
        apply_window_event(&mut entry.state, &event);
        if resized {
            // Size classes follow the window before the component hears of
            // the resize, so it renders against the new class.
            let size = entry.state.size();
            entry.components.set_environment(
                &crate::environment::keys::SIZE_CLASS,
                crate::environment::SizeClasses::of(size.width, size.height),
            );
            entry.components.set_environment(&crate::environment::keys::WINDOW_WIDTH, size.width);
        }
        let handled = entry.components.deliver_event(event);
        self.apply_queued_window_commands();
        handled
    }

    fn update_size_class(&mut self, id: WindowId) {
        let Some(entry) = self.windows.get_mut(&id) else { return };
        let size = entry.state.size();
        entry.components.set_environment(
            &crate::environment::keys::SIZE_CLASS,
            crate::environment::SizeClasses::of(size.width, size.height),
        );
        entry.components.set_environment(&crate::environment::keys::WINDOW_WIDTH, size.width);
    }

    /// Writes every window's buffered persisted state to the state store
    /// (see [`crate::persistence`]).
    ///
    /// A platform backend calls this before suspending or exiting; an
    /// application may call it whenever it wants a known-saved point.
    ///
    /// # Errors
    ///
    /// The first failed write. Every window is flushed regardless, and
    /// failed writes stay buffered for the next attempt.
    pub fn flush_state(&mut self) -> Result<(), crate::services::ServiceError> {
        let mut first_error = None;
        let mut ids = self.windows.keys().copied().collect::<Vec<_>>();
        ids.sort();
        for id in ids {
            if let Some(entry) = self.windows.get(&id) {
                if let Err(error) = entry.components.flush_state() {
                    first_error.get_or_insert(error);
                }
            }
        }
        self.orphaned_state.retain(|_, cache| {
            let mut cache = cache.borrow_mut();
            if let Err(error) = cache.flush() {
                first_error.get_or_insert(error);
            }
            cache.is_dirty()
        });
        first_error.map_or(Ok(()), Err)
    }

    /// Saves what waits long enough to be saved, on a thread, and answers when
    /// to call this again: a time on the clock `now` was read from, always the
    /// same one, or `None` when nothing waits.
    ///
    /// A backend calls it after everything the application did, and has one
    /// timer that calls it at the time answered last; that is the whole of a
    /// backend's part. A changed value is saved
    /// [`SAVE_DELAY`](crate::persistence::SAVE_DELAY) after it changed,
    /// whatever happens in between, and one the store refuses is tried again
    /// after ever longer pauses that hold up no other (up to 48 s, from when
    /// this is called with the refusal known: up to 1.5 s after it).
    ///
    /// The calling thread waits for no disk, unless no thread can be started.
    /// What suspends or ends the application, and the closing of a window,
    /// calls [`Self::flush_state`] instead, which writes everything at once
    /// and waits for the thread first.
    pub fn save_when_due(&mut self, now: std::time::Duration) -> Option<std::time::Duration> {
        if let Some(writes) = self.take_due_writes(now) {
            Self::save_aside(writes);
        }
        self.next_save(now)
    }

    /// When [`Self::save_when_due`] has something to do next, without doing
    /// it: for a host that makes its saves itself, with
    /// [`Self::flush_state`].
    pub fn next_save(&mut self, now: std::time::Duration) -> Option<std::time::Duration> {
        self.orphaned_state.retain(|_, cache| cache.borrow().is_dirty());
        let caches = self.state_caches();
        caches.iter().filter_map(|cache| cache.borrow_mut().next_save(now)).min()
    }

    /// The writes that a save made now takes along, if one is due.
    pub(crate) fn take_due_writes(
        &mut self,
        now: std::time::Duration,
    ) -> Option<crate::persistence::StateWrites> {
        let caches = self.state_caches();
        crate::persistence::StateWrites::new(
            caches.iter().filter_map(|cache| cache.borrow_mut().take_writes(now)),
        )
    }

    /// Every buffer: the open windows' in a stable order, then what closed
    /// ones left.
    pub(crate) fn state_caches(&self) -> Vec<SharedState> {
        let open = self.window_ids();
        let open =
            open.iter().filter_map(|id| Some(self.windows.get(id)?.components.state_cache()));
        open.chain(self.orphaned_state.values().cloned()).collect()
    }

    fn save_aside(writes: crate::persistence::StateWrites) {
        const WHEN: &str = "saving state";
        // Shared, so that they are still there if no thread takes them.
        let writes = std::sync::Arc::new(crate::lock::Lock::new(Some(writes)));
        let write = {
            let writes = std::sync::Arc::clone(&writes);
            move || {
                let taken = writes.lock().take();
                let Some(taken) = taken else { return };
                let saved = crate::panic::guarded(WHEN, true, || taken.write());
                let saved =
                    saved.unwrap_or_else(|panic| Err(crate::ServiceError::from_error(panic)));
                if let Err(error) = saved {
                    crate::log::error(&format!("{WHEN}: {error}; it is tried again"));
                }
            }
        };
        let thread = std::thread::Builder::new().name("rustnative-state".to_owned());
        if let Err(error) = thread.spawn(write.clone()) {
            crate::log::error(&format!("no thread to save state on: {error}"));
            write();
        }
    }

    /// Whether any window — or a window closed with writes its store
    /// refused — has persisted-state writes not yet flushed: what a
    /// backend's idle flush waits on.
    #[must_use]
    pub fn has_unsaved_state(&self) -> bool {
        self.windows.values().any(|entry| entry.components.has_unsaved_state())
            || self.orphaned_state.values().any(|cache| cache.borrow().is_dirty())
    }

    /// Tells the application it is being suspended, resumed, or terminated.
    ///
    /// [`Event::Lifecycle`] is delivered to every open window's root,
    /// primary first, so a component in any window can do what is specific
    /// to it (on Android each window is an activity of its own). For
    /// [`Lifecycle::Suspending`](crate::lifecycle::Lifecycle::Suspending),
    /// [`Lifecycle::Terminating`](crate::lifecycle::Lifecycle::Terminating), and
    /// [`Lifecycle::LowMemory`](crate::lifecycle::Lifecycle::LowMemory),
    /// persisted state is flushed before the event — so a platform that
    /// does not wait for the components still has what was written before —
    /// and again after it, so what the components write in answer ("save
    /// the draft on exit") is in the store when this returns (L3-F4).
    ///
    /// # Errors
    ///
    /// The first flush's error, else the second's; the event is delivered
    /// either way.
    ///
    /// # Panics
    ///
    /// When a component does, once every window was told and both flushes are
    /// done: the first panic goes on.
    ///
    /// [`Lifecycle::Suspending`]: crate::Lifecycle::Suspending
    /// [`Lifecycle::Terminating`]: crate::Lifecycle::Terminating
    pub fn lifecycle(
        &mut self,
        lifecycle: crate::lifecycle::Lifecycle,
    ) -> Result<(), crate::services::ServiceError> {
        use crate::lifecycle::Lifecycle;
        let flushes = matches!(
            lifecycle,
            Lifecycle::Suspending | Lifecycle::Terminating | Lifecycle::LowMemory
        );
        let mut turns = crate::panic::Turns::new(None);
        if flushes {
            turns.take(|| self.flush_state());
        }
        let mut ids = self.window_ids();
        ids.sort_by_key(|id| *id != self.primary_window);
        for id in ids {
            turns.take(|| {
                self.dispatch_to_window(id, Event::Lifecycle(lifecycle));
                Ok(())
            });
        }
        if flushes {
            turns.take(|| self.flush_state());
        }
        turns.end("a change of lifecycle")
    }

    /// Tells window `id` it was backgrounded, foregrounded, discarded, or
    /// restored while the process runs (an Android activity, an iPad
    /// scene). [`Event::WindowLifecycle`] is delivered to its root — only
    /// that window's; the others are not told. When the window may not be
    /// seen again ([`crate::WindowLifecycle::flushes`]) its persisted state
    /// is flushed before the event and again after it, as
    /// [`Self::lifecycle`] does.
    ///
    /// # Errors
    ///
    /// The first flush's error, else the second's; the event is delivered
    /// either way.
    ///
    /// # Panics
    ///
    /// When a component does, once both flushes are done: its panic goes on.
    pub fn window_lifecycle(
        &mut self,
        id: WindowId,
        phase: crate::lifecycle::WindowLifecycle,
    ) -> Result<(), crate::services::ServiceError> {
        let flush = |application: &Self| match application.windows.get(&id) {
            Some(entry) if phase.flushes() => entry.components.flush_state(),
            _ => Ok(()),
        };
        let mut turns = crate::panic::Turns::new(None);
        turns.take(|| flush(self));
        turns.take(|| {
            self.dispatch_to_window(id, Event::WindowLifecycle(phase));
            Ok(())
        });
        turns.take(|| flush(self));
        turns.end("a window's change of lifecycle")
    }

    /// Asks the application to open `url`, delivering [`Event::DeepLink`]
    /// to the primary window's root component. Returns whether it was
    /// handled.
    pub fn open_url(&mut self, url: impl Into<String>) -> bool {
        self.dispatch(Event::DeepLink { url: url.into() })
    }

    /// Returns the primary window's current rendered tree.
    ///
    /// # Panics
    ///
    /// Never through this API: there always is a primary window. It cannot
    /// be closed, and [`Self::take`] leaves an empty one.
    #[must_use]
    #[allow(
        clippy::expect_used,
        reason = "`build` inserts the primary window and `close_window` refuses to remove it"
    )]
    pub fn view(&self) -> Node {
        self.view_for(self.primary_window).expect("primary window must exist")
    }

    /// Returns window `id`'s current rendered tree, or `None` if it is not
    /// open.
    #[must_use]
    pub fn view_for(&self, id: WindowId) -> Option<Node> {
        let view = self.windows.get(&id).map(|entry| entry.components.view())?;
        crate::crash::record_view(&view);
        Some(view)
    }

    /// Re-renders the primary window's tree explicitly (outside of an event
    /// or task-completion transaction).
    ///
    /// # Errors
    ///
    /// See [`ComponentTree::render`].
    pub fn render(&mut self) -> Result<(), RenderError> {
        self.render_window(self.primary_window)
    }

    /// Re-renders window `id`'s tree explicitly.
    ///
    /// # Errors
    ///
    /// See [`ComponentTree::render`]. Returns `Ok(())` if `id` does not
    /// name an open window (there is nothing to render, which is not
    /// itself an error).
    pub fn render_window(&mut self, id: WindowId) -> Result<(), RenderError> {
        let result = match self.windows.get_mut(&id) {
            Some(entry) => entry.components.render(),
            None => Ok(()),
        };
        // Explicit renders have the same deferred-command guarantee as an
        // event or task transaction. Without this, a request made during a
        // first/manual render would wait for an unrelated later event.
        self.apply_queued_window_commands();
        result
    }

    /// Returns the primary window's component tree.
    #[must_use]
    pub fn components(&self) -> &ComponentTree {
        &self.windows[&self.primary_window].components
    }

    /// Returns window `id`'s component tree, or `None` if it is not open.
    #[must_use]
    pub fn components_for(&self, id: WindowId) -> Option<&ComponentTree> {
        self.windows.get(&id).map(|entry| &entry.components)
    }

    /// Rebuilds the application's services with `change` — what later
    /// windows are opened with.
    pub(crate) fn replace_services(&mut self, change: impl FnOnce(Services) -> Services) {
        self.services = Kept::new("the services", change(self.services.clone()));
    }

    pub(crate) fn components_mut(&mut self, id: WindowId) -> Option<&mut ComponentTree> {
        self.windows.get_mut(&id).map(|entry| &mut entry.components)
    }

    /// Pumps completed background-task results for every open window.
    /// Returns whether any window's tree changed as a result.
    pub fn pump_tasks(&mut self) -> bool {
        let mut changed = false;
        for id in self.window_ids() {
            changed |= self.pump_tasks_for(id);
        }
        changed
    }

    /// Pumps completions for one native window without causing unrelated
    /// windows to rerender.
    pub fn pump_tasks_for(&mut self, id: WindowId) -> bool {
        let started = self.scheduler_for(id).map_or_else(Default::default, Scheduler::now);
        let Some(entry) = self.windows.get_mut(&id) else {
            return false;
        };
        let changed = entry.components.pump_tasks();
        self.apply_queued_window_commands();
        if changed && self.inspection.active() {
            self.trace_change(id, started, |pass| crate::inspect::TraceKind::Tasks { pass });
            self.trace_failures();
        }
        changed
    }

    /// Drains window `id`'s pending [`crate::InputRequest`]s (pointer
    /// capture and drag feedback), or returns nothing if it is not open.
    pub fn take_input_requests(&mut self, id: WindowId) -> Vec<crate::InputRequest> {
        self.windows
            .get_mut(&id)
            .map(|entry| entry.components.take_input_requests())
            .unwrap_or_default()
    }

    /// Drains window `id`'s pending [`crate::AnimationRequest`]s, or
    /// returns nothing if it is not open.
    pub fn take_animation_requests(&mut self, id: WindowId) -> Vec<crate::AnimationRequest> {
        self.windows
            .get_mut(&id)
            .map(|entry| entry.components.take_animation_requests())
            .unwrap_or_default()
    }

    /// Whether the person has asked their system for reduced motion.
    #[must_use]
    pub fn motion_preference(&self) -> crate::MotionPreference {
        self.environment.get(&crate::environment::keys::REDUCED_MOTION)
    }

    /// Records the platform's reduced-motion setting, for this application
    /// and every window it owns. A backend calls this at startup and
    /// whenever the system setting changes.
    ///
    /// This is [`crate::environment::keys::REDUCED_MOTION`] and nothing
    /// else: components read it there (or through
    /// [`crate::ComponentContext::motion_preference`]) and the
    /// `motion-reduce:` style variant resolves against it. A backend gives
    /// its own [`crate::Timeline`]s the same value.
    pub fn set_motion_preference(&mut self, motion: crate::MotionPreference) {
        self.set_environment(&crate::environment::keys::REDUCED_MOTION, motion);
    }

    /// Returns the primary window's scheduler.
    #[must_use]
    pub fn scheduler(&self) -> &Scheduler {
        self.components().scheduler()
    }

    /// The proof that the caller is on this application's UI thread — the
    /// thread it was built on — for APIs that take a `&UiThread` (a
    /// backend's native handles). The application is `!Send`, so whoever
    /// can borrow it is on that thread.
    #[must_use]
    pub fn ui_thread(&self) -> &crate::UiThread {
        &self.ui_thread
    }

    /// Reports that the resume window `id`'s host queued is running now
    /// ([`Scheduler::resume_fired`]); a host calls it as that pump starts.
    pub fn resume_fired_for(&self, id: WindowId) {
        if let Some(scheduler) = self.scheduler_for(id) {
            scheduler.resume_fired();
        }
    }

    /// Asks window `id`'s host for a pump while it has deferrable work
    /// ([`Scheduler::request_resume`]): through the window's one resume, so
    /// deferred work never queues a second continuation beside it (R2).
    pub fn request_deferred_pump_for(&self, id: WindowId) {
        if let Some(scheduler) = self.scheduler_for(id).filter(|_| self.has_deferred_work(id)) {
            scheduler.request_resume();
        }
    }

    /// Returns window `id`'s scheduler, or `None` if it is not open.
    #[must_use]
    pub fn scheduler_for(&self, id: WindowId) -> Option<&Scheduler> {
        self.windows.get(&id).map(|entry| entry.components.scheduler())
    }

    /// Opens a new secondary window running `component`, returning its
    /// assigned id. `modal_parent`, if set, names the window this one is
    /// logically modal to (see [`WindowState::modal_parent`]).
    pub fn open_window<C: Component>(
        &mut self,
        component: C,
        window: Window,
        modal_parent: Option<WindowId>,
    ) -> WindowId {
        let id = self.add_window(RootTree::new(component), window, modal_parent);
        // The new root has already rendered and may itself have queued
        // follow-up requests. Apply them now so initial rendering is a
        // complete lifecycle transaction, including nested requests.
        self.apply_queued_window_commands();
        id
    }

    /// [`Self::open_window`] without what the new window asked for in its
    /// first render, which waits for [`Self::apply_queued_window_commands`].
    fn add_window(
        &mut self,
        root: RootTree,
        window: Window,
        modal_parent: Option<WindowId>,
    ) -> WindowId {
        let id = self.allocate_window_id();
        // A window persists under its own key, and only while no other open
        // window has the same one (see `Window::with_state_key`); otherwise
        // the first value one of its components uses is reported.
        let key = match window.state_key() {
            None => Err("it has no state key (`Window::with_state_key`)"),
            Some(key) if !crate::window::usable_state_key(key) => {
                Err("its state key is not usable")
            }
            Some(key)
                if self.windows.values().any(|entry| entry.state_root.as_deref() == Some(key)) =>
            {
                Err("another open window has its state key")
            }
            Some(key) => Ok(key.to_owned()),
        };
        let (state_root, state) = match key {
            Ok(key) => {
                let state = self.orphaned_state.remove(&key).map_or_else(
                    || {
                        let store = self.services.state_store().cloned();
                        SharedState::new(crate::persistence::StateCache::new(store).into())
                    },
                    |orphan| {
                        orphan.borrow_mut().reopen();
                        orphan
                    },
                );
                (Some(key), state)
            }
            Err(why) => {
                let state = Self::unpersisted(&self.services, &window, why);
                (None, SharedState::new(state.into()))
            }
        };
        self.windows.insert(
            id,
            WindowEntry {
                state: WindowState::new(window.size()).with_modal_parent(modal_parent),
                components: root.make(
                    self.services.clone(),
                    self.theme.clone(),
                    Self::scheduler_for_new_window(self.schedulers.as_ref(), id),
                    state_root.clone().unwrap_or_default(),
                    state,
                ),
                window,
                state_root,
            },
        );
        if let Some(entry) = self.windows.get_mut(&id) {
            entry.components.inherit_environment(&self.environment);
        }
        self.update_size_class(id);
        id
    }

    /// Whether window `id`, whose [`Event::WindowCloseRequested`] was just
    /// dispatched, closes now: `false` when a component kept it open
    /// ([`crate::WindowRequests::keep_open`]). A window other than the
    /// primary has then left the application's set, as by
    /// [`Self::close_window`]; the primary window closing is the end of the
    /// application, which the backend carries out.
    ///
    /// Every backend decides by this, right after the dispatch, whatever
    /// asked for the close (L6-F38).
    #[must_use = "a window kept open must not be destroyed"]
    pub fn close_answered(&mut self, id: WindowId) -> bool {
        if self.kept_open.remove(&id) {
            return false;
        }
        self.close_window(id);
        true
    }

    /// Closes window `id` and any window modal to it (transitively).
    /// Returns whether anything was closed; the primary window can never be
    /// closed this way and always returns `false`.
    pub fn close_window(&mut self, id: WindowId) -> bool {
        if id == self.primary_window {
            return false;
        }
        if !self.windows.contains_key(&id) {
            return false;
        }

        // A modal child cannot remain alive after its parent disappears:
        // its native backend would otherwise retain a dangling modal
        // relationship and the application would report an impossible
        // window topology.
        let mut pending = vec![id];
        let mut closing = HashSet::new();
        while let Some(current) = pending.pop() {
            if !closing.insert(current) {
                continue;
            }
            pending.extend(self.windows.iter().filter_map(|(child, entry)| {
                (entry.state.modal_parent() == Some(current)).then_some(*child)
            }));
        }
        // A closing window's persisted writes are flushed once its tree is
        // gone, so what a component writes as it is dropped is among them;
        // any its store refuses are kept and retried by the next flush, so
        // closing a window never loses what it saved.
        let mut closing = closing.into_iter().collect::<Vec<_>>();
        closing.sort();
        let mut failures = Vec::new();
        for window in closing {
            if let Some(entry) = self.windows.remove(&window) {
                let cache = entry.components.state_cache();
                let key = entry.state_root.clone();
                // A panic of the closing one goes on once the others are
                // closed too and what they saved is kept.
                if let Err(payload) = crate::panic::catch(false, || drop(entry)) {
                    failures.push(payload);
                }
                let flushed = cache.borrow_mut().flush();
                if let Err(error) = flushed {
                    crate::log::error(&format!("a closing window's state was not saved: {error}"));
                }
                // Without a key it has no store, so nothing waits.
                let waits = cache.borrow().is_dirty();
                if let Some(key) = key.filter(|_| waits) {
                    self.orphaned_state.insert(key, cache);
                }
            }
        }
        crate::panic::conclude("a window", failures);
        true
    }

    /// Returns every open window's id, in a stable (sorted) order.
    #[must_use]
    pub fn window_ids(&self) -> Vec<WindowId> {
        let mut ids = self.windows.keys().copied().collect::<Vec<_>>();
        ids.sort();
        ids
    }

    /// Returns window `id`'s live state, or `None` if it is not open.
    #[must_use]
    pub fn window_state(&self, id: WindowId) -> Option<&WindowState> {
        self.windows.get(&id).map(|entry| &entry.state)
    }

    /// Whether a window modal to `id` is open ([`WindowState::modal_parent`]):
    /// until it closes a person reaches nothing in `id`. What a backend asks
    /// before a key that a component has answered goes on to do what it does,
    /// as the answer may have been to open a dialog; and again once the key has
    /// moved the focus, which the component answers too.
    #[must_use]
    pub fn has_dialog(&self, id: WindowId) -> bool {
        self.windows.values().any(|entry| entry.state.modal_parent() == Some(id))
    }

    /// Returns mutable access to window `id`'s live state, or `None` if it
    /// is not open.
    pub fn window_state_mut(&mut self, id: WindowId) -> Option<&mut WindowState> {
        self.windows.get_mut(&id).map(|entry| &mut entry.state)
    }

    /// Sets what happens when a component panics inside a platform
    /// callback.
    ///
    /// Defaults to [`PanicPolicy::Terminate`]; see [`crate::panic`] for what
    /// each policy trades away and why this is the host's decision rather
    /// than the framework's.
    pub const fn set_panic_policy(&mut self, policy: PanicPolicy) {
        self.panic_policy = policy;
    }

    /// The configured component-panic policy.
    #[must_use]
    pub const fn panic_policy(&self) -> PanicPolicy {
        self.panic_policy
    }

    /// Applies the configured [`PanicPolicy`] to a caught component panic
    /// and reports what the platform backend should do.
    ///
    /// The backend calls this rather than reading the policy directly,
    /// because resolving `CloseWindow` needs to know whether any other
    /// window is open — application state the backend does not own.
    #[must_use]
    pub fn handle_component_panic(&self, report: &PanicReport) -> PanicAction {
        let other_windows_remain = self.windows.keys().any(|id| *id != report.window);
        self.panic_policy.resolve(report, other_windows_remain)
    }

    /// Delivers a slice of window `id`'s deferrable messages (see
    /// [`ComponentTree::pump_deferred`]). Returns whether anything changed.
    pub fn pump_deferred_for(&mut self, id: WindowId) -> bool {
        let Some(entry) = self.windows.get_mut(&id) else { return false };
        let changed = entry.components.pump_deferred();
        self.apply_queued_window_commands();
        changed
    }

    /// [`Self::pump_deferred_for`] every window.
    pub fn pump_deferred(&mut self) -> bool {
        let ids = self.window_ids();
        ids.into_iter().fold(false, |changed, id| self.pump_deferred_for(id) | changed)
    }

    /// Whether window `id` has a task ready for its next
    /// [`Self::pump_tasks_for`] ([`crate::ComponentTree::has_ready_tasks`]).
    #[must_use]
    pub fn has_ready_tasks_for(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|entry| entry.components.has_ready_tasks())
    }

    /// Whether any window has a task ready for its next pump.
    #[must_use]
    pub fn has_ready_tasks(&self) -> bool {
        self.windows.values().any(|entry| entry.components.has_ready_tasks())
    }

    /// Whether window `id` has deferrable messages waiting.
    #[must_use]
    pub fn has_deferred_work(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|entry| entry.components.has_deferred_work())
    }

    /// The failures window `id`'s error boundaries contained since the last
    /// call (see [`crate::component::boundary`]).
    pub fn take_failures(&mut self, id: WindowId) -> Vec<crate::Failure> {
        self.windows.get_mut(&id).map(|entry| entry.components.take_failures()).unwrap_or_default()
    }

    /// Returns the application-wide services.
    #[must_use]
    pub fn services(&self) -> &Services {
        &self.services
    }

    /// The nodes of window `id` whose laid-out size a component reads.
    #[must_use]
    pub fn watched_nodes(&self, id: WindowId) -> Vec<crate::identity::NodeId> {
        self.windows.get(&id).map(|entry| entry.components.watched_nodes()).unwrap_or_default()
    }

    /// Reports laid-out sizes of watched nodes in window `id` (see
    /// [`ComponentTree::report_sizes`]). Returns whether anything
    /// re-rendered.
    pub fn report_sizes(
        &mut self,
        id: WindowId,
        sizes: impl IntoIterator<Item = (crate::identity::NodeId, crate::layout::Size)>,
    ) -> bool {
        let Some(entry) = self.windows.get_mut(&id) else { return false };
        let changed = entry.components.report_sizes(sizes);
        self.apply_queued_window_commands();
        changed
    }

    /// Invokes command `command` in window `id`, routed from `focused`.
    pub fn invoke_command(
        &mut self,
        id: WindowId,
        command: crate::command::CommandId,
        focused: Option<crate::identity::NodeId>,
    ) -> bool {
        let Some(entry) = self.windows.get_mut(&id) else { return false };
        let invoked = entry.components.invoke_command(command, focused);
        self.apply_queued_window_commands();
        invoked
    }

    /// Reports the host's back gesture progressing toward the back command
    /// ([`crate::command::standard::BACK`]) in window `id`, delivering
    /// [`Event::BackProgress`] to the component that declared it enabled.
    /// Returns whether one did — when none does, the host handles back
    /// itself and no progress is reported. A completed gesture is
    /// [`Self::invoke_command`] with `BACK`.
    pub fn back_progress(
        &mut self,
        id: WindowId,
        phase: crate::event::BackPhase,
        focused: Option<crate::identity::NodeId>,
    ) -> bool {
        let Some(entry) = self.windows.get_mut(&id) else { return false };
        let delivered = entry.components.deliver_to_command(
            crate::command::standard::BACK,
            focused,
            &Event::BackProgress { window: id, phase },
        );
        self.apply_queued_window_commands();
        delivered
    }

    /// Whether window `id` has a component that handles the back command
    /// right now — what a host asks before claiming its back gesture, so
    /// that with nothing to go back to, the host's own back (leaving the
    /// application, with its own animation) happens instead.
    #[must_use]
    pub fn handles_back(&self, id: WindowId, focused: Option<crate::identity::NodeId>) -> bool {
        self.command_state(id, crate::command::standard::BACK, focused)
            .is_some_and(|command| command.is_enabled())
    }

    /// Offers a key press to window `id`'s command shortcuts before it is
    /// delivered as an ordinary key event. Returns whether a command took
    /// it — in which case the backend must not deliver it further. One whose
    /// controls, in the window and its menu, are all disabled or hidden takes
    /// none (see [`crate::command`]).
    pub fn handle_shortcut(
        &mut self,
        id: WindowId,
        key: crate::event::KeyCode,
        modifiers: crate::event::KeyModifiers,
        focused: Option<crate::identity::NodeId>,
    ) -> bool {
        self.press_shortcut(id, key, modifiers, focused, false)
    }

    /// [`Self::handle_shortcut`] for a press that the host repeats, as the
    /// key is held down ([`crate::ComponentTree::repeat_shortcut`]). A host
    /// that does not tell them apart lets the Enter that opened a dialog
    /// confirm it too.
    pub fn repeat_shortcut(
        &mut self,
        id: WindowId,
        key: crate::event::KeyCode,
        modifiers: crate::event::KeyModifiers,
        focused: Option<crate::identity::NodeId>,
    ) -> bool {
        self.press_shortcut(id, key, modifiers, focused, true)
    }

    fn press_shortcut(
        &mut self,
        id: WindowId,
        key: crate::event::KeyCode,
        modifiers: crate::event::KeyModifiers,
        focused: Option<crate::identity::NodeId>,
        repeated: bool,
    ) -> bool {
        let covered = self.has_dialog(id);
        let Some(entry) = self.windows.get_mut(&id) else { return false };
        let window = crate::component::KeyWindow { menu: entry.window.menu(), covered, repeated };
        let handled = entry.components.handle_shortcut_in(key, modifiers, focused, window);
        self.apply_queued_window_commands();
        handled
    }

    /// Command `command` as window `id`'s focus chain from `focused` sees
    /// it — what a menu item bound to it shows.
    #[must_use]
    pub fn command_state(
        &self,
        id: WindowId,
        command: crate::command::CommandId,
        focused: Option<crate::identity::NodeId>,
    ) -> Option<crate::command::Command> {
        let entry = self.windows.get(&id)?;
        let chain = entry.components.focus_chain(focused);
        entry.components.commands().state(command, &chain).cloned()
    }

    /// Sets `key` in every window's root environment (and in the
    /// environment windows opened later start with). Only components that
    /// read the key re-render. This is how a backend reports a host
    /// setting: the colour scheme, the text scale, reduced motion.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "an environment value is owned by the environment; callers hand it over"
    )]
    pub fn set_environment<T: crate::environment::EnvValue>(
        &mut self,
        key: &crate::environment::EnvKey<T>,
        value: T,
    ) {
        let _ = self.environment.set(key, value.clone(), 0);
        let mut failures = Vec::new();
        for entry in self.windows.values_mut() {
            let set = || entry.components.set_environment(key, value.clone());
            failures.extend(crate::panic::catch(false, set).err());
        }
        let apply = || self.apply_queued_window_commands();
        failures.extend(crate::panic::catch(false, apply).err());
        crate::panic::conclude("a change of the environment", failures);
    }

    /// Sets `key` in one window's root environment only — for a trait that
    /// belongs to a window rather than the application (its size classes,
    /// whether it is snapped). Returns whether the window exists.
    pub fn set_window_environment<T: crate::environment::EnvValue>(
        &mut self,
        id: WindowId,
        key: &crate::environment::EnvKey<T>,
        value: T,
    ) -> bool {
        let Some(entry) = self.windows.get_mut(&id) else { return false };
        entry.components.set_environment(key, value);
        self.apply_queued_window_commands();
        true
    }

    /// Sets the locale, and the layout direction its script is written in.
    pub fn set_locale(&mut self, locale: crate::environment::Locale) {
        let direction = locale.direction();
        let set = || self.set_environment(&crate::environment::keys::LOCALE, locale);
        let failed = crate::panic::catch(false, set).err();
        let set = || self.set_environment(&crate::environment::keys::LAYOUT_DIRECTION, direction);
        let failures = failed.into_iter().chain(crate::panic::catch(false, set).err());
        crate::panic::conclude("a change of the locale", failures);
    }

    /// The value of `key` in window `id`'s root environment.
    #[must_use]
    pub fn environment_for<T: crate::environment::EnvValue>(
        &self,
        id: WindowId,
        key: &crate::environment::EnvKey<T>,
    ) -> T {
        self.windows
            .get(&id)
            .map_or_else(|| key.default_value(), |entry| entry.components.environment(key))
    }

    /// Window `id`'s layout direction — what a backend lays its root out
    /// in.
    #[must_use]
    pub fn layout_direction(&self, id: WindowId) -> crate::layout::LayoutDirection {
        self.environment_for(id, &crate::environment::keys::LAYOUT_DIRECTION)
    }

    /// Replaces the theme for every window and re-renders them all. See
    /// [`ComponentTree::set_theme`]: a backend applies the result to its
    /// existing native objects, creating none.
    pub fn set_theme(&mut self, theme: Theme) {
        // A theme with host-following tokens takes the host's current
        // colors (`docs/tokens.md`).
        let theme = match &self.host_palette {
            Some(palette) if !theme.host_roles().is_empty() => theme.with_host_palette(palette),
            _ => theme,
        };
        self.theme = theme;
        let mut failures = Vec::new();
        for entry in self.windows.values_mut() {
            let theme = self.theme.clone();
            // A render error is kept in that window's tree as
            // `last_render_error` and surfaced by the host.
            let set = || drop(entry.components.set_theme(theme));
            failures.extend(crate::panic::catch(false, set).err());
        }
        let apply = || self.apply_queued_window_commands();
        failures.extend(crate::panic::catch(false, apply).err());
        crate::panic::conclude("a change of the theme", failures);
    }

    /// Records the host's colors, and re-themes every window whose theme
    /// has tokens following them — what a backend calls at start and when
    /// the person changes their colors.
    pub fn set_host_palette(&mut self, palette: crate::style::HostPalette) {
        if self.host_palette == Some(palette) {
            return;
        }
        self.host_palette = Some(palette);
        if !self.theme.host_roles().is_empty() {
            let theme = self.theme.clone();
            self.set_theme(theme);
        }
    }

    /// Returns the application-wide theme.
    #[must_use]
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Returns the primary window's definition.
    #[must_use]
    pub fn window(&self) -> &Window {
        &self.windows[&self.primary_window].window
    }

    /// Returns window `id`'s definition, or `None` if it is not open.
    #[must_use]
    pub fn window_for(&self, id: WindowId) -> Option<&Window> {
        self.windows.get(&id).map(|entry| &entry.window)
    }

    fn allocate_window_id(&mut self) -> WindowId {
        WindowId::next(&mut self.next_window_id)
    }

    /// Applies the window-open/close requests components queued through
    /// `ComponentContext::windows()`: what every transaction ends with, so
    /// a component never changes the windows while it is itself mid-render.
    /// A window opened here may ask for more in its first render; those are
    /// applied too, up to [`WINDOWS_AT_ONCE`] in all.
    fn apply_queued_window_commands(&mut self) {
        let mut opened = 0;
        loop {
            let mut commands = Vec::new();
            for id in self.window_ids() {
                if let Some(entry) = self.windows.get_mut(&id) {
                    let queued = entry.components.take_window_commands();
                    commands.extend(queued.into_iter().map(|command| (id, command)));
                }
            }
            if commands.is_empty() {
                break;
            }
            for (from, command) in commands {
                match command {
                    WindowCommand::Open { root, window, modal_parent }
                        if opened < WINDOWS_AT_ONCE =>
                    {
                        opened += 1;
                        self.add_window(root, window, modal_parent);
                    }
                    WindowCommand::Open { .. } => {
                        if let Some(entry) = self.windows.get_mut(&from) {
                            entry
                                .components
                                .refuse(RenderError::TooManyWindows { limit: WINDOWS_AT_ONCE });
                        }
                    }
                    WindowCommand::Close(id) => {
                        self.close_window(id);
                    }
                    WindowCommand::KeepOpen(id) => {
                        self.kept_open.insert(id);
                    }
                    WindowCommand::Quit => self.inspection.quit = true,
                }
            }
        }
    }
}
