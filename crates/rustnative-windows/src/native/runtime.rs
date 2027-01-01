//! `Runtime` owns one top-level window's state; `WindowRegistry` owns every
//! `Runtime` for one `run_application` call and keeps native windows in sync
//! with `Application::window_ids()`.

use std::collections::HashMap;
use std::marker::PhantomData;

use rustnative_core::{Application, Clock as _, Event, NodeId, SystemClock, WindowId};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, PostMessageW, SW_SHOW, SetMenu, SetTimer, ShowWindow,
    USER_TIMER_MINIMUM, WM_CLOSE, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use super::animation::{self, AnimationState};
use super::context::HostRef;
use super::input::{self, InputState};
use super::lifecycle::StoredPlacement;
use super::menu::build_native_menu;
use super::rendering::Renderer;
use super::user_data::RuntimeSlot;
use super::util::{destroy_window, is_window, module_instance, post, wide};
use super::virtual_list;
use super::win32::{best_effort, ignored_by_contract, must_succeed};
use super::{WINDOW_CLASS_NAME, WM_FRAMEWORK_SCHEDULE};
use crate::Error;
use crate::error::NativeContext;

/// How far a window has come to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    Open,
    /// The application closed it, and it was posted a `WM_CLOSE`: it is no
    /// window of the application's any more, and still one of Windows'.
    Closing,
    /// It had its `WM_DESTROY`, which alone says so.
    Destroyed,
}

/// One top-level window's native state, plus the two upward references it
/// needs to drive the framework: the `Application` whose view it renders,
/// and the `WindowRegistry` it asks to reconcile the window set after every
/// dispatch.
///
/// Both upward references are [`HostRef`]s rather than bare `*mut`s, and
/// every dereference of either goes through `HostRef::with` — see
/// `native::context`'s module documentation for the lifetime argument that
/// makes those sound, stated there once instead of at each use.
pub(crate) struct Runtime {
    application: HostRef<Application>,
    pub(crate) window_id: WindowId,
    /// Set while this window is a dialog over another.
    pub(crate) over: Option<super::modal::Over>,
    pub(crate) renderer: Renderer,
    pub(crate) window: HWND,
    pub(crate) focused: Option<NodeId>,
    pub(crate) error: Option<Error>,
    registry: Option<HostRef<WindowRegistry>>,
    pub(crate) menu_commands: HashMap<u16, NodeId>,
    pub(crate) hovered: Option<NodeId>,
    pub(crate) pressed: Option<NodeId>,
    pub(crate) stage: Stage,
    /// Set while its owner tears the run down (`OwnedRegistry`): the
    /// window's destruction then ends nothing, as the run is over.
    pub(crate) tearing_down: bool,
    /// Whether this is the root of a tree embedded in a host's window
    /// (`EmbeddedRoot`): a child window whose destruction does not end
    /// the application and whose placement is the host's.
    pub(crate) embedded: bool,
    /// What was found stored of where the primary window was.
    pub(crate) stored_placement: StoredPlacement,
    /// Advanced-input bookkeeping (pointers, capture, IME, drag-and-drop,
    /// controllers) — see `native::input`.
    pub(crate) input: InputState,
    /// Running animations and the clock they are timed by — see
    /// `native::animation`.
    pub(crate) animation: AnimationState,
    /// The tray icon, on the primary window — see `native::surfaces`.
    pub(crate) tray: super::surfaces::Tray,
    /// Hears for a root in a host's window what top-level windows are told.
    pub(crate) ear: Option<super::ear::Ear>,
}

/// A window that is still there, whatever failed as it should have gone,
/// keeps no way to this: with an empty slot it answers Windows by itself.
impl Drop for Runtime {
    fn drop(&mut self) {
        let this: *mut Self = self;
        if RuntimeSlot::get(self.window) == this {
            // SAFETY: a live window of this crate's class, whose slot has this
            // runtime, so one of this thread; null is always valid there.
            unsafe { RuntimeSlot::set(self.window, std::ptr::null_mut()) };
        }
    }
}

impl Runtime {
    /// Whether the application's panic policy keeps it running after a
    /// panic in `runtime`'s window — asked by `message_loop::guarded`
    /// before a callback runs, so crash capture records the panic as what
    /// it is (L3-F6). `false` for a window with no runtime: with no
    /// application to consult, a panic ends the loop.
    ///
    /// The borrow ends before the callback takes its own.
    ///
    /// Also `false` when a callback further up already holds the state (a
    /// callback with no guarded caller to inherit from): the application
    /// cannot be asked then, and a panic nobody contained ends the run.
    pub(crate) fn contains_panics(hwnd: HWND) -> bool {
        super::context::with_runtime(super::context::root_window(hwnd), |runtime| {
            let report =
                rustnative_core::PanicReport { message: String::new(), window: runtime.window_id };
            runtime.with_application(|application| application.handle_component_panic(&report))
                != rustnative_core::PanicAction::Terminate
        })
        .unwrap_or(false)
    }

    /// Runs `f` against the `Application` this window renders.
    ///
    /// Every use of the application from a `Runtime` funnels through here
    /// so the borrow is narrow by construction: `f` reads or mutates what it
    /// needs and returns, rather than holding a reference across a nested
    /// Win32 dispatch that could resolve the same `Application` again.
    pub(crate) fn with_application<R>(&self, f: impl FnOnce(&mut Application) -> R) -> R {
        // SAFETY: `self.application` was built from the `&mut Application`
        // `WindowsPlatform::run` holds for the whole message loop (point 1
        // of `native::context`'s module docs). No other borrow is live:
        // this method never calls itself, and each call site keeps `f`
        // free of further application access — see that module's contract
        // on `HostRef::with`.
        unsafe { self.application.with(f) }
    }

