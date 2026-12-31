//! The backend's one piece of mutable state, and the queue every Java
//! callback goes through to reach it — the Android form of the Linux
//! backend's GTK queue and the Windows backend's message queue.
//!
//! # Why a queue
//!
//! Android calls listeners synchronously: setting an `EditText`'s text runs
//! its `TextWatcher`, removing a focused view moves focus, a layout pass
//! can resize the root. A callback that reached the backend directly would,
//! the first time a render caused one, find the backend already borrowed by
//! that render. So no callback touches the state: each one [`post`]s a
//! [`Work`] item. If nothing is running, the item runs at once — a tap
//! reaching its component with no delay. If something is running, it waits
//! and runs as soon as the running work finishes, before the frame is drawn.
//! One piece of work at a time, never nested.
//!
//! What waits is delivered late, so it may only be what is still right
//! late: it names its activity by a number no other ever has, and its view
//! by a tag, and either being gone drops it. A surface Android takes is not
//! of that kind: its handle is released in the callback itself
//! ([`view_event`]), and only the event waits.
//!
//! # Panics
//!
//! Application code runs only inside [`Backend::guarded`], which catches a
//! panic and applies the application's [`rustnative_core::PanicPolicy`].

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use rustnative_core::{Application, Event, Lifecycle, PanicAction, PanicReport, WindowId};

use crate::Error;
use crate::input::{KeyFrame, PointerFrame};
use crate::jni_host::JavaRef;
use crate::registry::WindowRegistry;

/// One unit of work for the backend: what a Java callback asks for.
pub(crate) enum Work {
    /// Deliver an event to a window's component tree.
    Event(WindowId, Event),
    /// Run a window's ready tasks and deferred work.
    Pump(WindowId),
    /// A window's root is now this many pixels.
    Resized(WindowId, i32, i32),
    /// A window's insets changed.
    Insets(WindowId, [i32; 16]),
    /// An activity lifecycle step (`protocol::LC_*`).
    Lifecycle(WindowId, i32, i32),
    /// A view reported something.
    ViewEvent { window: WindowId, tag: i32, event: i32, a: i64, b: i64, text: Option<String> },
    /// A back gesture's phase.
    Back { window: WindowId, phase: i32, progress: f32, edge: i32 },
    /// An intent reached a running activity.
    Intent(WindowId, JavaRef),
    /// A display frame while something animates.
    Frame(WindowId, i64),
    /// The main thread is idle and idle work was asked for.
    Idle,
    /// A timer fired.
    Timer(i64),
    /// A window was asked to close, as by a person.
    CloseRequested(WindowId),
    /// A render changed which view has the focus.
    FocusMoved(WindowId),
    /// Run a closure against the backend's state.
    Call(Box<dyn FnOnce(&mut WindowRegistry)>),
    /// Go on with a panic a window's component raised while its views were
    /// changing (`registry::tell`).
    Panicked(WindowId, rustnative_core::panic::Caught),
}

impl std::fmt::Debug for Work {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Event(window, event) => write!(f, "Event({window:?}, {event:?})"),
            Self::Pump(window) => write!(f, "Pump({window:?})"),
            Self::Resized(window, width, height) => {
                write!(f, "Resized({window:?}, {width}x{height})")
            }
            Self::Insets(window, _) => write!(f, "Insets({window:?})"),
            Self::Lifecycle(window, what, argument) => {
                write!(f, "Lifecycle({window:?}, {what}, {argument})")
            }
            Self::ViewEvent { window, tag, event, .. } => {
                write!(f, "ViewEvent({window:?}, {tag}, {event})")
            }
            Self::Back { window, phase, .. } => write!(f, "Back({window:?}, {phase})"),
            Self::Intent(window, _) => write!(f, "Intent({window:?})"),
            Self::Frame(window, _) => write!(f, "Frame({window:?})"),
            Self::Idle => f.write_str("Idle"),
            Self::Timer(token) => write!(f, "Timer({token})"),
            Self::CloseRequested(window) => write!(f, "CloseRequested({window:?})"),
            Self::FocusMoved(window) => write!(f, "FocusMoved({window:?})"),
            Self::Call(_) => f.write_str("Call(..)"),
            Self::Panicked(window, _) => write!(f, "Panicked({window:?})"),
        }
    }
}

