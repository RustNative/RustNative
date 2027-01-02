//! Every window of one run, and the work each one does.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustnative_core::{
    Application, Clock as _, Event, HostWake, Lifecycle, MenuBar, MotionPreference, NodeId,
    Resumed, Scalar, Size, SystemClock, Theme, WindowId, WindowPresentation, WindowState, keys,
};

use super::animation::AnimationState;
use super::{Flow, HostRef, InputState, Renderer, Toolkit, Work, best_effort, post, quit_later};
use crate::run_loop::{self, Timer};
use crate::{Error, NativeContext};

/// What a window is to be when it opens.
#[derive(Debug, Clone)]
pub struct WindowSpec {
    /// Its title.
    pub title: String,
    /// The size of its content.
    pub size: Size,
    /// The window it is modal to.
    pub modal_parent: Option<WindowId>,
    /// Its menu bar.
    pub menu: Option<MenuBar>,
}

/// One top-level window's state.
pub struct WindowRuntime<T: Toolkit> {
    /// Which window it is.
    pub id: WindowId,
    /// The toolkit's window; `None` for a root embedded in a host's view.
    pub window: Option<T::Window>,
    /// What the root node is placed in.
    pub root: T::Container,
    /// Its views.
    pub renderer: Renderer<T>,
    /// The content size the tree is laid out at.
    pub size: Size,
    /// How the application was last told the window is presented.
    presentation: WindowPresentation,
    /// The window this one is modal to.
    pub modal_parent: Option<WindowId>,
    /// Whether a wake is already on its way to the loop.
    wake_pending: Arc<AtomicBool>,
    /// Its keyboard, pointers, and input method.
    pub input: InputState,
    /// What animates in it.
    pub animation: AnimationState<T>,
    /// The inspector's overlay, while it is shown.
    pub overlay: Option<T::Overlay>,
}

impl<T: Toolkit> std::fmt::Debug for WindowRuntime<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowRuntime")
            .field("id", &self.id)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Every window of one run.
pub struct Registry<T: Toolkit> {
    application: HostRef<Application>,
    pub(super) toolkit: Rc<T>,
    /// The open windows. One that closed has left the map.
    pub windows: HashMap<WindowId, WindowRuntime<T>>,
    /// Whether the primary window closed, which ends the run. The application
    /// still lists it, so it is not opened again.
    primary_gone: bool,
    /// The host's container that the primary window's tree goes into.
    embedded: Option<T::Container>,
    pub(super) motion: MotionPreference,
    /// The theme that stands for the system's own look.
    baseline: Theme,
    /// The system's settings as they were last read.
    traits: Option<super::HostTraits>,
    /// Who heard each key that is down pressed last.
    pub(super) keys_down: HashMap<u32, super::input::Down>,
    /// Whether visible-range changes are being reported.
    reporting_ranges: bool,
    saves: Timer,
}

impl<T: Toolkit> std::fmt::Debug for Registry<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry").field("windows", &self.windows).finish_non_exhaustive()
    }
}

impl<T: Toolkit> Registry<T> {
    pub(super) fn new(
        application: HostRef<Application>,
        toolkit: Rc<T>,
        embedded: Option<T::Container>,
    ) -> Self {
        Self {
            application,
            toolkit,
            windows: HashMap::new(),
            primary_gone: false,
            embedded,
            motion: MotionPreference::Full,
            baseline: Theme::default(),
            traits: None,
            keys_down: HashMap::new(),
            reporting_ranges: false,
            saves: Timer::default(),
        }
    }

    /// The toolkit of this run.
    #[must_use]
    pub fn toolkit(&self) -> &Rc<T> {
        &self.toolkit
    }

    /// Runs `f` against the application, which it does not reach another way.
    pub fn with_application<R>(&self, f: impl FnOnce(&mut Application) -> R) -> R {
        // SAFETY: the run holds the borrow `application` was made from for as
        // long as this registry exists (`Backend::attach`'s contract); one
        // piece of work runs at a time, and `f` never reaches the registry.
        unsafe { self.application.with(f) }
    }