    pub(crate) fn render(&mut self) -> Result<(), Error> {
        let Some((tree, theme, direction)) = self.with_application(|application| {
            application.view_for(self.window_id).map(|tree| {
                (tree, application.theme().clone(), application.layout_direction(self.window_id))
            })
        }) else {
            return Ok(());
        };
        let (host, locale) = self.with_application(|application| {
            use rustnative_core::environment::keys;
            let host = super::rendering::styling::HostSettings {
                high_contrast: application.environment_for(self.window_id, &keys::CONTRAST)
                    == rustnative_core::Contrast::High,
                text_scale: application.environment_for(self.window_id, &keys::TEXT_SCALE).get(),
            };
            (host, application.environment_for(self.window_id, &keys::LOCALE))
        });
        if self.renderer.interrupted() {
            self.renderer.start_over();
        }
        self.renderer.set_host_settings(host, locale);
        let direction_changed = self.renderer.direction.set_base(direction);
        self.renderer.render(&tree, self.window, &theme)?;
        if direction_changed {
            // Nothing in the tree moved, but every position that inherits it
            // now reads from the other edge.
            self.renderer.relayout(self.window);
        }
        if self.report_container_sizes() {
            // A component chose a different arrangement for the space its
            // container was given; realize that once. A second change would
            // mean a layout that oscillates between classes, and waits for
            // the next render rather than looping here.
            let refreshed =
                self.with_application(|application| application.view_for(self.window_id));
            if let Some(tree) = refreshed {
                self.renderer.render(&tree, self.window, &theme)?;
            }
        }
        input::after_render(self);
        animation::after_render(self);
        // A render can change how many items a list has, or how large they
        // measured, either of which moves the window of items it needs.
        virtual_list::after_render(self);
        if self.renderer.take_keyboard_moved()
            && self.with_application(|application| application.end_composition(self.window_id))
        {
            self.finish_application_change(true)?;
        }
        self.report_surface_changes();
        // What a render asked of the tray, jump list, or taskbar.
        super::surfaces::apply(self);
        super::inspect::sync_overlay(self);
        // The input-latency budget measures to here: the change realized.
        rustnative_core::perf::realized();
        Ok(())
    }

    /// Reports the laid-out sizes of nodes a component decides by. Returns
    /// whether the application re-rendered as a result.
    fn report_container_sizes(&mut self) -> bool {
        let window = self.window_id;
        let watched = self.with_application(|application| application.watched_nodes(window));
        if watched.is_empty() {
            return false;
        }
        let sizes: Vec<_> = watched
            .into_iter()
            .filter_map(|node| self.renderer.layout_size(node).map(|size| (node, size)))
            .collect();
        self.with_application(|application| application.report_sizes(window, sizes))
    }

    pub(crate) fn relayout(&mut self) {
        self.renderer.relayout(self.window);
        if self.report_container_sizes() {
            // The new size moved a container across a class boundary.
            let rendered = self.render();
            super::win32::best_effort(
                rendered.is_ok(),
                "render(container size)",
                "the previous arrangement stays until the next render",
            );
        }
        // Layout is where a node's position and size change, so it is
        // where their transitions begin.
        animation::after_render(self);
        // A resized window shows a different number of items.
        virtual_list::after_render(self);
        self.report_surface_changes();
        // What a render asked of the tray, jump list, or taskbar.
        super::surfaces::apply(self);
        super::inspect::sync_overlay(self);
    }

    /// Tells components their native surfaces changed size.
    ///
    /// Taken before any is dispatched, so a render caused by answering one
    /// (which lays out, and could find more) reports what it finds itself
    /// rather than this loop reporting it twice.
    pub(crate) fn report_surface_changes(&mut self) {
        for change in self.renderer.take_surface_changes() {
            let event = Event::SurfaceResized {
                target: change.node,
                surface: change.surface,
                size: change.size,
                scale_factor: change.scale_factor,
            };
            if !self.dispatch_or_quit(event) {
                return;
            }
        }
    }

    /// [`Runtime::dispatch`], with this backend's uniform failure handling:
    /// a native error is recorded on the runtime and the message loop is
    /// asked to quit, and the return value says whether the caller should
    /// keep going.
    ///
    /// Every `WNDPROC` arm that dispatches an event needs exactly this, and
    /// each used to spell it out — an `if let Err`, an assignment to
    /// `runtime.error`, and its own `unsafe { PostQuitMessage(1) }` with its
    /// own SAFETY comment. Nine copies of a shutdown path is nine chances
    /// for one of them to drift, so it lives here once instead.
    ///
    /// The error is *stored* rather than returned because a `WNDPROC` cannot
    /// propagate one: it must return an `LRESULT` to Win32. `run_application`
    /// collects `Runtime::error` after the loop exits and surfaces it as the
    /// failure of `Platform::run`.
    pub(crate) fn dispatch_or_quit(&mut self, event: Event) -> bool {
        match self.dispatch(event) {
            Ok(()) => true,
            Err(error) => {
                self.error = Some(error);
                // SAFETY: `PostQuitMessage` takes a plain exit-code integer
                // and no pointer arguments; it only queues `WM_QUIT` so the
                // loop unwinds through its ordinary exit path.
                super::embed::request_quit(1);
                false
            }
        }
    }

    pub(crate) fn dispatch(&mut self, event: Event) -> Result<(), Error> {
        let handled = self
            .with_application(|application| application.dispatch_to_window(self.window_id, event));

        self.finish_application_change(handled)
    }