/// What waits its turn.
enum Queued {
    Work(Work),
    /// What the activity of this number says (`WindowRuntime::activity_id`).
    /// Which window it shows is asked when its turn comes: the callback can
    /// arrive while other work has the state, and must not be lost to that;
    /// nor may it reach a window the activity no longer shows.
    Raised(u64, Box<dyn FnOnce(WindowId) -> Work>),
}

/// What a piece of work leaves the backend to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    /// Keep running.
    Continue,
    /// The application has ended (its primary activity finished).
    Finished,
}

/// The running backend.
pub(crate) struct Backend {
    registry: RefCell<WindowRegistry>,
    queue: RefCell<VecDeque<Queued>>,
    /// What waits for turns of the looper's own ([`post_later`]).
    later: RefCell<VecDeque<Work>>,
    busy: Cell<bool>,
    finished: Cell<bool>,
    /// Whether the end was told and the activities asked to finish.
    over: Cell<bool>,
    error: RefCell<Option<Error>>,
}

thread_local! {
    /// The backend running on this (the main) thread, if any.
    static CURRENT: RefCell<Option<Rc<Backend>>> = const { RefCell::new(None) };
}

/// The running backend, if any.
pub(crate) fn current() -> Option<Rc<Backend>> {
    CURRENT.with(|current| current.borrow().clone())
}

/// Queues `work` for the running backend, running it now when nothing else
/// is running. With no backend running, it does nothing.
pub(crate) fn post(work: Work) {
    queue(Queued::Work(work));
}

/// Runs `work` in a later turn of the main looper, one turn for each: input
/// and frames that wait get theirs first, however often work asks for more
/// ([`post`] would run it before this turn ends).
pub(crate) fn post_later(work: Work) {
    if let Some(backend) = current() {
        backend.later.borrow_mut().push_back(work);
        crate::looper::post(|| {
            // The application may have been replaced since: `current` asks.
            let work = current().and_then(|backend| backend.later.borrow_mut().pop_front());
            if let Some(work) = work {
                post(work);
            }
        });
    }
}

fn queue(item: Queued) {
    if let Some(backend) = current() {
        backend.queue.borrow_mut().push_back(item);
        backend.drain();
    }
}

/// Runs `f` now, for a callback Java needs an answer from before it
/// returns (whether a key or a touch was the framework's). Queued work runs
/// first. `None` when no backend runs, work is running, or `f` failed.
pub(crate) fn answer<R>(
    window: WindowId,
    f: impl FnOnce(&mut WindowRegistry) -> Result<R, Error>,
) -> Option<R> {
    let backend = current()?;
    if backend.busy.get() || backend.finished.get() {
        return None;
    }
    backend.drain();
    let value = backend.guarded(window, |registry| {
        let value = f(registry)?;
        Ok((registry.flow(), value))
    });
    backend.drain();
    value
}

impl Backend {
    /// Creates the backend owning `application` and makes it this thread's
    /// current one.
    pub(crate) fn start(application: Application) -> Rc<Self> {
        let backend = Rc::new(Self {
            registry: RefCell::new(WindowRegistry::new(application)),
            queue: RefCell::new(VecDeque::new()),
            later: RefCell::new(VecDeque::new()),
            busy: Cell::new(false),
            finished: Cell::new(false),
            over: Cell::new(false),
            error: RefCell::new(None),
        });
        CURRENT.with(|current| *current.borrow_mut() = Some(Rc::clone(&backend)));
        backend
    }