    /// Runs one piece of work.
    pub(super) fn handle(&mut self, work: Work<T>) -> Result<Flow, Error> {
        match work {
            Work::Event(window, event) => self.reported(window, event)?,
            Work::Pump(window) => self.pump(window)?,
            Work::Resume(window) => {
                self.with_application(|application| application.resume_fired_for(window));
                self.pump(window)?;
            }
            Work::Resized(window, size) => self.resized(window, size)?,
            Work::PresentationChanged(window) => self.presentation_changed(window)?,
            Work::CloseRequested(window) => self.close_requested(window)?,
            Work::Destroyed(window) => {
                // Usually this run's own `destroy`, whose window has left the
                // map already.
                if self.windows.contains_key(&window) {
                    self.with_application(|application| application.close_window(window));
                    self.destroy(window);
                    self.sync()?;
                }
            }
            Work::Lifecycle(lifecycle) => self.lifecycle_changed(lifecycle)?,
            Work::HostTraitsChanged => self.refresh_host_traits()?,
            Work::Key { window, key, modifiers, stroke } => {
                self.key(window, key, modifiers, stroke)?;
            }
            Work::Composition { window, target, composition } => {
                self.composition(window, target, composition)?;
            }
            Work::Deletion { window, target, characters } => {
                self.deletion(window, target, characters)?;
            }
            Work::FocusChanged(window) => self.focus_changed(window)?,
            Work::LongPress(window) => self.long_press(window)?,
            Work::Announce(window) => {
                if let Some(runtime) = self.windows.get_mut(&window) {
                    let Renderer { accessibility, objects, .. } = &mut runtime.renderer;
                    accessibility.announce(&*self.toolkit, objects, window);
                }
            }
            Work::Frame(window) => self.animation_frame(window)?,
            Work::Scrolled(window) => {
                if let Some(runtime) = self.windows.get_mut(&window) {
                    runtime.renderer.update_visible_ranges();
                }
                self.follow_overlay(window);
                self.report_ranges(window)?;
            }
            Work::ClosePanicked(window) => {
                let refused = self.with_application(|application| {
                    // A window already gone is closed.
                    let open = application.window_ids().contains(&window);
                    open && !application.close_window(window)
                });
                if refused {
                    return Err(Error::ComponentPanicked {
                        message: "the window whose callback panicked could not be closed"
                            .to_owned(),
                    });
                }
                self.sync()?;
            }
            // What follows every piece of work saves.
            Work::Save => {}
            Work::Own(work) => T::handle(self, work)?,
            Work::Call(call) => call(self),
        }
        Ok(self.flow())
    }

    /// What the run does after a piece of work: every path that lets the
    /// application run ends here, so a request to quit is taken whatever
    /// asked for it.
    pub(super) fn flow(&self) -> Flow {
        if self.primary_gone || self.windows.is_empty() {
            return Flow::Finished;
        }
        if self.with_application(Application::take_quit_request) {
            quit_later::<T>();
        }
        let now = SystemClock.now();
        match self.with_application(|application| application.save_when_due(now)) {
            // Rounded up: one that fires early finds nothing due.
            Some(next) => self.saves.set(
                self.toolkit.main(),
                next.saturating_sub(now) + Duration::from_millis(1),
                || post::<T>(Work::Save),
            ),
            None => self.saves.stop(),
        }
        Flow::Continue
    }

    /// Writes the application's state now. `doing` says when, for a failure.
    pub fn flush(&self, doing: &str) {
        best_effort(
            self.with_application(Application::flush_state),
            doing,
            "the last changes may be lost if the process is ended",
        );
    }

    /// Reads the system's settings, feeds them into the environment, and
    /// realizes what that changed in every window.
    ///
    /// # Errors
    ///
    /// A window could not be rendered.
    pub fn refresh_host_traits(&mut self) -> Result<(), Error> {
        let traits = self.toolkit.host_traits();
        // One change is told of in several ways.
        if self.traits.as_ref() == Some(&traits) {
            return Ok(());
        }
        self.baseline = Theme::default().with_host_palette(&traits.palette);
        self.with_application(|application| traits.apply(application));
        self.set_motion_preference(traits.motion);
        self.traits = Some(traits);
        let windows: Vec<WindowId> = self.windows.keys().copied().collect();
        for window in windows {
            // The system's fonts and colours decide how controls look and how
            // large they are, so every node is styled and measured again.
            if let Some(runtime) = self.windows.get_mut(&window) {
                runtime.renderer.set_baseline(self.baseline.clone());
            }
            self.render(window)?;
        }
        Ok(())
    }