    /// Everything that follows a change the application made in answer to
    /// input — an event, a command, a shortcut.
    pub(crate) fn finish_application_change(&mut self, handled: bool) -> Result<(), Error> {
        // ComponentTree::dispatch updates component state and rebuilds the
        // framework tree. Reconcile that new tree back into native controls
        // immediately so the visible UI stays in sync with Rust state.
        if handled {
            self.render()?;
        }
        self.apply_input_requests();
        super::surfaces::apply(self);
        self.schedule_deferred();

        // A component may have queued a window-open or window-close
        // request while handling that event (see `ComponentContext::windows`).
        // Pick up any resulting change to the application's window set,
        // once this dispatch's borrow has ended.
        self.request_window_sync();
        Ok(())
    }

    /// The pump the window's resume queued (`resume_tasks`): reports the
    /// resume run, so the scheduler may queue the next, then pumps (R2).
    pub(crate) fn resume(&mut self) -> Result<(), Error> {
        let window = self.window_id;
        self.with_application(|application| application.resume_fired_for(window));
        self.pump_tasks()
    }

    pub(crate) fn pump_tasks(&mut self) -> Result<(), Error> {
        // An inspector's requests wake the loop the same way (`PLAN.md`
        // Milestone 44); an answered edit or overlay change is realized
        // like a task's result.
        let inspected = super::inspect::poll(self);
        // The pump holds this window's wakes back and, if tasks are still
        // ready at its end, resumes through `resume_tasks` (L3-F22).
        let pumped =
            self.with_application(|application| application.pump_tasks_for(self.window_id));
        if pumped || inspected {
            self.render()?;
        }
        // Deferrable work only while no input waits (`PLAN.md` Milestone
        // 54): one budgeted slice, then back to the queue.
        if !input_pending()
            && self.with_application(|application| application.pump_deferred_for(self.window_id))
        {
            self.render()?;
        }
        self.schedule_deferred();
        self.apply_input_requests();
        super::surfaces::apply(self);
        self.request_window_sync();
        Ok(())
    }

    /// Asks for another pump while deferrable work remains, through the
    /// window's one resume (`resume_tasks`, behind waiting input and paint),
    /// so it never queues a second continuation beside one already queued
    /// for ready tasks (R2).
    fn schedule_deferred(&self) {
        let window = self.window_id;
        self.with_application(|application| application.request_deferred_pump_for(window));
    }

    /// Applies the pointer-capture, drag-feedback, and animation requests
    /// components queued while handling the dispatch or task pump that just
    /// finished.
    fn apply_input_requests(&mut self) {
        let window = self.window_id;
        let requests = self.with_application(|application| application.take_input_requests(window));
        if !requests.is_empty() {
            input::apply_requests(self, requests);
        }
        let animations =
            self.with_application(|application| application.take_animation_requests(window));
        if !animations.is_empty() {
            animation::apply_requests(self, animations);
        }
    }

    /// Asks for the window set to be reconciled with the application's —
    /// windows opened or closed since the last sync (see
    /// `WindowRegistry::sync`) — once no runtime is borrowed.
    ///
    /// `WindowRegistry::sync` walks every runtime, this one included, so it
    /// must not run while `self` is borrowed (a second `&mut Runtime`;
    /// L6-F21). Called inside a hold, as always, it is postponed work that
    /// runs when the hold ends ([`super::context::when_free`]).
    ///
    /// Normally reached at the tail of `dispatch`/`pump_tasks`. The panic
    /// boundary asks too (see `message_loop::poison_runtime_and_quit`),
    /// because a panic unwinds past that tail: the `CloseWindow` policy asks
    /// the application to close a window, and without a sync nothing would
    /// ever act on it.
    pub(crate) fn request_window_sync(&self) {
        let Some(registry) = self.registry else {
            return;
        };
        super::context::when_free("sync_windows", self.window, move || sync_registry(registry));
    }
}

/// Runs `f` against a run's registry with no runtime borrowed; `None` while
/// a callback holds the framework's state.
fn with_registry<R>(
    registry: HostRef<WindowRegistry>,
    f: impl FnOnce(&mut WindowRegistry) -> R,
) -> Option<R> {
    // SAFETY: `registry` was built from the `&mut WindowRegistry`
    // `run_application` (or a guest loop, or the harness) owns for the whole
    // run (point 2 of `native::context`'s module docs), and postponed work
    // is discarded before the registry is dropped. The hold below makes this
    // the only borrow of the framework's state: no `Runtime` is borrowed
    // while it runs, and the windows it creates have their messages
    // postponed until it ends.
    super::context::exclusive(|| unsafe { registry.with(f) })
}

/// Reconciles the registry's windows with the application's, with no
/// runtime borrowed. A failure is recorded on the registry, where
/// `run_application` (and `ExternalLoop::error`) collect it, and ends the
/// run.
pub(super) fn sync_registry(registry: HostRef<WindowRegistry>) {
    let _ = with_registry(registry, |registry| {
        if let Err(error) = registry.sync() {
            registry.error.get_or_insert(error);
            super::embed::request_quit(1);
        }
    });
}

/// Ends what the window of `runtime` holds as a dialog, as it goes, and hands
/// on what that remembered to the dialogs that remember the window itself. (No
/// runtime is borrowed by the caller.)
pub(super) fn let_go(runtime: super::context::RuntimeRef) -> Option<super::modal::Over> {
    let (registry, id) = runtime.with(|runtime| (runtime.registry, runtime.window_id))?;
    with_registry(registry?, |registry| {
        let over = registry.runtimes.get_mut(&id)?.over.take()?;
        for other in registry.runtimes.values_mut().filter_map(|other| other.over.as_mut()) {
            other.hand_on(id, &over);
        }
        Some(over)
    })?
}

