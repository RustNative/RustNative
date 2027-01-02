//! The run's one piece of mutable state, and the queue every callback goes
//! through to reach it.
//!
//! The toolkit calls back while it is being called: taking a view with the
//! keyboard out of its window moves the focus, and resizing a window lays it
//! out. So no callback touches the state. Each [`post`]s a [`Work`] item and
//! returns. With nothing running, the item runs at once, so a click reaches
//! its component without delay; otherwise it waits, and runs as soon as the
//! running one is done. One piece of work at a time, never nested.
//!
//! Application code only runs inside [`Backend::run_work`] or [`guarded`],
//! which catch a panic there (one must not unwind into the toolkit's frames)
//! and apply the application's [`rustnative_core::PanicPolicy`].

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;

use objc2::MainThreadMarker;
use rustnative_core::{
    Application, Composition, Event, KeyCode, KeyModifiers, Lifecycle, NodeId, PanicAction,
    PanicPolicy, PanicReport, Size, WindowId,
};

use super::{HostRef, Registry, Stroke, Toolkit};
use crate::{Error, run_loop};

/// A closure to run against the state ([`Work::Call`]).
pub type Call<T> = Box<dyn FnOnce(&mut Registry<T>)>;

/// What a callback asks for.
pub enum Work<T: Toolkit> {
    /// Deliver an event to a window's components.
    Event(WindowId, Event),
    /// Run a window's ready tasks and deferred work.
    Pump(WindowId),
    /// [`Self::Pump`], queued by the window's resume: it says so first, and
    /// the scheduler may queue the next (R2).
    Resume(WindowId),
    /// A window's content has another size.
    Resized(WindowId, Size),
    /// A window is minimized, zoomed, full screen, or none of these now.
    PresentationChanged(WindowId),
    /// The person asked to close a window.
    CloseRequested(WindowId),
    /// A window is gone, and not by this backend's doing.
    Destroyed(WindowId),
    /// The process's life changes.
    Lifecycle(Lifecycle),
    /// A setting that the environment follows changed.
    HostTraitsChanged,
    /// A key that was no shortcut.
    Key {
        /// The window it was pressed in.
        window: WindowId,
        /// Which key.
        key: KeyCode,
        /// What was held with it.
        modifiers: KeyModifiers,
        /// What was done with it.
        stroke: Stroke,
    },
    /// What an input method, or a key that types, said.
    Composition {
        /// The window it was said in.
        window: WindowId,
        /// The node it was for.
        target: Option<NodeId>,
        /// What it said.
        composition: Composition,
    },
    /// An input method deleted characters before the caret.
    Deletion {
        /// The window it did so in.
        window: WindowId,
        /// The node it was for.
        target: Option<NodeId>,
        /// How many.
        characters: usize,
    },
    /// The keyboard went elsewhere in a window.
    FocusChanged(WindowId),
    /// A gesture recognizer's long press is due.
    LongPress(WindowId),
    /// A live region that waited may be announced.
    Announce(WindowId),
    /// The display draws a frame while something animates.
    Frame(WindowId),
    /// A container scrolled.
    Scrolled(WindowId),
    /// Close a window whose callback panicked.
    ClosePanicked(WindowId),
    /// Persisted state waits to be saved again.
    Save,
    /// Work only this toolkit has.
    Own(T::Work),
    /// Run a closure against the state.
    Call(Call<T>),
}

impl<T: Toolkit> std::fmt::Debug for Work<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Event(window, event) => write!(f, "Event({window:?}, {event:?})"),
            Self::Key { window, key, stroke, .. } => {
                write!(f, "Key({window:?}, {key:?}, {stroke:?})")
            }
            Self::Lifecycle(lifecycle) => write!(f, "Lifecycle({lifecycle:?})"),
            other => write!(f, "Work for {:?}", other.window()),
        }
    }
}

impl<T: Toolkit> Work<T> {
    /// The window it is for, where it is for one.
    fn window(&self) -> Option<WindowId> {
        match self {
            Self::Event(window, _)
            | Self::Pump(window)
            | Self::Resume(window)
            | Self::Resized(window, _)
            | Self::PresentationChanged(window)
            | Self::CloseRequested(window)
            | Self::Destroyed(window)
            | Self::Key { window, .. }
            | Self::Composition { window, .. }
            | Self::Deletion { window, .. }
            | Self::FocusChanged(window)
            | Self::LongPress(window)
            | Self::Announce(window)
            | Self::Frame(window)
            | Self::Scrolled(window)
            | Self::ClosePanicked(window) => Some(*window),
            Self::Own(work) => T::window_of(work),
            Self::HostTraitsChanged | Self::Lifecycle(_) | Self::Save | Self::Call(_) => None,
        }
    }
}