    /// Stops being the current backend, releasing every view, and hands
    /// the application back.
    pub(crate) fn stop(&self) {
        CURRENT.with(|current| current.borrow_mut().take());
        self.queue.borrow_mut().clear();
        self.later.borrow_mut().clear();
        if let Ok(mut registry) = self.registry.try_borrow_mut() {
            registry.release_all();
        }
    }

    /// Whether the application has ended.
    pub(crate) fn is_finished(&self) -> bool {
        self.finished.get()
    }

    /// The failure that ended the application, if one did.
    pub(crate) fn take_error(&self) -> Option<Error> {
        self.error.borrow_mut().take()
    }

    fn finish(&self, error: Option<Error>) {
        if let Some(error) = &error {
            rustnative_core::log::error(&format!("the application ended: {error}"));
        }
        if let Some(error) = error {
            self.error.borrow_mut().get_or_insert(error);
        }
        self.finished.set(true);
        self.end();
    }

    /// Ends what has finished, once: the application is told, and its
    /// activities go with it. Work that is running has both: it comes back
    /// here when it is done (`guarded`).
    fn end(&self) {
        if self.busy.get() || self.over.replace(true) {
            return;
        }
        self.tell_end();
        self.registry.borrow().finish_activities();
    }

    /// Tells the application that it ends, if it was not told, and has its
    /// state written: one that fails loses no more than one that is closed.
    /// It may fail at that too, with nothing left to end: after a panic that
    /// ended the run, which is the crash, one more is only noted.
    fn tell_end(&self) {
        let crashed = matches!(*self.error.borrow(), Some(Error::ComponentPanicked { .. }));
        let told = rustnative_core::panic::guarded("the end of the application", crashed, || {
            self.enter(|registry| registry.lifecycle(Lifecycle::Terminating))
        });
        match told {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                rustnative_core::log::error(&format!("at the application's end: {error}"));
            }
            Err(panicked) => {
                self.busy.set(false);
                rustnative_core::log::error(&format!(
                    "at the application's end: {}",
                    panicked.message
                ));
            }
        }
    }

    /// Runs `f` against the state, as the one piece of work running now.
    ///
    /// # Panics
    ///
    /// Panics if work is already running: every entry goes through
    /// [`post`] or [`answer`], which never nest.
    pub(crate) fn enter<R>(&self, f: impl FnOnce(&mut WindowRegistry) -> R) -> R {
        assert!(!self.busy.get(), "backend work never nests (see `backend`)");
        self.busy.set(true);
        let result = {
            let mut registry = self.registry.borrow_mut();
            f(&mut registry)
        };
        self.busy.set(false);
        result
    }

    /// Runs every queued item, unless work is already running.
    pub(crate) fn drain(&self) {
        if self.busy.get() {
            return;
        }
        loop {
            let Some(item) = self.queue.borrow_mut().pop_front() else { break };
            if self.finished.get() {
                continue;
            }
            let work = match item {
                Queued::Work(work) => work,
                Queued::Raised(raw, work) => {
                    let window = self.registry.borrow().window_shown_by(raw);
                    let Some(window) = window else { continue };
                    work(window)
                }
            };
            let window = match &work {
                Work::Event(window, _)
                | Work::Pump(window)
                | Work::Resized(window, ..)
                | Work::Insets(window, _)
                | Work::Lifecycle(window, ..)
                | Work::ViewEvent { window, .. }
                | Work::Back { window, .. }
                | Work::Intent(window, _)
                | Work::CloseRequested(window)
                | Work::FocusMoved(window)
                | Work::Panicked(window, _)
                | Work::Frame(window, _) => *window,
                Work::Idle | Work::Timer(_) | Work::Call(_) => WindowId::PRIMARY,
            };
            let _ = self.guarded(window, |registry| registry.handle(work).map(|flow| (flow, ())));
        }
    }

    /// Runs `f` as one piece of work, inside the panic boundary, and applies
    /// the flow it returns. `None` when it failed or panicked.
    pub(crate) fn guarded<R>(
        &self,
        window: WindowId,
        f: impl FnOnce(&mut WindowRegistry) -> Result<(Flow, R), Error>,
    ) -> Option<R> {
        let contains = self.contains_panics_in(window);
        let outcome = rustnative_core::panic::guarded("looper work", contains, || self.enter(f));
        let value = match outcome {
            Ok(Ok((flow, value))) => {
                if flow == Flow::Finished {
                    self.finish(None);
                }
                Some(value)
            }
            Ok(Err(error)) => {
                self.finish(Some(error));
                None
            }
            Err(panicked) => {
                self.busy.set(false);
                self.panicked(window, panicked.message);
                None
            }
        };
        if self.finished.get() {
            // It ended inside that work, as by a panic in a callback.
            self.end();
        } else if self.registry.borrow().ended {
            // It was told that it ends, and failed at that: whatever the
            // policy keeps running, this is over.
            self.finish(None);
        }
        value
    }

    /// Whether the panic policy keeps the application running after a
    /// panic in `window`: decided before the work runs, so crash capture
    /// records a panic once, as contained or not (L3-F6).
    pub(crate) fn contains_panics_in(&self, window: WindowId) -> bool {
        // Never panics: it runs outside the catch it decides for.
        let Ok(registry) = self.registry.try_borrow() else { return false };
        if self.busy.get() {
            return false;
        }
        let report = PanicReport { message: String::new(), window };
        let action =
            registry.with_application(|application| application.handle_component_panic(&report));
        action != PanicAction::Terminate
    }

    /// Applies the application's panic policy to a caught panic.
    fn panicked(&self, window: WindowId, message: String) {
        let report = PanicReport { message: message.clone(), window };
        let action = self.enter(|registry| {
            registry.with_application(|application| application.handle_component_panic(&report))
        });
        match action {
            PanicAction::Terminate => {
                self.enter(WindowRegistry::restore_host_state);
                self.finish(Some(Error::ComponentPanicked { message }));
            }
            PanicAction::CloseWindow(target) => {
                let synced = self.enter(|registry| {
                    if registry.with_application(|application| application.close_window(target)) {
                        registry.sync().map(|()| true)
                    } else {
                        Ok(false)
                    }
                });
                match synced {
                    Ok(true) => {}
                    // A close that closes nothing (the primary window)
                    // ends the run.
                    Ok(false) => self.finish(Some(Error::ComponentPanicked { message })),
                    Err(error) => self.finish(Some(error)),
                }
            }
            _ => {}
        }
    }
}