/// The windows of the application `hwnd` is one of, itself included: the
/// primary first, and the rest in the order they were opened. None while a
/// callback holds the framework's state.
pub(super) fn windows_beside(hwnd: HWND) -> Vec<HWND> {
    let registry = super::context::with_runtime(hwnd, |runtime| runtime.registry).flatten();
    let windows = registry.and_then(|registry| {
        with_registry(registry, |registry| {
            let windows = registry.runtimes.iter().map(|(id, runtime)| (*id, runtime.window));
            windows.filter(|(_, window)| is_window(*window)).collect::<Vec<_>>()
        })
    });
    let mut windows = windows.unwrap_or_default();
    windows.sort_unstable_by_key(|(id, _)| (*id != WindowId::PRIMARY, *id));
    windows.into_iter().map(|(_, window)| window).collect()
}

/// Owns every top-level `Runtime` for one `run_application` call and
/// keeps their native windows in sync with `Application::window_ids()`
/// as components open and close windows at runtime.
///
/// Runtimes are intentionally never removed from `runtimes` while the
/// message loop is running, even after their native window is destroyed:
/// a `Runtime` can be mid-dispatch (and so borrowed by a caller further
/// up the call stack) at the exact moment its own window is asked to
/// close, and removing it from this map would drop — and free — memory
/// that caller still holds a reference to. Instead, closing a window
/// posts it a `WM_CLOSE` (see `sync`) and lets its own, already-correct
/// `WM_CLOSE`/`WM_DESTROY` handling in `window_proc` tear it down on a
/// later, unnested turn of the message loop. Every `Runtime` is finally
/// dropped when `run_application` returns, which first destroys every window
/// that has not come to its `WM_DESTROY` yet, one asked to close included
/// (`OwnedRegistry`).
pub(crate) struct WindowRegistry {
    application: HostRef<Application>,
    pub(crate) runtimes: HashMap<WindowId, Box<Runtime>>,
    // Reentrancy guard, belt-and-braces alongside registering in
    // `runtimes` as early as possible in `create_window`: covers the
    // (believed unreachable without `WS_VISIBLE`, but unverified on a
    // real Windows compiler — see BUILD_STATUS.md) case where a native
    // message is delivered synchronously even earlier than that, from
    // inside `CreateWindowExW` itself.
    creating: std::collections::HashSet<WindowId>,
    /// The host window the primary window is created inside, or null for
    /// an ordinary top-level application (`EmbeddedRoot`).
    pub(crate) embed_parent: HWND,
    /// The first failure reconciling the window set, which no runtime was
    /// there to record (`sync_registry`).
    pub(crate) error: Option<Error>,
    /// Has the application save what it persisted.
    pub(crate) save_timer: super::save_timer::SaveTimer,
    /// The one pointer to this registry (`OwnedRegistry`), which every
    /// `Runtime` it creates keeps a copy of.
    this: Option<HostRef<WindowRegistry>>,
}

impl WindowRegistry {
    /// Borrows the `Application` for the whole message loop.
    ///
    /// # Safety
    ///
    /// `application` must outlive this registry, every `Runtime` it
    /// creates, and the message loop those run under — point 1 of
    /// `native::context`'s module documentation, which
    /// `native::app::run_application` upholds by construction.
    pub(crate) unsafe fn new(application: &mut Application) -> Self {
        Self {
            // SAFETY: forwarded from this function's own contract, just
            // above.
            application: unsafe { HostRef::new(application) },
            runtimes: HashMap::new(),
            creating: std::collections::HashSet::new(),
            embed_parent: std::ptr::null_mut(),
            error: None,
            save_timer: super::save_timer::SaveTimer::default(),
            this: None,
        }
    }

    /// Runs `f` against the borrowed `Application`. See
    /// [`Runtime::with_application`], which this mirrors for the registry's
    /// own copy of the same reference.
    fn with_application<R>(&self, f: impl FnOnce(&mut Application) -> R) -> R {
        // SAFETY: `self.application` is the same borrow every `Runtime`
        // this registry creates also holds, established by `new`'s
        // contract. Access is narrow and non-reentrant for the same reason
        // documented on `Runtime::with_application`.
        unsafe { self.application.with(f) }
    }

    pub(crate) fn sync(&mut self) -> Result<(), Error> {
        // It walks every runtime, so none may be borrowed while it runs.
        debug_assert!(
            !super::context::runtime_held(),
            "the window set was reconciled while a runtime was borrowed"
        );
        let desired = self.with_application(|application| application.window_ids());

        for (id, runtime) in &mut self.runtimes {
            if runtime.stage != Stage::Open || desired.contains(id) {
                continue;
            }
            // Deferred: see the type-level doc comment on why this must
            // not destroy the window inline.
            runtime.stage = Stage::Closing;
            let posted = post(runtime.window, WM_CLOSE);
            // Best effort rather than fatal: the only documented reason
            // this fails for a live window is the target thread's message
            // queue being full, and the window is already marked
            // `Closing`, so the next `sync` simply skips it. Refusing to
            // open the *other* windows in `desired` below because one
            // close request could not be queued would be a worse outcome
            // than a window that lingers a moment longer.
            best_effort(posted, "PostMessageW(WM_CLOSE)", "the window is already marked closed");
        }

        for id in desired {
            if !self.runtimes.contains_key(&id) && !self.creating.contains(&id) {
                self.create_window(id)?;
            }
        }
        // Here because everything the application does ends in a sync: a
        // component may ask from a task's message, a timer's or a service's
        // as well as from input (review A2).
        if self.with_application(Application::take_quit_request) {
            super::inspect::close_primary();
        }
        // For the same reason, and so that a window that closed takes no
        // timer with it.
        let next =
            self.with_application(|application| application.save_when_due(SystemClock.now()));
        let window = self.runtimes.values().find(|runtime| runtime.stage == Stage::Open);
        let window = window.map_or(std::ptr::null_mut(), |runtime| runtime.window);
        if let Some(this) = self.this {
            self.save_timer.set(next, this, window);
        }
        Ok(())
    }