/// What the run does after a piece of work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// It goes on.
    Continue,
    /// The application has no windows left.
    Finished,
}

/// The running backend.
pub struct Backend<T: Toolkit> {
    registry: RefCell<Registry<T>>,
    toolkit: Rc<T>,
    main: MainThreadMarker,
    queue: RefCell<VecDeque<Work<T>>>,
    /// Work for the loop's next turn ([`post_later`]), apart from the queue,
    /// which may be draining: work that posts more of itself would never let
    /// the drain end.
    later: RefCell<VecDeque<Work<T>>>,
    busy: Cell<bool>,
    drain_scheduled: Cell<bool>,
    finished: Cell<bool>,
    error: RefCell<Option<Error>>,
    looping: Cell<bool>,
    /// Windows whose close after a panic is on its way.
    pending_closes: RefCell<HashSet<WindowId>>,
    quitting: Cell<bool>,
}

impl<T: Toolkit> std::fmt::Debug for Backend<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backend")
            .field("busy", &self.busy)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

/// The backend made the running one by [`Backend::attach`]. Dropping it, on
/// return or on unwind, releases every window and lets another application
/// run.
#[derive(Debug)]
pub struct Running<T: Toolkit>(Rc<Backend<T>>);

impl<T: Toolkit> std::ops::Deref for Running<T> {
    type Target = Backend<T>;
    fn deref(&self) -> &Backend<T> {
        &self.0
    }
}

impl<T: Toolkit> Drop for Running<T> {
    fn drop(&mut self) {
        self.0.detach();
    }
}

thread_local! {
    /// The action the innermost guarded entry resolved for a panic: what a
    /// callback nested in it applies, since the state cannot be asked again.
    static ENTRY_ACTION: Cell<Option<PanicAction>> = const { Cell::new(None) };
}

/// The running backend, if any.
#[must_use]
pub fn current<T: Toolkit>() -> Option<Rc<Backend<T>>> {
    T::slot().try_with(|slot| slot.borrow().clone()).ok().flatten()
}

/// Queues `work` for the running backend, and runs it now if nothing else
/// is running. With no backend running it does nothing.
pub fn post<T: Toolkit>(work: Work<T>) {
    if let Some(backend) = current::<T>() {
        backend.queue.borrow_mut().push_back(work);
        backend.drain();
    }
}

/// Queues `work` for the loop's next turn: for what the toolkit says while it
/// lays out or draws, when its views must not change under it.
pub fn post_later<T: Toolkit>(work: Work<T>) {
    if let Some(backend) = current::<T>() {
        backend.later.borrow_mut().push_back(work);
        backend.schedule_later();
    }
}

/// Asks the primary window to close, as the person would, from the loop:
/// once however often it is asked before then.
pub fn quit_later<T: Toolkit>() {
    let Some(backend) = current::<T>() else { return };
    if backend.quitting.replace(true) {
        return;
    }
    run_loop::defer(backend.main, || {
        if let Some(backend) = current::<T>() {
            backend.quitting.set(false);
        }
        post::<T>(Work::CloseRequested(WindowId::PRIMARY));
    });
}

/// Runs `f` now, for a callback whose answer the toolkit waits for. What the
/// person did before runs first. `None` when no backend is running, work is
/// already running, or `f` failed.
pub fn answer<T: Toolkit, R>(
    window: WindowId,
    f: impl FnOnce(&mut Registry<T>) -> Result<R, Error>,
) -> Option<R> {
    let backend = current::<T>()?;
    if backend.busy.get() || backend.finished.get() {
        return None;
    }
    backend.drain();
    let value = backend.contained(window, |registry| {
        let value = f(registry)?;
        Ok((registry.flow(), value))
    });
    backend.drain();
    value
}

/// Runs the body of a method the toolkit calls. A panic in it does not go on
/// into the toolkit's frames: the toolkit gets `fallback()`, and the panic
/// policy, resolved before the body ran, is applied to `window`.
pub fn guarded<T: Toolkit, R>(
    entry: &'static str,
    window: Option<WindowId>,
    fallback: impl FnOnce() -> R,
    f: impl FnOnce() -> R,
) -> R {
    let backend = current::<T>();
    let outer = ENTRY_ACTION.with(Cell::get);
    let action = match (outer, rustnative_core::panic::entry_contains(), &backend) {
        (Some(outer), ..) => nested_action(outer, window),
        (None, Some(false), _) => PanicAction::Terminate,
        (None, Some(true), _) | (None, None, None) => PanicAction::Continue,
        (None, None, Some(backend)) => backend.action_for(window),
    };
    let contains = action != PanicAction::Terminate;
    ENTRY_ACTION.with(|slot| slot.set(Some(action)));
    let outcome = rustnative_core::panic::guarded(entry, contains, f);
    ENTRY_ACTION.with(|slot| slot.set(outer));
    match outcome {
        Ok(value) => value,
        Err(panicked) => {
            if let Some(backend) = backend {
                match action {
                    PanicAction::Terminate => {
                        backend
                            .finish(Some(Error::ComponentPanicked { message: panicked.message }));
                    }
                    PanicAction::CloseWindow(target) => backend.close_after_panic(target),
                    _ => {}
                }
            }
            fallback()
        }
    }
}

