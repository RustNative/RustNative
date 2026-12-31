//! The backend's one piece of mutable state, and the queue every GTK
//! callback goes through to reach it.
//!
//! # Why a queue
//!
//! GTK emits signals synchronously: setting an entry's text emits
//! `changed`, destroying a focused widget moves focus, presenting a window
//! can allocate it. A callback that borrowed the backend directly would, the
//! first time a render caused one of those, find the backend already
//! borrowed by that render — a `RefCell` panic, or with raw pointers the
//! aliasing bug the Windows backend's `native::context` exists to prevent.
//!
//! So no callback touches the state. Each one [`post`]s a [`Work`] item and
//! returns. If nothing is running, the item runs at once — the common case,
//! a click reaching its component with no delay. If something is running,
//! the item waits in the queue and runs as soon as the running work
//! finishes, still before GTK paints. This is the GTK form of a Win32
//! message queue, with the same guarantee: one piece of work at a time,
//! never nested.
//!
//! Framework-made changes to widgets do not echo back as events at all:
//! the handlers are blocked around them (`rendering::controls`).
//!
//! # Panics
//!
//! Application code (components, effects) only ever runs inside
//! [`Backend::run_work`], which catches a panic there — unwinding into
//! GTK's C frames would abort — and applies the application's
//! [`rustnative_core::PanicPolicy`].

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use gtk::glib;
use rustnative_core::{Application, Event, PanicAction, PanicReport, Size, WindowId};

use super::context::HostRef;
use super::registry::WindowRegistry;
use crate::Error;

/// One unit of work for the backend: what a GTK callback asks for.
pub(crate) enum Work {
    /// Deliver an event to a window's component tree.
    Event(WindowId, Event),
    /// The number in a field changed (`rendering::number`).
    Number(WindowId, rustnative_core::NodeId, super::rendering::number::Typed),
    /// Run a window's ready tasks and deferred work.
    Pump(WindowId),
    /// [`Self::Pump`], queued by the window's resume: it reports the resume
    /// run first, so the scheduler may queue the next (R2).
    Resume(WindowId),
    /// A window's content area changed size.
    Resized(WindowId, Size),
    /// The desktop minimized, maximized or restored a window, or gave it the
    /// whole screen.
    PresentationChanged(WindowId),
    /// The person asked to close a window.
    CloseRequested(WindowId),
    /// A window's native object is gone.
    Destroyed(WindowId),
    /// The desktop said the process's life changes (`gtk::lifecycle`).
    Lifecycle(rustnative_core::Lifecycle),
    /// A setting of the toolkit's that the environment follows changed.
    HostTraitsChanged,
    /// The settings portal said that a setting of the desktop's changed, or
    /// came to the bus: it is asked.
    PortalChanged,
    /// A key press or release that was not a shortcut.
    Key {
        window: WindowId,
        key: rustnative_core::KeyCode,
        modifiers: rustnative_core::KeyModifiers,
        stroke: super::input::Stroke,
    },
    /// What an input method said, committed text included.
    Composition {
        window: WindowId,
        /// The node the input method was for.
        target: Option<rustnative_core::NodeId>,
        composition: rustnative_core::Composition,
    },
    /// An input method deleted characters before the caret.
    Deletion { window: WindowId, target: Option<rustnative_core::NodeId>, characters: usize },
    /// Keyboard focus moved within a window.
    FocusChanged(WindowId),
    /// A gesture recognizer's long-press deadline passed.
    LongPress(WindowId),
    /// A live region that waited may be announced.
    Announce(WindowId),
    /// The frame clock ticked while something animates.
    Frame(WindowId),
    /// A virtual list in a window scrolled.
    ListScrolled(WindowId),
    /// A window's display scale changed (it moved to a monitor of another
    /// scale, or the monitor's scale changed under it).
    ScaleChanged(WindowId),
    /// GTK allocated a native surface's host widget.
    SurfaceAllocated(WindowId, rustnative_core::NodeId),
    /// Close a window whose host callback panicked under
    /// `PanicPolicy::CloseWindow`, from the main loop rather than inside
    /// GTK's layout or paint.
    ClosePanicked(WindowId),
    /// Run a closure against the backend's state (inspection, tests, and
    /// the services that need a window).
    Call(Box<dyn FnOnce(&mut WindowRegistry)>),
}