    fn create_window(&mut self, id: WindowId) -> Result<(), Error> {
        // See the field doc comment on `creating`: this, together with
        // registering in `runtimes` as early as possible below, is what
        // stops a window from being created twice — which without this
        // guard is not a cosmetic bug but unbounded native window
        // creation, since each spurious window creation is itself
        // exactly the kind of event that triggers another `sync()`.
        if !self.creating.insert(id) {
            return Ok(());
        }
        let result = self.create_window_once(id);
        self.creating.remove(&id);
        result
    }

    #[allow(
        clippy::expect_used,
        reason = "both sites read back state this same \n    /// function established a few lines earlier — the runtime it just inserted into \n    /// `self.runtimes`, and the scheduler `Application` creates with every window. \n    /// Neither is reachable from application input, so there is nothing for a `Result` \n    /// to hand back to"
    )]
    fn create_window_once(&mut self, id: WindowId) -> Result<(), Error> {
        let Some((title, size, menu, modal_parent)) = self.with_application(|application| {
            application.window_for(id).map(|definition| {
                (
                    wide(definition.title()),
                    definition.size(),
                    definition.menu().cloned(),
                    application
                        .window_state(id)
                        .and_then(rustnative_core::WindowState::modal_parent),
                )
            })
        }) else {
            return Ok(());
        };
        // Resolved after the application borrow ends rather than inside it:
        // the owner HWND comes from `self.runtimes`, and reading `self`
        // inside a closure that already borrows `self.application` would
        // need a second borrow of `self` for no benefit.
        let owner = modal_parent
            .and_then(|parent_id| self.runtimes.get(&parent_id))
            // One whose parent has closed opens without a parent.
            .filter(|parent| parent.stage == Stage::Open)
            .map_or(std::ptr::null_mut(), |runtime| runtime.window);
        // Where the person is, while the new window cannot have them yet.
        let before = super::modal::Before::now(|hwnd| {
            let mut open =
                self.runtimes.values().filter(|runtime| runtime.stage != Stage::Destroyed);
            open.find(|runtime| runtime.window == hwnd).map(|runtime| runtime.window_id)
        });
        // The primary window of an embedded application is a child of the
        // host's window (`EmbeddedRoot`), not a top-level window.
        let embedded = id == WindowId::PRIMARY && !self.embed_parent.is_null();
        let (style, x, y, parent) = if embedded {
            (WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN, 0, 0, self.embed_parent)
        } else {
            (WS_OVERLAPPEDWINDOW, CW_USEDEFAULT, CW_USEDEFAULT, owner)
        };

        // The pointer every access to the registry goes through, so the
        // runtime's copy and this `&mut self` (itself made from it) never
        // stand for two different paths to the registry.
        let registry = self.this;
        let mut runtime = Box::new(Runtime {
            application: self.application,
            window_id: id,
            over: None,
            renderer: Renderer::new(),
            window: std::ptr::null_mut(),
            focused: None,
            error: None,
            registry,
            menu_commands: HashMap::new(),
            hovered: None,
            pressed: None,
            stage: Stage::Open,
            tearing_down: false,
            embedded,
            stored_placement: StoredPlacement::Known,
            input: InputState::default(),
            animation: AnimationState::default(),
            tray: super::surfaces::Tray::default(),
            ear: None,
        });

        let runtime_ptr: *mut Runtime = &raw mut *runtime;
        // Window dimensions are always small, positive values in
        // practice (no real window is anywhere near `i32::MAX` wide or
        // tall); `Size`'s fields are `u32` only because layout
        // dimensions are never negative, not because they can exceed
        // `i32`'s range.
        #[expect(
            clippy::cast_possible_wrap,
            reason = "window dimensions are far below `i32::MAX`; `Size` is unsigned only because they are never negative"
        )]
        let (width, height) = (size.width as i32, size.height as i32);
        // The window's size is logical; it opens at the system's DPI (the
        // primary monitor's), and WM_DPICHANGED resizes it if it lands on
        // a monitor of another (`native::dpi`).
        let dpi = super::dpi::system_dpi();
        let (width, height) =
            (super::dpi::to_device(width, dpi), super::dpi::to_device(height, dpi));
        // SAFETY: `wide(WINDOW_CLASS_NAME)` names the top-level window
        // class `register_window_classes` registers before any window
        // is created; its `Vec<u16>` is a temporary whose lifetime
        // Rust extends to the end of this statement, so the pointer
        // stays valid for the whole call; `title` is a NUL-terminated
        // wide buffer kept alive independently for the duration of this
        // call; `owner`, if non-null, is a live HWND from this
        // registry's own `runtimes`; `runtime_ptr` is later read back,
        // unchanged, from `WM_NCCREATE`'s `lpCreateParams` (see
        // `window_proc`'s `WM_NCCREATE` arm) and remains a valid
        // `*mut Runtime` for the window's whole lifetime since
        // `runtime` (boxed) is inserted into `self.runtimes`
        // immediately below and never moved out; a null return (checked
        // below) is `CreateWindowExW`'s documented failure signal.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                wide(WINDOW_CLASS_NAME).as_ptr(),
                title.as_ptr(),
                style,
                x,
                y,
                width,
                height,
                parent,
                std::ptr::null_mut(),
                module_instance(),
                runtime_ptr.cast(),
            )
        };
        if hwnd.is_null() {
            return Err(Error::windows_api_in(
                "CreateWindowExW(top-level)",
                NativeContext::none().with_window(id),
            ));
        }
        runtime.window = hwnd;
        // Published before any further native call for the same reason
        // `self.runtimes.insert` below is: so a dialog request naming this
        // window as an owner (see `FileDialogRequest::owner`) can resolve
        // it as soon as the window exists, without a race against the
        // rest of this function's setup work.
        super::window_handles::set(id, hwnd);

        // Register *before* any further native call. `CreateWindowExW`
        // above (and `ShowWindow` below) can synchronously deliver
        // messages — WM_SIZE in particular — to this window's own
        // `window_proc` before this function returns. Those handlers
        // dispatch through `Runtime::dispatch`, which calls back into
        // `sync()` on every dispatch (see its doc comment). If this
        // window were not yet in `self.runtimes` at that point, `sync()`
        // would see it as still missing from the native registry and
        // recurse into `create_window` for the same `WindowId` — which
        // creates *another* real native window, which can trigger the
        // same synchronous message, forever. This is not a hypothetical:
        // it is exactly what an earlier version of this function did.
        self.runtimes.insert(id, runtime);
        let runtime =
            self.runtimes.get_mut(&id).expect("just inserted this window's runtime above");

        if embedded {
            runtime.ear = Some(super::ear::Ear::of(hwnd)?);
        }
        if let (Some(menu), false) = (&menu, embedded) {
            // The menu builder does not know which window it is building
            // for, so name it here — see `Error::or_context`.
            let built = build_native_menu(menu)
                .map_err(|error| error.or_context(NativeContext::none().with_window(id)))?;
            // SAFETY: `hwnd` was just checked non-null above and is a
            // live top-level HWND; `built.handle()` is a live `HMENU` just
            // constructed by `build_native_menu`, not yet attached to
            // any window.
            let attached = unsafe { SetMenu(hwnd, built.handle()) } != 0;
            // Must succeed: on failure `built` is dropped here, and its
            // `OwnedMenu` guard destroys the menu, so returning leaves no
            // leak — but continuing would leave a window whose menu items
            // are in `menu_commands` yet unreachable from any native menu.
            must_succeed(attached, "SetMenu").map_err(|error| {
                error.or_context(NativeContext::none().with_window(id).with_handle(hwnd as usize))
            })?;
            let (_, commands) = built.into_attached();
            runtime.menu_commands = commands;
        }

        // Drops and clipboard-change notifications are registered before
        // the first render, so a window is never briefly shown without them.
        input::drop_target::register(runtime);
        input::clipboard::listen(runtime);
        animation::sync_motion_preference(runtime);

        let wake_target = hwnd as usize;
        // Woken from anywhere: a posted message. Resumed after a pump that
        // left tasks ready: behind waiting input and paint (`resume_tasks`).
        // A pump also stops repeating passes once input or paint waits.
        let host = rustnative_core::HostWake::new(
            move || post_schedule(wake_target),
            move || resume_tasks(wake_target),
        )
        .with_input_check(|| queue_has(QS_INPUT | QS_PAINT));
        runtime.with_application(|application| {
            application
                .scheduler_for(id)
                .expect("framework window must own a scheduler")
                .set_host(host);
        });

        runtime
            .render()
            .map_err(|error| error.or_context(NativeContext::none().with_window(id)))?;
        // A primary window that was open last run comes back where it was
        // (which also shows it); otherwise it opens at the default place.
        if !embedded && !super::lifecycle::restore_placement(runtime) {
            // SAFETY: `hwnd` was checked non-null above and is a live,
            // just-created top-level HWND.
            //
            // `ShowWindow` returns whether the window was *previously*
            // visible, not whether the call worked, so there is no status
            // here to check.
            ignored_by_contract(unsafe { ShowWindow(hwnd, SW_SHOW) });
        }
        if !owner.is_null() {
            runtime.over = Some(super::modal::Over::window(owner, before));
        }

        Ok(())
    }
}