    /// Tells the whole application that its process's life changed, and
    /// realizes what its trees changed.
    fn lifecycle_changed(&mut self, lifecycle: Lifecycle) -> Result<(), Error> {
        best_effort(
            self.with_application(|application| application.lifecycle(lifecycle)),
            "flushing state",
            "the last changes may be lost if the process is ended",
        );
        let windows: Vec<WindowId> = self.windows.keys().copied().collect();
        for window in windows {
            self.render(window)?;
            self.after_change(window)?;
        }
        Ok(())
    }

    /// Delivers `event` to `window`'s components and realizes the result.
    ///
    /// # Errors
    ///
    /// The result could not be realized.
    pub fn dispatch(&mut self, window: WindowId, event: Event) -> Result<(), Error> {
        let handled =
            self.with_application(|application| application.dispatch_to_window(window, event));
        if handled {
            self.render(window)?;
        }
        self.after_change(window)
    }

    /// Whether a window that is modal to `window` is open: until it closes, a
    /// person reaches nothing in this one.
    pub(super) fn is_covered(&self, window: WindowId) -> bool {
        self.with_application(|application| application.has_dialog(window))
    }

    /// Delivers what a control reports. By then the toolkit has changed the
    /// control, and one that is read only shows again what the component says.
    /// So does one under a dialog, where assistive technology still gets to.
    pub(super) fn reported(&mut self, window: WindowId, event: Event) -> Result<(), Error> {
        let used = matches!(
            event,
            Event::Click { .. }
                | Event::Toggled { .. }
                | Event::ValueChanged { .. }
                | Event::SelectionChanged { .. }
                | Event::TabSelected { .. }
                | Event::DateChanged { .. }
                | Event::AccessibilityAction { .. }
        );
        if used && self.is_covered(window) {
            if let (Some(node), Some(runtime)) = (event.target(), self.windows.get(&window)) {
                runtime.renderer.show_again(node);
            }
            return Ok(());
        }
        let read_only = |node: &NodeId| {
            let runtime = self.windows.get(&window);
            let node = runtime.and_then(|runtime| runtime.renderer.snapshot.get(*node));
            node.is_some_and(|node| node.accessibility.is_read_only())
        };
        let target = event.target().filter(read_only);
        self.dispatch(window, event)?;
        if let (Some(node), Some(runtime)) = (target, self.windows.get(&window)) {
            runtime.renderer.show_again(node);
        }
        Ok(())
    }

    /// What follows every change the application made.
    pub(super) fn after_change(&mut self, window: WindowId) -> Result<(), Error> {
        self.apply_input_requests(window);
        self.apply_animation_requests(window);
        // Through the window's one resume, so a continuation never waits
        // beside another (R2).
        self.with_application(|application| application.request_deferred_pump_for(window));
        self.sync()
    }

    fn pump(&mut self, window: WindowId) -> Result<(), Error> {
        if let Some(runtime) = self.windows.get(&window) {
            runtime.wake_pending.store(false, Ordering::Release);
        }
        let inspected = self.inspect(window);
        if self.with_application(|application| application.pump_tasks_for(window)) || inspected {
            self.render(window)?;
        }
        if self.with_application(|application| application.pump_deferred_for(window)) {
            self.render(window)?;
        }
        self.after_change(window)
    }