impl std::fmt::Debug for Work {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Event(window, event) => write!(f, "Event({window:?}, {event:?})"),
            Self::Number(window, node, typed) => {
                write!(f, "Number({window:?}, {node:?}, {typed:?})")
            }
            Self::Pump(window) => write!(f, "Pump({window:?})"),
            Self::Resume(window) => write!(f, "Resume({window:?})"),
            Self::Resized(window, size) => write!(f, "Resized({window:?}, {size:?})"),
            Self::PresentationChanged(window) => write!(f, "PresentationChanged({window:?})"),
            Self::CloseRequested(window) => write!(f, "CloseRequested({window:?})"),
            Self::Destroyed(window) => write!(f, "Destroyed({window:?})"),
            Self::Lifecycle(lifecycle) => write!(f, "Lifecycle({lifecycle:?})"),
            Self::HostTraitsChanged => f.write_str("HostTraitsChanged"),
            Self::PortalChanged => f.write_str("PortalChanged"),
            Self::Key { window, key, stroke, .. } => {
                write!(f, "Key({window:?}, {key:?}, {stroke:?})")
            }
            Self::Composition { window, .. } => write!(f, "Composition({window:?})"),
            Self::Deletion { window, characters, .. } => {
                write!(f, "Deletion({window:?}, {characters})")
            }
            Self::FocusChanged(window) => write!(f, "FocusChanged({window:?})"),
            Self::LongPress(window) => write!(f, "LongPress({window:?})"),
            Self::Announce(window) => write!(f, "Announce({window:?})"),
            Self::Frame(window) => write!(f, "Frame({window:?})"),
            Self::ListScrolled(window) => write!(f, "ListScrolled({window:?})"),
            Self::ScaleChanged(window) => write!(f, "ScaleChanged({window:?})"),
            Self::SurfaceAllocated(window, node) => {
                write!(f, "SurfaceAllocated({window:?}, {node:?})")
            }
            Self::ClosePanicked(window) => write!(f, "ClosePanicked({window:?})"),
            Self::Call(_) => f.write_str("Call(..)"),
        }
    }
}

/// The running backend.
pub(crate) struct Backend {
    /// Every window and its renderer. Borrowed only by [`Self::enter`].
    registry: RefCell<WindowRegistry>,
    queue: RefCell<VecDeque<Work>>,
    /// Work for the main loop's next turn ([`post_later`]). Apart from the
    /// queue, which may be draining: work that posts more of itself would
    /// never let the drain end (review B2).
    later: RefCell<VecDeque<Work>>,
    /// Whether work is running now — a `post` during it queues.
    busy: Cell<bool>,
    /// Whether an idle drain has been scheduled.
    drain_scheduled: Cell<bool>,
    /// Set when the application has no windows left, or failed.
    finished: Cell<bool>,
    /// The first failure, which `run` returns.
    error: RefCell<Option<Error>>,
    /// The main loop `run` is blocked in, if any (a harness has none).
    main_loop: RefCell<Option<glib::MainLoop>>,
    /// Which backend this is on its thread: callbacks made under another
    /// one do nothing (`callbacks::run`).
    generation: u64,
    /// Windows whose close after a panic is already scheduled: one close
    /// per window, however often its callbacks panic before it runs.
    pending_closes: RefCell<std::collections::HashSet<WindowId>>,
    /// Whether the close a component's `quit` asks for is already scheduled.
    quitting: Cell<bool>,
}

/// The backend made this thread's running one by [`Backend::attach`]:
/// dropping it, on return or on unwind, releases every window and lets
/// another application run on the thread (review B3).
pub(crate) struct Running(Rc<Backend>);

impl std::ops::Deref for Running {
    type Target = Backend;
    fn deref(&self) -> &Backend {
        &self.0
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.detach();
    }
}

thread_local! {
    /// The action the innermost guarded GTK entry on this thread resolved
    /// for a panic: what a callback nested in it applies, since the state
    /// cannot be borrowed to ask again. Set and restored by every entry.
    static ENTRY_ACTION: Cell<Option<PanicAction>> = const { Cell::new(None) };
    /// The last backend generation handed out on this thread.
    static GENERATIONS: Cell<u64> = const { Cell::new(0) };
    /// The backend running on this (the GTK) thread, if any. Callbacks find
    /// it here rather than capturing it, so a widget never keeps the
    /// backend alive and a callback reached after `run` ends finds nothing.
    static CURRENT: RefCell<Option<Rc<Backend>>> = const { RefCell::new(None) };
}