/// A panic caught at the JNI boundary outside any work item (in the entry,
/// say): applied as the application's panic policy would apply it.
/// `false` when there is no backend to apply it.
pub(crate) fn panicked(message: String) -> bool {
    let Some(backend) = current() else { return false };
    if backend.busy.get() {
        backend.finish(Some(Error::ComponentPanicked { message }));
    } else {
        backend.panicked(WindowId::PRIMARY, message);
    }
    true
}

/// Whether a panic at the JNI boundary, outside any work item, would be
/// contained: there is a backend, and its policy keeps running.
pub(crate) fn contains_panics() -> bool {
    current().is_some_and(|backend| backend.contains_panics_in(WindowId::PRIMARY))
}

// ---- What the natives hand over (`jni_host::natives`). ----

/// The window whose activity was asked for as `number` (an intent's).
pub(crate) fn window_opened_as(number: u64) -> Option<WindowId> {
    let backend = current()?;
    let registry = backend.registry.try_borrow().ok()?;
    registry.window_opened_as(number)
}

/// The window the activity numbered `raw` shows.
fn window_id(raw: u64) -> Option<WindowId> {
    let backend = current()?;
    let registry = backend.registry.try_borrow().ok()?;
    registry.window_shown_by(raw)
}

/// Queues `work` for the window the activity numbered `raw` shows.
fn with_window(raw: u64, work: impl FnOnce(WindowId) -> Work + 'static) {
    queue(Queued::Raised(raw, Box::new(work)));
}