/// The action of a panic in a callback for `window`, nested in an entry that
/// resolved `outer`.
fn nested_action(outer: PanicAction, window: Option<WindowId>) -> PanicAction {
    match (outer, window) {
        (PanicAction::CloseWindow(_), Some(window)) if window != WindowId::PRIMARY => {
            PanicAction::CloseWindow(window)
        }
        (PanicAction::CloseWindow(_), _) => PanicAction::Terminate,
        (action, _) => action,
    }
}

impl<T: Toolkit> Backend<T> {
    /// Makes a backend for `application` the running one. `embedded` is the
    /// container of a host application that the primary window's tree goes
    /// into, in place of a window of its own.
    ///
    /// # Safety
    ///
    /// `application` outlives the [`Running`] returned, and is not used while
    /// that exists.
    pub unsafe fn attach(
        application: &mut Application,
        toolkit: Rc<T>,
        embedded: Option<T::Container>,
    ) -> Running<T> {
        // SAFETY: this function's own contract.
        let application = unsafe { HostRef::new(application) };
        let main = toolkit.main();
        let backend = Rc::new(Self {
            registry: RefCell::new(Registry::new(application, Rc::clone(&toolkit), embedded)),
            toolkit,
            main,
            queue: RefCell::default(),
            later: RefCell::default(),
            busy: Cell::new(false),
            drain_scheduled: Cell::new(false),
            finished: Cell::new(false),
            error: RefCell::default(),
            looping: Cell::new(false),
            pending_closes: RefCell::default(),
            quitting: Cell::new(false),
        });
        T::slot().with(|slot| slot.replace(Some(Rc::clone(&backend))));
        Running(backend)
    }

    /// Stops being the running backend and releases every window: no callback
    /// reaches the application after this.
    pub fn detach(&self) {
        // A window that is destroyed by another `thread_local!`'s end finds
        // the slot gone, and with it every backend.
        let taken = T::slot().try_with(|slot| {
            slot.borrow_mut().take_if(|running| std::ptr::eq(&raw const **running, self))
        });
        drop(taken);
        self.finished.set(true);
        self.queue.borrow_mut().clear();
        self.later.borrow_mut().clear();
        if let Ok(mut registry) = self.registry.try_borrow_mut() {
            registry.release_all();
        }
    }

    /// Holds the thread in the system's loop until the application ends.
    pub fn run_loop(&self) {
        if self.finished.get() {
            return;
        }
        self.looping.set(true);
        self.toolkit.run_loop();
        self.looping.set(false);
    }

    /// The toolkit of this run.
    #[must_use]
    pub const fn toolkit(&self) -> &Rc<T> {
        &self.toolkit
    }