/// Queues `work` for the running backend, running it now when nothing
/// else is running. A callback reached with no backend running (after
/// `run` returned) does nothing.
pub(crate) fn post(work: Work) {
    if let Some(backend) = current() {
        backend.queue.borrow_mut().push_back(work);
        backend.drain();
    }
}

/// Queues `work` to run from the main loop, never synchronously — for
/// callbacks GTK makes during its own layout or paint phase, when the
/// widget tree must not change under it.
pub(crate) fn post_later(work: Work) {
    if let Some(backend) = current() {
        backend.later.borrow_mut().push_back(work);
        backend.schedule_later();
    }
}

/// Asks the primary window to close, as the person would, from the main
/// loop: once however often it is asked before then, and below GTK's redraw
/// priority. A component that quits again each time it keeps its window open
/// neither holds the loop nor starves its painting (review B2).
pub(crate) fn quit_later() {
    let Some(backend) = current() else { return };
    if backend.quitting.replace(true) {
        return;
    }
    glib::idle_add_local_once(super::callbacks::callback!("quit", None, || (), move || {
        if let Some(backend) = current() {
            backend.quitting.set(false);
        }
        post(Work::CloseRequested(WindowId::PRIMARY));
    }));
}

/// Runs `f` now, for a callback GTK needs an answer from before it returns
/// (whether a key was a shortcut, whether a drop is accepted). What the
/// person did before is queued by [`post`] and runs first, so the answer
/// reflects it. What GTK reports while it lays out or paints is queued by
/// [`post_later`] (a new size, scale, surface size, or host traits) and may
/// still be waiting.
/// `None` when no backend is running, work is already running (the answer
/// cannot wait, so the caller takes its default), or `f` failed.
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