    fn resized(&mut self, window: WindowId, size: Size) -> Result<(), Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        if runtime.size == size {
            return Ok(());
        }
        runtime.size = size;
        let state = self.presentation_now(window);
        self.with_application(|application| {
            application.dispatch_to_window(window, Event::WindowResized { window, size });
            let shown = application.window_state(window).map(WindowState::presentation);
            if shown != Some(state) {
                let event = Event::WindowStateChanged { window, state };
                application.dispatch_to_window(window, event);
            }
        });
        self.render(window)?;
        // An unchanged tree still needs placing at the new size.
        self.relayout(window)?;
        self.after_change(window)
    }

    /// Notes how `window` is presented, and returns it.
    fn presentation_now(&mut self, window: WindowId) -> WindowPresentation {
        let Some(runtime) = self.windows.get_mut(&window) else {
            return WindowPresentation::Normal;
        };
        let now = runtime.window.as_ref().map(|window| self.toolkit.presentation(window));
        runtime.presentation = now.unwrap_or(WindowPresentation::Normal);
        runtime.presentation
    }

    /// Tells `window` how it is presented now, if that is news.
    fn presentation_changed(&mut self, window: WindowId) -> Result<(), Error> {
        let Some(before) = self.windows.get(&window).map(|runtime| runtime.presentation) else {
            return Ok(());
        };
        let state = self.presentation_now(window);
        if state == before {
            return Ok(());
        }
        self.dispatch(window, Event::WindowStateChanged { window, state })
    }

    fn close_requested(&mut self, window: WindowId) -> Result<(), Error> {
        self.dispatch(window, Event::WindowCloseRequested { window })?;
        if !self.with_application(|application| application.close_answered(window)) {
            return Ok(());
        }
        // The primary window's close is the application's exit; any other
        // leaves the application's set, so `sync` closes it.
        if window == WindowId::PRIMARY {
            self.destroy(window);
            return Ok(());
        }
        self.sync()
    }

    /// Realizes `window`'s current view.
    ///
    /// # Errors
    ///
    /// A view could not be made, or the tree is not a valid one.
    pub fn render(&mut self, window: WindowId) -> Result<(), Error> {
        let text_scale: Scalar = self
            .with_application(|application| application.environment_for(window, &keys::TEXT_SCALE));
        if self.toolkit.set_text_scale(text_scale) {
            for runtime in self.windows.values_mut() {
                runtime.renderer.restyle_all();
            }
        }
        if !self.realize(window)? {
            return Ok(());
        }
        if let Some(runtime) = self.windows.get_mut(&window) {
            runtime.follow_focus();
            runtime.prune();
            runtime.follow_typing();
        }
        self.report_container_sizes(window)?;
        self.after_animation_change(window);
        self.report_ranges(window)?;
        self.follow_overlay(window);
        rustnative_core::perf::realized();
        Ok(())
    }

    /// Reconciles `window`'s views with its tree. Whether it has both.
    fn realize(&mut self, window: WindowId) -> Result<bool, Error> {
        let view = self.with_application(|application| {
            let tree = application.view_for(window)?;
            Some((tree, application.theme().clone(), application.layout_direction(window)))
        });
        let Some(((tree, theme, direction), runtime)) = view.zip(self.windows.get_mut(&window))
        else {
            return Ok(false);
        };
        runtime
            .renderer
            .render(&tree, &theme, direction, &runtime.root, runtime.size)
            .map_err(|error| error.or_context(NativeContext::none().with_window(window)))?;
        Ok(true)
    }

    /// Reports every virtual list whose visible range changed, rendering the
    /// items each component returns. A render in this loop queues its own
    /// change, which the loop picks up. Two passes are the normal maximum (a
    /// range, then the measurement it settles at); the cap is a backstop
    /// against a component that renders another item count than it was asked
    /// for.
    fn report_ranges(&mut self, window: WindowId) -> Result<(), Error> {
        const MAX_PASSES: usize = 8;
        if std::mem::replace(&mut self.reporting_ranges, true) {
            return Ok(());
        }
        let outcome = (0..MAX_PASSES).try_for_each(|_| {
            let changes = self
                .windows
                .get_mut(&window)
                .map(|runtime| runtime.renderer.take_range_changes())
                .unwrap_or_default();
            changes.into_iter().try_for_each(|(target, range)| {
                self.dispatch(window, Event::VisibleRangeChanged { target, range })
            })
        });
        self.reporting_ranges = false;
        outcome
    }

    /// Lays `window` out again at its current size.
    ///
    /// # Errors
    ///
    /// What a component made of its new size could not be realized.
    pub fn relayout(&mut self, window: WindowId) -> Result<(), Error> {
        if let Some(runtime) = self.windows.get_mut(&window) {
            runtime.renderer.relayout(runtime.size);
        }
        self.report_container_sizes(window)?;
        self.after_animation_change(window);
        self.follow_overlay(window);
        Ok(())
    }

    /// Reports the laid-out sizes of nodes a component decides by, and
    /// realizes the arrangement that follows, once.
    fn report_container_sizes(&mut self, window: WindowId) -> Result<(), Error> {
        let watched = self.with_application(|application| application.watched_nodes(window));
        let Some(runtime) = self.windows.get(&window).filter(|_| !watched.is_empty()) else {
            return Ok(());
        };
        let sizes: Vec<_> = watched
            .into_iter()
            .filter_map(|node| runtime.renderer.layout_size(node).map(|size| (node, size)))
            .collect();
        if self.with_application(|application| application.report_sizes(window, sizes)) {
            self.realize(window)?;
        }
        Ok(())
    }

    /// Brings the windows in line with the application's set.
    ///
    /// # Errors
    ///
    /// A window could not be opened.
    pub fn sync(&mut self) -> Result<(), Error> {
        let desired = self.with_application(|application| application.window_ids());
        let closing: Vec<WindowId> =
            self.windows.keys().copied().filter(|id| !desired.contains(id)).collect();
        for id in closing {
            self.destroy(id);
        }
        for id in desired {
            let ended = id == WindowId::PRIMARY && self.primary_gone;
            if !ended && !self.windows.contains_key(&id) {
                self.create_window(id)?;
            }
        }
        T::synced(self);
        Ok(())
    }

    /// Takes `id`'s window down and forgets it.
    fn destroy(&mut self, id: WindowId) {
        let Some(mut runtime) = self.windows.remove(&id) else { return };
        self.primary_gone |= id == WindowId::PRIMARY;
        self.keys_down.retain(|_, down| down.window != id);
        runtime.input.long_press.stop();
        runtime.animation = AnimationState::default();
        runtime.renderer.release();
        T::close(self, runtime);
    }

    fn create_window(&mut self, id: WindowId) -> Result<(), Error> {
        let Some(spec) = self.with_application(|application| {
            let definition = application.window_for(id)?;
            Some(WindowSpec {
                title: definition.title().to_owned(),
                size: definition.size(),
                modal_parent: application.window_state(id).and_then(WindowState::modal_parent),
                menu: definition.menu().cloned(),
            })
        }) else {
            return Ok(());
        };
        let host = self.embedded.clone().filter(|_| id == WindowId::PRIMARY);
        let (window, root) = if let Some(host) = host {
            (None, host)
        } else {
            let (window, root) = T::open(self, id, &spec)?;
            (Some(window), root)
        };
        let wake_pending = Arc::new(AtomicBool::new(false));
        let runtime = WindowRuntime {
            id,
            size: self.toolkit.size_of(&root).unwrap_or(spec.size),
            window,
            root,
            renderer: Renderer::new(Rc::clone(&self.toolkit), id, self.baseline.clone()),
            presentation: WindowPresentation::Normal,
            modal_parent: spec.modal_parent,
            wake_pending: Arc::clone(&wake_pending),
            input: InputState::default(),
            animation: AnimationState::default(),
            overlay: None,
        };
        self.windows.insert(id, runtime);
        self.set_motion_preference(self.motion);
        let host = HostWake::new(
            move || {
                if !wake_pending.swap(true, Ordering::AcqRel) {
                    // The next backend to run has at most a window of this id
                    // to pump.
                    run_loop::defer_from_anywhere(move || post::<T>(Work::Pump(id)));
                }
            },
            move || resume_when_idle::<T>(id),
        );
        self.with_application(|application| {
            if let Some(scheduler) = application.scheduler_for(id) {
                scheduler.set_host(host);
            }
        });
        self.render(id)?;
        T::show(self, id);
        Ok(())
    }

    /// Takes down every window: the run is over.
    pub(super) fn release_all(&mut self) {
        self.saves.stop();
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for id in ids {
            self.destroy(id);
        }
        self.toolkit.release();
    }
}

/// Queues a pump of `window` for when the loop has nothing else to do, so
/// input and redraw that wait already come first. Called on the main thread,
/// only when no resume of the window is outstanding.
fn resume_when_idle<T: Toolkit>(window: WindowId) -> Resumed {
    let Some(main) = objc2::MainThreadMarker::new() else { return Resumed::Refused };
    run_loop::when_idle(main, move || post::<T>(Work::Resume(window)));
    Resumed::Queued
}