    /// Whether the application has ended.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished.get()
    }

    /// Whether a failure ended the run that nobody took yet, and that `is`.
    #[must_use]
    pub fn failed(&self, is: impl FnOnce(&Error) -> bool) -> bool {
        self.error.borrow().as_ref().is_some_and(is)
    }

    /// The failure that ended the run, if one did.
    pub fn take_error(&self) -> Option<Error> {
        self.error.borrow_mut().take()
    }

    /// Ends the run as the last window closing does.
    pub fn quit(&self) {
        self.finish(None);
    }

    /// Ends the run, by `error` unless something had failed before.
    pub fn finish(&self, error: Option<Error>) {
        if let Some(error) = error {
            self.error.borrow_mut().get_or_insert(error);
        }
        self.finished.set(true);
        if self.looping.get() {
            self.toolkit.stop_loop();
        }
    }

    /// Runs `f` against the state, as the one piece of work running now.
    ///
    /// # Panics
    ///
    /// Work is already running: every entry goes through [`post`], which
    /// never nests.
    pub fn enter<R>(&self, f: impl FnOnce(&mut Registry<T>) -> R) -> R {
        /// Also when `f` panics, which some callers let through.
        struct Busy<'a>(&'a Cell<bool>);
        impl Drop for Busy<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        assert!(!self.busy.get(), "backend work never nests (see `runtime::backend`)");
        self.busy.set(true);
        let _busy = Busy(&self.busy);
        f(&mut self.registry.borrow_mut())
    }

    fn schedule_later(&self) {
        if self.drain_scheduled.replace(true) {
            return;
        }
        run_loop::defer(self.main, || {
            if let Some(backend) = current::<T>() {
                backend.drain_scheduled.set(false);
                let later = backend.later.take();
                backend.queue.borrow_mut().extend(later);
                backend.drain();
            }
        });
    }

    /// Runs every queued item, each after what was typed before it, unless
    /// one is running, which will do so as it ends.
    pub fn drain(&self) {
        if self.busy.get() {
            return;
        }
        loop {
            let typed = self.toolkit.next_typed();
            let Some(work) = typed.or_else(|| self.queue.borrow_mut().pop_front()) else { break };
            if !self.finished.get() {
                self.run_work(work);
            }
        }
    }

    /// Runs one item inside the panic boundary.
    fn run_work(&self, work: Work<T>) {
        // `None` is a failure or a panic, which `contained` recorded.
        self.contained(work.window().unwrap_or(WindowId::PRIMARY), |registry| {
            registry.handle(work).map(|flow| (flow, ()))
        });
    }

    /// Runs `f` as one piece of work, inside the panic boundary, and applies
    /// the flow it returns. `None` when it failed or panicked.
    fn contained<R>(
        &self,
        window: WindowId,
        f: impl FnOnce(&mut Registry<T>) -> Result<(Flow, R), Error>,
    ) -> Option<R> {
        let action = self.action_for(Some(window));
        let contains = action != PanicAction::Terminate;
        let outer = ENTRY_ACTION.with(|slot| slot.replace(Some(action)));
        let outcome = rustnative_core::panic::guarded("backend work", contains, || self.enter(f));
        ENTRY_ACTION.with(|slot| slot.set(outer));
        match outcome {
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
                self.panicked(window, panicked.message);
                None
            }
        }
    }

    /// What the panic policy does with a panic in a callback for `window`.
    /// One that cannot tell its window is contained only under
    /// `ReportAndContinue`: `CloseWindow` would not know what to close.
    fn action_for(&self, window: Option<WindowId>) -> PanicAction {
        let Ok(registry) = self.registry.try_borrow() else { return PanicAction::Terminate };
        if self.busy.get() {
            return PanicAction::Terminate;
        }
        registry.with_application(|application| match window {
            Some(window) => {
                application.handle_component_panic(&PanicReport { message: String::new(), window })
            }
            None if application.panic_policy() == PanicPolicy::ReportAndContinue => {
                PanicAction::Continue
            }
            None => PanicAction::Terminate,
        })
    }

    /// Closes `window` after a panic in one of its callbacks, from the loop,
    /// once.
    fn close_after_panic(&self, window: WindowId) {
        if !self.pending_closes.borrow_mut().insert(window) {
            return;
        }
        run_loop::defer(self.main, move || {
            if let Some(backend) = current::<T>() {
                backend.pending_closes.borrow_mut().remove(&window);
            }
            post::<T>(Work::ClosePanicked(window));
        });
    }

    /// Applies the application's panic policy to a caught panic.
    fn panicked(&self, window: WindowId, message: String) {
        let report = PanicReport { message: message.clone(), window };
        let action = self.enter(|registry| {
            registry.with_application(|application| application.handle_component_panic(&report))
        });
        let closed = match action {
            PanicAction::Terminate => Ok(false),
            PanicAction::CloseWindow(target) => self.enter(|registry| {
                if registry.with_application(|application| application.close_window(target)) {
                    registry.sync().map(|()| true)
                } else {
                    // A close that closes nothing (the primary window) ends
                    // the run.
                    Ok(false)
                }
            }),
            _ => Ok(true),
        };
        match closed {
            Ok(true) => {}
            Ok(false) => self.finish(Some(Error::ComponentPanicked { message })),
            Err(error) => self.finish(Some(error)),
        }
    }

    /// Tells the application that it ends, for a toolkit that ends the process
    /// by itself: nobody who started the run comes to do so.
    pub fn terminating(&self) {
        if self.busy.get() {
            return;
        }
        let told = rustnative_core::panic::guarded("the end of the process", true, || {
            self.enter(|registry| {
                registry
                    .with_application(|application| application.lifecycle(Lifecycle::Terminating))
            })
        });
        // (A panic in answer was said where it was caught.)
        if let Ok(saved) = told {
            super::best_effort(saved, "flushing state at exit", "the last changes are lost");
        }
    }

    /// Saves what a run that is over still has in memory.
    pub fn save_finished(&self) {
        if self.finished.get() && !self.busy.get() {
            self.enter(|registry| registry.flush("flushing the state of a run that is over"));
        }
    }
}