/// Runs the body of a GLib virtual function or signal handler: a host
/// callback GLib calls through an `extern "C"` trampoline that does not
/// catch, so a panic would abort the process whatever the panic policy
/// says. (Closures reach here through `callbacks::callback!`.) The host
/// gets `fallback()` (the virtual function's neutral answer), and the
/// action resolved before the body ran is applied to `window`, the window
/// whose widget or signal it is:
/// - `Terminate` (the policy, or `CloseWindow` for the primary or the last
///   window, or for a callback that cannot tell its window): the run ends;
/// - `CloseWindow`: that window closes from its own idle source, never
///   inside GTK's layout or paint, nor from a synchronous `post`'s drain,
///   and once however often it panics before then;
/// - `Continue`: nothing more.
///
/// A callback nested in another guarded entry applies that entry's action,
/// retargeted to its own window only when that window is not the primary
/// (the primary cannot close on its own): otherwise it ends the run. With
/// no backend running (a service's callback after the run, a D-Bus call
/// before it) a panic is contained: nothing is running to end.
pub(crate) fn guarded<R>(
    entry: &'static str,
    window: Option<WindowId>,
    fallback: impl FnOnce() -> R,
    f: impl FnOnce() -> R,
) -> R {
    let backend = current();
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

/// The action of a panic in a callback for `window` nested in an entry
/// that resolved `outer`.
fn nested_action(outer: PanicAction, window: Option<WindowId>) -> PanicAction {
    match (outer, window) {
        (PanicAction::CloseWindow(_), Some(window)) if window != WindowId::PRIMARY => {
            PanicAction::CloseWindow(window)
        }
        (PanicAction::CloseWindow(_), _) => PanicAction::Terminate,
        (action, _) => action,
    }
}

/// The running backend, if any.
pub(crate) fn current() -> Option<Rc<Backend>> {
    CURRENT.with(|current| current.borrow().clone())
}

impl Backend {
    /// Creates the backend for `application` and makes it this thread's
    /// current one.
    ///
    /// # Safety
    ///
    /// `application` must outlive the [`Running`] returned, which ends the
    /// backend's use of it as it drops: the caller keeps it on its stack
    /// inside the borrow.
    pub(crate) unsafe fn attach(application: &mut Application, embedded: bool) -> Running {
        // SAFETY: forwarded from this function's contract.
        let application = unsafe { HostRef::new(application) };
        let backend = Rc::new(Self {
            registry: RefCell::new(WindowRegistry::new(application, embedded)),
            queue: RefCell::new(VecDeque::new()),
            later: RefCell::new(VecDeque::new()),
            busy: Cell::new(false),
            drain_scheduled: Cell::new(false),
            finished: Cell::new(false),
            error: RefCell::new(None),
            main_loop: RefCell::new(None),
            generation: GENERATIONS.with(|last| {
                last.set(last.get() + 1);
                last.get()
            }),
            pending_closes: RefCell::new(std::collections::HashSet::new()),
            quitting: Cell::new(false),
        });
        CURRENT.with(|current| *current.borrow_mut() = Some(Rc::clone(&backend)));
        Running(backend)
    }

    /// Stops being the current backend and releases every window. After
    /// this, no callback can reach the application. Again, it does nothing:
    /// not even to another application that runs by then.
    pub(crate) fn detach(&self) {
        CURRENT.with(|current| {
            current.borrow_mut().take_if(|running| std::ptr::eq(&raw const **running, self))
        });
        self.finished.set(true);
        self.queue.borrow_mut().clear();
        self.later.borrow_mut().clear();
        super::rendering::controls::forget_typed();
        if let Ok(mut registry) = self.registry.try_borrow_mut() {
            registry.release_all();
        }
    }

    /// Runs the main loop until the application has no windows left.
    pub(crate) fn run_loop(&self) {
        if self.finished.get() {
            return;
        }
        let main_loop = glib::MainLoop::new(None, false);
        *self.main_loop.borrow_mut() = Some(main_loop.clone());
        main_loop.run();
        self.main_loop.borrow_mut().take();
    }

    /// Whether the application has finished (its last window closed, or a
    /// failure ended it).
    pub(crate) fn is_finished(&self) -> bool {
        self.finished.get()
    }

    /// Saves what a run that is over still has in memory. Posted work would
    /// be discarded.
    pub(crate) fn save_finished(&self) {
        if self.finished.get() && !self.busy.get() {
            self.enter(|registry| {
                super::lifecycle::flush(registry, "flushing the state of a run that is over");
            });
        }
    }

    /// The failure that ended the run, if one did.
    pub(crate) fn take_error(&self) -> Option<Error> {
        self.error.borrow_mut().take()
    }

    /// Whether the run has failed so far, and by an error that `is` this.
    pub(crate) fn failed(&self, is: impl FnOnce(&Error) -> bool) -> bool {
        self.error.borrow().as_ref().is_some_and(is)
    }

    /// Ends the run as the last window closing would (a scripted startup,
    /// `perf::ends_when_interactive`).
    pub(crate) fn quit(&self) {
        self.finish(None);
    }

    /// Ends the run, by `error` unless something had failed before.
    pub(crate) fn finish(&self, error: Option<Error>) {
        if let Some(error) = error {
            self.error.borrow_mut().get_or_insert(error);
        }
        self.finished.set(true);
        if let Some(main_loop) = self.main_loop.borrow().as_ref() {
            main_loop.quit();
        }
    }

    /// Runs `f` against the state, as the one piece of work running now.
    ///
    /// # Panics
    ///
    /// Panics if work is already running: every entry point goes through
    /// [`post`], which never nests.
    pub(crate) fn enter<R>(&self, f: impl FnOnce(&mut WindowRegistry) -> R) -> R {
        /// Also when `f` panics, which some callers let through to the host.
        struct Busy<'a>(&'a Cell<bool>);
        impl Drop for Busy<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        assert!(!self.busy.get(), "backend work never nests (see `gtk::backend`)");
        self.busy.set(true);
        let _busy = Busy(&self.busy);
        f(&mut self.registry.borrow_mut())
    }

    fn schedule_later(&self) {
        if self.drain_scheduled.replace(true) {
            return;
        }
        // Above GTK's redraw priority, so queued work is realized in the
        // frame that follows the input that caused it.
        glib::idle_add_local_full(
            glib::Priority::HIGH_IDLE,
            crate::gtk::callbacks::callback!(
                "drain idle",
                None,
                || glib::ControlFlow::Break,
                move || {
                    if let Some(backend) = current() {
                        backend.drain_scheduled.set(false);
                        let later = backend.later.take();
                        backend.queue.borrow_mut().extend(later);
                        backend.drain();
                    }
                    glib::ControlFlow::Break
                }
            ),
        );
    }

    /// Runs every queued item, each after what was typed before it, unless
    /// work is already running (which will drain the queue itself when it
    /// finishes).
    pub(crate) fn drain(&self) {
        if self.busy.get() {
            return;
        }
        loop {
            let typed = super::rendering::controls::next_typed();
            let Some(work) = typed.or_else(|| self.queue.borrow_mut().pop_front()) else { break };
            if self.finished.get() {
                // Nothing runs after the application ended; the queue is
                // discarded with the backend.
                continue;
            }
            self.run_work(work);
        }
    }

    /// Runs one item inside the panic boundary.
    fn run_work(&self, work: Work) {
        let window = match &work {
            Work::Event(window, _)
            | Work::Number(window, ..)
            | Work::Pump(window)
            | Work::Resume(window)
            | Work::Resized(window, _)
            | Work::PresentationChanged(window)
            | Work::CloseRequested(window)
            | Work::Destroyed(window)
            | Work::Key { window, .. }
            | Work::Composition { window, .. }
            | Work::Deletion { window, .. }
            | Work::FocusChanged(window)
            | Work::LongPress(window)
            | Work::Announce(window)
            | Work::Frame(window)
            | Work::ListScrolled(window)
            | Work::ClosePanicked(window)
            | Work::ScaleChanged(window)
            | Work::SurfaceAllocated(window, _) => Some(*window),
            Work::HostTraitsChanged | Work::PortalChanged | Work::Lifecycle(_) | Work::Call(_) => {
                None
            }
        };
        // `None` is a failure or a panic, which `guarded` recorded.
        self.guarded(window.unwrap_or(WindowId::PRIMARY), |registry| {
            registry.handle(work).map(|flow| (flow, ()))
        });
    }

    /// Runs `f` as one piece of work, inside the panic boundary, and applies
    /// the flow it returns. `None` when it failed or panicked.
    fn guarded<R>(
        &self,
        window: WindowId,
        f: impl FnOnce(&mut WindowRegistry) -> Result<(Flow, R), Error>,
    ) -> Option<R> {
        let action = self.action_for(Some(window));
        let contains = action != PanicAction::Terminate;
        let outer = ENTRY_ACTION.with(|slot| slot.replace(Some(action)));
        let outcome = rustnative_core::panic::guarded("GTK work", contains, || self.enter(f));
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

    /// What the panic policy does with a panic in a callback for `window`,
    /// resolved before the callback runs. A callback that cannot tell its
    /// window is contained only under `ReportAndContinue`: `CloseWindow`
    /// would not know what to close. Never panics, since it runs outside
    /// the catch it decides for: `Terminate` when the state cannot be read.
    fn action_for(&self, window: Option<WindowId>) -> PanicAction {
        let Ok(registry) = self.registry.try_borrow() else { return PanicAction::Terminate };
        if self.busy.get() {
            return PanicAction::Terminate;
        }
        registry.with_application(|application| match window {
            Some(window) => {
                let report = PanicReport { message: String::new(), window };
                application.handle_component_panic(&report)
            }
            None if application.panic_policy()
                == rustnative_core::PanicPolicy::ReportAndContinue =>
            {
                PanicAction::Continue
            }
            None => PanicAction::Terminate,
        })
    }

    /// This backend's generation on its thread (`callbacks`).
    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    /// Closes `window` after a panic in one of its callbacks, from its own
    /// idle source, once.
    fn close_after_panic(&self, window: WindowId) {
        if !self.pending_closes.borrow_mut().insert(window) {
            return;
        }
        glib::idle_add_local_once(super::callbacks::callback!(
            "close after a panic",
            None,
            || (),
            move || {
                if let Some(backend) = current() {
                    backend.pending_closes.borrow_mut().remove(&window);
                }
                post(Work::ClosePanicked(window));
            }
        ));
    }

    /// Applies the application's panic policy to a caught panic.
    fn panicked(&self, window: WindowId, message: String) {
        let report = PanicReport { message: message.clone(), window };
        let action = self.enter(|registry| {
            registry.with_application(|application| application.handle_component_panic(&report))
        });
        match action {
            PanicAction::Terminate => {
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
            // `Continue`, and any action a later core adds: the panic was
            // caught, which is what had to happen.
            _ => {}
        }
    }
}

/// What a piece of work leaves the backend to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    /// Keep running.
    Continue,
    /// The application has no windows left: end the loop.
    Finished,
}