use windows_sys::Win32::UI::WindowsAndMessaging::{QS_INPUT, QS_PAINT};

/// Whether keyboard or mouse input is waiting in this thread's queue.
fn input_pending() -> bool {
    queue_has(QS_INPUT)
}

/// Whether messages of the `kinds` (`QS_*`) wait in this thread's queue.
fn queue_has(kinds: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetQueueStatus;
    // SAFETY: a plain query of this thread's queue.
    let status = unsafe { GetQueueStatus(kinds) };
    status >> 16 != 0
}

/// Posts `WM_FRAMEWORK_SCHEDULE` to `window` (an HWND as an integer, so a
/// waker on another thread can hold it), asking it to pump its tasks.
fn post_schedule(window: usize) {
    post_framework_schedule(window, 0);
}

/// Posts `WM_FRAMEWORK_SCHEDULE` with `kind` as its `wParam` (0 for a wake,
/// `SCHEDULE_RESUME` for the resume). Returns whether it was queued.
fn post_framework_schedule(window: usize, kind: usize) -> bool {
    // SAFETY: `window` is an HWND captured as a plain integer. If the
    // window still exists it is a valid target; if it has since been
    // destroyed `PostMessageW` simply fails (a stale HWND is a
    // documented-safe, non-crashing input, never reused by Windows for an
    // unrelated live window within a single process's lifetime in a way
    // that would matter here).
    //
    // A failed post means the window's message queue is full or the window
    // is gone; either way the wake is best effort, and the next real
    // message or dispatch pumps the same tasks.
    unsafe { PostMessageW(window as HWND, WM_FRAMEWORK_SCHEDULE, kind, 0) != 0 }
}