pub(crate) fn lifecycle(window: u64, what: i32, argument: i32) {
    with_window(window, move |window| Work::Lifecycle(window, what, argument));
}

pub(crate) fn resized(window: u64, width: i32, height: i32) {
    with_window(window, move |window| Work::Resized(window, width, height));
}

pub(crate) fn insets(window: u64, insets: [i32; 16]) {
    with_window(window, move |window| Work::Insets(window, insets));
}

pub(crate) fn view_event(window: u64, tag: i32, event: i32, a: i64, b: i64, text: Option<String>) {
    // A surface's life is never an echo of the framework's.
    if crate::echo::muted() && event != crate::protocol::EV_SURFACE {
        return;
    }
    if event == crate::protocol::EV_SURFACE && a == crate::surface::DESTROYED {
        // Android frees the surface when this call returns, whatever Rust is
        // doing now. The backend took back the ones it hides or removes
        // itself, and told their nodes then (`WindowRegistry::realize`).
        if !crate::surface::release(crate::surface::surface_id(window, tag)) {
            return;
        }
    }
    with_window(window, move |window| Work::ViewEvent { window, tag, event, a, b, text });
}

pub(crate) fn key(window: u64, frame: KeyFrame) -> bool {
    let Some(window) = window_id(window) else { return false };
    answer(window, |registry| crate::input::key(registry, window, &frame)).unwrap_or(false)
}

pub(crate) fn pointer(window: u64, frame: &PointerFrame) -> bool {
    let Some(window) = window_id(window) else { return false };
    answer(window, |registry| crate::input::pointer(registry, window, frame)).unwrap_or(false)
}

pub(crate) fn gamepad(
    window: u64,
    device: i32,
    key_code: i32,
    action: i32,
    axes: Option<&[f32]>,
) -> bool {
    let Some(window) = window_id(window) else { return false };
    answer(window, |registry| {
        crate::input::gamepad_input(registry, window, device, key_code, action, axes)
    })
    .unwrap_or(false)
}

/// Something of the host's that comes with no configuration change may be
/// another now: animations, high contrast text, an input device, a
/// permission.
pub(crate) fn host_changed() {
    post(Work::Call(Box::new(|registry| {
        if let Err(error) = registry.refresh_host_traits() {
            rustnative_core::log::error(&format!("the host's traits were not read: {error}"));
        }
    })));
}

pub(crate) fn device_removed(device: i32) {
    post(Work::Call(Box::new(move |registry| {
        if let Err(error) = crate::input::device_removed(registry, device) {
            rustnative_core::log::error(&format!("a controller's disconnection failed: {error}"));
        }
    })));
}

pub(crate) fn text(window: u64, tag: i32, step: i32, text: String, cursor: i32) {
    with_window(window, move |window| {
        Work::Call(Box::new(move |registry| {
            if let Err(error) = crate::input::text_input(registry, window, tag, step, text, cursor)
            {
                rustnative_core::log::error(&format!("an input-method step failed: {error}"));
            }
        }))
    });
}

/// Whether an application is there to take it: with none, the activity goes
/// back by itself.
pub(crate) fn back(window: u64, phase: i32, progress: f32, edge: i32) -> bool {
    let Some(backend) = current().filter(|backend| !backend.finished.get()) else { return false };
    let shown = backend.registry.try_borrow().map_or(true, |registry| {
        // Borrowed, it runs work, and hears of this when that is done.
        registry.window_shown_by(window).is_some()
    });
    if shown {
        with_window(window, move |window| Work::Back { window, phase, progress, edge });
    }
    shown
}

pub(crate) fn intent(window: u64, intent: &JavaRef) {
    let intent = intent.clone();
    with_window(window, move |window| Work::Intent(window, intent));
}

pub(crate) fn idle() {
    post(Work::Idle);
}

pub(crate) fn frame(window: u64, nanos: i64) {
    with_window(window, move |window| Work::Frame(window, nanos));
}

pub(crate) fn timer(token: i64) {
    post(Work::Timer(token));
}