/// `SetTimer` id for the pump of ready tasks behind waiting input and paint
/// (`resume_tasks`).
pub(crate) const TASKS_TIMER_ID: usize = 0x4652_0004;

/// Queues the next pump of `window`'s ready tasks behind the input and
/// paint already waiting: the window's resume ([`rustnative_core::HostWake`]),
/// called on its thread at the end of a pump.
///
/// A posted message is retrieved before input and paint, so it is used
/// only while neither waits; otherwise a timer, which Windows delivers once
/// neither waits. The pump itself spends a few milliseconds before it
/// gets here, so an idle machine is not paced by the timer's tick (M6).
///
/// The scheduler keeps one resume outstanding (R2): the posted message
/// carries `SCHEDULE_RESUME` and the timer is the resume's own, so the pump
/// either starts reports it (`Runtime::resume`). When the first choice
/// fails the other is tried (S1): a full queue (10,000 messages) refuses
/// the post, but a timer takes no place in it. Only when both fail (a
/// destroyed window, whose scheduler goes with it, or no USER resources
/// left) is the resume refused, and the scheduler then frees its slot and
/// wakes the window.
fn resume_tasks(window: usize) -> rustnative_core::Resumed {
    // The timer first while input or paint waits, the post first otherwise.
    let timer_first = queue_has(QS_INPUT | QS_PAINT);
    let queued = (timer_first && arm_tasks_timer(window))
        || post_framework_schedule(window, super::SCHEDULE_RESUME)
        || (!timer_first && arm_tasks_timer(window));
    if queued { rustnative_core::Resumed::Queued } else { rustnative_core::Resumed::Refused }
}

/// Arms the window's tasks timer (`TASKS_TIMER_ID`); whether it was armed.
fn arm_tasks_timer(window: usize) -> bool {
    // SAFETY: called on the window's own thread at the end of its pump;
    // a window destroyed meanwhile makes `SetTimer` fail.
    unsafe { SetTimer(window as HWND, TASKS_TIMER_ID, USER_TIMER_MINIMUM, None) != 0 }
}

/// Owns a run's `WindowRegistry` (`run_application`, a guest loop, the test
/// harness) and is the only path to it.
///
/// Every access, the owner's own included, goes through the one pointer
/// the runtimes keep copies of (`HostRef::from_box`), inside the one entry
/// to the framework's state. Dropping it tears the run down whatever ended
/// it, a failed start included: every window still open is destroyed while
/// its runtime still exists, so no window is left with a slot pointing at
/// freed memory, and work postponed for those windows is discarded.
pub(crate) struct OwnedRegistry {
    registry: HostRef<WindowRegistry>,
    /// Whether [`Self::with`] ever ran, so whether windows may exist: a
    /// start refused because a callback holds the state created none.
    started: std::cell::Cell<bool>,
}

impl OwnedRegistry {
    /// Borrows `application` for the run, as [`WindowRegistry::new`].
    ///
    /// # Safety
    ///
    /// As [`WindowRegistry::new`]: `application` must outlive the returned
    /// value, and must not be used while it lives.
    pub(crate) unsafe fn new(application: &mut Application, embed_parent: HWND) -> Self {
        // SAFETY: `WindowRegistry::new`'s contract is this function's; the
        // registry was just made, so nothing else can reach it yet.
        unsafe {
            let registry = HostRef::from_box(Box::new(WindowRegistry::new(application)));
            registry.with(|this| {
                this.this = Some(registry);
                this.embed_parent = embed_parent;
            });
            Self { registry, started: std::cell::Cell::new(false) }
        }
    }

    /// Runs `f` against the registry through the one entry: `None` when a
    /// callback holds the framework's state.
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut WindowRegistry) -> R) -> Option<R> {
        // SAFETY: the registry lives until `self` is dropped, and inside
        // `exclusive` nothing else borrows it.
        super::context::exclusive(|| unsafe {
            self.started.set(true);
            self.registry.with(f)
        })
    }

    /// Answers `f` from a shared view of the registry, or `None` when a
    /// callback holds the framework's state.
    ///
    /// The view is lent to `f` only: what `f` returns cannot borrow it
    /// (its type is chosen before the view exists), so every answer is
    /// owned or `Copy`. A borrow handed out instead would outlive the read,
    /// and any synchronous dispatch after it (a `SetWindowPos`, a host's
    /// `SendMessageW`) could replace what it points at (re-review 2,
    /// finding 1).
    pub(crate) fn get<R>(&self, f: impl FnOnce(&WindowRegistry) -> R) -> Option<R> {
        // SAFETY: the registry lives until `self` is dropped. Inside
        // `reading` this thread holds the state, so no callback holds a
        // `&mut` to the registry while `f` runs, and a dispatch `f` caused
        // would be postponed rather than reach it; the view cannot outlive
        // `f` (above), so it never outlives the read.
        super::context::reading(|| f(unsafe { &*self.registry.as_ptr() }))
    }
}

/// An application whose windows are up, whoever drives the loop:
/// `run_application`, a host (`ExternalLoop`), or a host that lends a window
/// (`EmbeddedRoot`). There is one way in ([`Self::start`]) and one way out,
/// dropping it or [`Self::end`]: its windows go, and then the application is
/// told that it ends and its state is written (L3-F4), on a panic too.
pub(crate) struct Run<'a> {
    // Dropped first: the windows go before the application is told.
    pub(crate) registry: OwnedRegistry,
    ending: Ending<'a>,
}

impl<'a> Run<'a> {
    /// Brings `application`'s windows up, inside `embed_parent` when that is
    /// not null. One that does not start is not told that it ends.
    ///
    /// # Errors
    ///
    /// A window could not be made, or the thread is inside one of this
    /// backend's callbacks ([`Error::Reentered`]).
    pub(crate) fn start(
        application: &'a mut Application,
        embed_parent: HWND,
    ) -> Result<Self, Error> {
        // The panic policy is read before the registry takes the borrow.
        let contains = super::message_loop::start_contains(application);
        // SAFETY: `application` is borrowed for `'a`, which the returned
        // value cannot outlive, and nothing but the registry, its runtimes
        // and `Ending` uses it until then: point 1 of `native::context`'s
        // module documentation. Whoever is lent a `Run`, or what holds one,
        // is lent it by reference and cannot forget it.
        let registry = unsafe { OwnedRegistry::new(application, embed_parent) };
        // Through the one entry, under the panic guard: a window's creation
        // sends it messages, and those are postponed rather than run under
        // this borrow. On failure `registry` is dropped, which destroys what
        // was created and discards what was postponed for it.
        super::message_loop::start(contains, &registry)?;
        let application = registry.with(|registry| registry.application).ok_or(Error::Reentered)?;
        Ok(Self { registry, ending: Ending { application, told: false, _borrowed: PhantomData } })
    }

    /// Ends it now, for one who can tell what became of that. `failed` says
    /// whether a panic of the application's ended it: one more, as it is told,
    /// is then contained and no crash of its own.
    pub(crate) fn end(self, failed: bool) -> Told {
        let Self { registry, mut ending } = self;
        drop(registry);
        ending.tell(failed)
    }
}

/// What became of telling the application that it ends: whether the store took
/// its last state, unless a component panicked in answer.
pub(crate) type Told =
    Result<Result<(), rustnative_core::ServiceError>, rustnative_core::panic::Panicked>;

/// Tells the application that it ends, once its windows are gone.
struct Ending<'a> {
    application: HostRef<Application>,
    told: bool,
    _borrowed: PhantomData<&'a mut Application>,
}

impl Ending<'_> {
    /// Tells it once, however often this is called. `contains` is
    /// [`rustnative_core::panic::guarded`]'s.
    fn tell(&mut self, contains: bool) -> Told {
        // Torn down inside a callback, which has the application
        // (`OwnedRegistry`'s own drop), it is not told.
        if std::mem::replace(&mut self.told, true) || super::context::busy() {
            return Ok(Ok(()));
        }
        // State is flushed, and components told, whether the loop ended
        // cleanly or not, so a failure elsewhere does not also lose what the
        // person was doing. A component that panics in answer ends nothing
        // more: the state is written all the same (`Application::lifecycle`),
        // and whoever ran the application gets its first failure.
        // SAFETY: the application is borrowed for `'a`, which has not ended;
        // the registry, and every runtime with a copy of this reference, was
        // dropped before this (`Run`'s field order and `Run::end`), and no
        // callback has it.
        rustnative_core::panic::guarded("the end of the run", contains, || unsafe {
            self.application
                .with(|application| application.lifecycle(rustnative_core::Lifecycle::Terminating))
        })
    }
}

impl Drop for Ending<'_> {
    fn drop(&mut self) {
        let told = self.tell(std::thread::panicking());
        best_effort(matches!(told, Ok(Ok(()))), "flush_state(exit)", "unsaved state is lost");
    }
}

impl Drop for OwnedRegistry {
    fn drop(&mut self) {
        // A start refused because a callback holds the state (`Reentered`)
        // created nothing, and what is queued is that callback's own: it is
        // left to arrive (re-review 2, finding 4). Asked of this registry,
        // not of the thread: a registry that did start has windows to
        // destroy whoever holds the state now.
        if self.started.get() {
            // Holds and owners both live in stack frames, so an owner is
            // never dropped inside a hold taken after it started.
            let held = super::context::busy();
            debug_assert!(!held, "a run was torn down inside one of its own callbacks");
            if held {
                // Its windows cannot be destroyed under that callback's
                // borrow, and freeing their runtimes would leave them
                // pointing at freed memory: leaked instead.
                return;
            }
            self.tear_down();
        }
        // SAFETY: the pointer `HostRef::from_box` leaked in `new`, freed
        // once; the runtimes that hold copies go with it, and their windows
        // are gone.
        drop(unsafe { Box::from_raw(self.registry.as_ptr()) });
    }
}

impl OwnedRegistry {
    /// Destroys every window that is still there, delivering nothing queued for
    /// them to the application on the way (re-review 2, finding 3): the
    /// queue is dropped first, so no queued resize renders again — and, after
    /// a failed start, panics again and ends the next run — while the
    /// windows go.
    fn tear_down(&self) {
        super::context::discard_postponed();
        let windows = self
            .with(|registry| {
                registry
                    .runtimes
                    .values_mut()
                    // Not by the handle alone, which Windows may have given
                    // to another window since.
                    .filter(|runtime| runtime.stage != Stage::Destroyed)
                    .map(|runtime| {
                        runtime.tearing_down = true;
                        runtime.window
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for hwnd in windows {
            // Windows this registry created, destroyed with nothing borrowed
            // so their own `WM_DESTROY` reaches their runtimes.
            if is_window(hwnd) {
                best_effort(
                    destroy_window(hwnd),
                    "DestroyWindow(teardown)",
                    "the window outlives its runtime, which leaves it (`Drop`)",
                );
            }
        }
        // Anything still postponed was for the windows just destroyed.
        super::context::discard_postponed();
    }
}
