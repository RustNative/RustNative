//! Running inside someone else's program (`PLAN.md` Milestone 40):
//!
//! - **guest-runtime mode** ([`ExternalLoop`]): the application's windows
//!   exist and work, but the message loop is the host's — the framework
//!   owns neither `main`, startup, nor the loop;
//! - **embedding inward** ([`EmbeddedRoot`]): the same, with the primary
//!   window realized as a `WS_CHILD` of a window the host created and owns,
//!   participating in the host's sizing ([`EmbeddedRoot::set_bounds`]) and
//!   teardown (dropping the root destroys the framework's windows and
//!   nothing of the host's).
//!
//! Both are **closure-scoped**: the host's loop runs inside a closure that
//! is lent the guest (`WindowsPlatform::with_external`,
//! `WindowsPlatform::embed`). When the closure returns the framework's windows
//! are destroyed, and the application hears `Lifecycle::Terminating` and has
//! its state written, as at the end of `Platform::run`; a host that has to know
//! whether it was written calls [`ExternalLoop::close`] first. The guest is never the
//! host's to keep, so it cannot be leaked with `mem::forget` and leave windows
//! pointing at an `Application` whose borrow has ended (L6-F54):
//!
//! ```no_run
//! # use rustnative_core::{Application, Component, Event, Node, Size, Window};
//! # use windows_sys::Win32::Foundation::HWND;
//! # use windows_sys::Win32::UI::WindowsAndMessaging::{
//! #     DispatchMessageW, GetMessageW, MSG, TranslateMessage,
//! # };
//! # struct Hello;
//! # impl Component for Hello {
//! #     type Props = ();
//! #     type Message = ();
//! #     fn new((): ()) -> Self { Self }
//! #     fn props(&self) -> &() { &() }
//! #     fn set_props(&mut self, (): ()) {}
//! #     fn view(&self) -> Node { Node::label("hello", "Hello") }
//! #     fn update(&mut self, _: Event) {}
//! # }
//! # fn host(parent: HWND) -> Result<(), rustnative_windows::Error> {
//! let mut application = Application::new(Hello, Window::new("Hello", Size::new(320, 200)));
//! rustnative_windows::WindowsPlatform::new().embed(parent, &mut application, |root| {
//!     let mut message = MSG::default();
//!     // SAFETY: the host's ordinary loop.
//!     while unsafe { GetMessageW(&raw mut message, std::ptr::null_mut(), 0, 0) } > 0 {
//!         if !root.handle_message(&message).unwrap_or(false) {
//!             // SAFETY: an ordinary retrieved message.
//!             unsafe {
//!                 TranslateMessage(&raw const message);
//!                 DispatchMessageW(&raw const message);
//!             }
//!         }
//!     }
//! })?;
//! # Ok(())
//! # }
//! ```
//!
//! `handle_message` takes the messages for the framework's windows (so Tab
//! traversal, shortcuts, and focus tracking behave as under the
//! framework's own loop) and leaves every other message to the host. A
//! host that dispatches everything itself still works — scheduler wakes
//! and controls are handled by the windows' own procedures — but loses
//! keyboard traversal between the framework's controls, exactly as a host
//! that never calls `IsDialogMessage` loses it between its own.
//!
//! Where the framework would end the process's loop (its primary window
//! closing, a native error), it records the request instead of posting
//! `WM_QUIT` into a loop that is not its own: see
//! [`ExternalLoop::finished`] and [`ExternalLoop::error`].

use std::cell::Cell;

use rustnative_core::{Application, Rect, ServiceError, WindowId};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::MSG;

use super::app::OleApartment;
use super::message_loop::register_window_classes;
use super::rendering::placing::put;
use super::runtime::{Run, Stage};
use super::util::{is_window, module_instance, post_quit};
use super::win32::{best_effort, ignored_by_contract};
use crate::Error;

thread_local! {
    /// How many host-driven loops are active on this thread.
    static HOST_LOOPS: Cell<u32> = const { Cell::new(0) };
    /// The exit code the framework asked for while a host owned the loop.
    static QUIT_REQUESTED: Cell<Option<i32>> = const { Cell::new(None) };
}

/// Asks the message loop to end — the framework's own loop through
/// `WM_QUIT`; a host's loop by recording the request for
/// [`ExternalLoop::finished`], because posting `WM_QUIT` would end a loop
/// the framework does not own.
pub(crate) fn request_quit(code: i32) {
    if HOST_LOOPS.with(Cell::get) > 0 {
        QUIT_REQUESTED.with(|requested| requested.set(Some(code)));
    } else {
        // The loop unwinds through its ordinary exit path.
        post_quit(code);
    }
}

/// Whether a host's loop, not the framework's, drives this thread.
pub(crate) fn host_owns_loop() -> bool {
    HOST_LOOPS.with(Cell::get) > 0
}

struct HostLoop;

impl HostLoop {
    fn enter() -> Self {
        HOST_LOOPS.with(|loops| loops.set(loops.get() + 1));
        QUIT_REQUESTED.with(|requested| requested.set(None));
        Self
    }
}

impl Drop for HostLoop {
    fn drop(&mut self) {
        HOST_LOOPS.with(|loops| loops.set(loops.get().saturating_sub(1)));
    }
}

/// An application running under a host's message loop (guest-runtime
/// mode). Lent to the closure given to
/// [`crate::WindowsPlatform::with_external`] for as long as it runs; see the
/// module documentation for the loop the host writes.
pub struct ExternalLoop<'a> {
    // Dropped first: the windows go, and the application is told, before the
    // loop marker and OLE. `None` once it was closed.
    run: Option<Run<'a>>,
    /// What [`Self::error`] said as it was closed.
    failed: Option<Error>,
    _host: HostLoop,
    _ole: OleApartment,
}

impl<'a> ExternalLoop<'a> {
    /// Brings `application`'s windows up (inside `parent`, when it is not
    /// null), lends them to `run`, and when `run` returns or unwinds
    /// destroys them and tells the application that it ends ([`Run`]).
    pub(crate) fn run<R>(
        application: &'a mut Application,
        parent: HWND,
        run: impl FnOnce(&mut Self) -> R,
    ) -> Result<R, Error> {
        let mut guest = Self::start(application, parent)?;
        let answer = run(&mut guest);
        guest.finish()?;
        Ok(answer)
    }

    fn start(application: &'a mut Application, parent: HWND) -> Result<Self, Error> {
        rustnative_core::log::set_error_log(crate::crash::log);
        register_window_classes(module_instance())?;
        let ole = OleApartment::enter();
        let host = HostLoop::enter();
        super::host_traits::apply(application, &super::host_traits::read());
        // The guest lives only in `run`'s stack frame and is dropped there:
        // nothing outside `run` can own it, and so nothing can forget it.
        let run = Some(Run::start(application, parent)?);
        Ok(Self { run, failed: None, _host: host, _ole: ole })
    }

    /// Closes the application now: its windows go, it hears
    /// `Lifecycle::Terminating`, and its state is written. Returning from the
    /// closure does the same, but can only log a write that failed; a host
    /// that must know (to say so, or to keep its own document open) calls
    /// this. Closing again does nothing, and every message is the host's from
    /// then on; [`Self::finished`] says so to its loop.
    ///
    /// # Errors
    ///
    /// The store refused the application's last state; or a component panicked
    /// as it heard of the end, which [`Self::error`] says too unless something
    /// had failed before; or this was called from inside one of the
    /// application's own callbacks, and nothing is closed.
    pub fn close(&mut self) -> Result<(), ServiceError> {
        if self.run.is_some() && super::context::busy() {
            return Err(ServiceError::new("closed from inside a callback of the application"));
        }
        self.failed = self.error();
        let Some(run) = self.run.take() else { return Ok(()) };
        let panicked = matches!(self.failed, Some(Error::ComponentPanicked { .. }));
        run.end(panicked).unwrap_or_else(|again| {
            let said = format!("a component panicked as it heard of the end: {again}");
            self.failed.get_or_insert(super::message_loop::failure(again));
            Err(ServiceError::new(said))
        })
    }

    /// Closes it as the host's closure returns, unless the host has.
    ///
    /// # Errors
    ///
    /// A component panicked as it heard of the end, and nothing had failed
    /// before, which the host could ask for.
    fn finish(&mut self) -> Result<(), Error> {
        if self.run.is_none() {
            return Ok(());
        }
        let known = self.error().is_some();
        let saved = self.close();
        match self.failed.take() {
            Some(error) if !known => Err(error),
            _ => {
                best_effort(saved.is_ok(), "flush_state(exit)", "unsaved state is lost");
                Ok(())
            }
        }
    }

    /// Offers `message`, just retrieved by the host's loop. Returns `true`
    /// when it was for one of the framework's windows and has been fully
    /// handled — the host must not translate or dispatch it again — and
    /// `false` when it is the host's.
    ///
    /// # Errors
    ///
    /// A native failure while handling it (also recorded for
    /// [`Self::error`]).
    pub fn handle_message(&mut self, message: &MSG) -> Result<bool, Error> {
        if self.run.is_none() {
            return Ok(false);
        }
        super::message_loop::handle_for_host(message)
    }

    /// Whether the application asked to end — its primary window closed,
    /// or a native error — or was closed ([`Self::close`]), and with which
    /// code. The host decides what that means for its own loop, but should
    /// end it soon: after a panic the application's policy ends the run
    /// (`PanicPolicy::Terminate`), the framework only records it here, and the
    /// work it had queued for its windows is still delivered while the host
    /// keeps dispatching.
    ///
    /// 0 for one that the host closed before it asked; the code it asked with
    /// stays. Not that all went well: [`Self::error`] says what failed, and
    /// [`Self::close`] whether the state was saved.
    #[must_use]
    pub fn finished(&self) -> Option<i32> {
        QUIT_REQUESTED.with(Cell::get).or(self.run.is_none().then_some(0))
    }

    /// The first native failure a window recorded, if any: a copy, the
    /// caller's to keep. (It used to be a borrow, which a later failure —
    /// recorded by a message sent while it was held — could free.) Still
    /// answered after [`Self::close`], which itself answers what the last save
    /// said.
    #[must_use]
    pub fn error(&self) -> Option<Error> {
        let Some(run) = &self.run else { return self.failed.clone() };
        run.registry
            .get(|registry| {
                registry
                    .error
                    .as_ref()
                    .or_else(|| {
                        registry.runtimes.values().find_map(|runtime| runtime.error.as_ref())
                    })
                    .cloned()
            })
            .flatten()
    }

    /// The native window realizing `id`, while it exists.
    #[must_use]
    pub fn window(&self, id: WindowId) -> Option<HWND> {
        self.run
            .as_ref()?
            .registry
            .get(|registry| {
                registry
                    .runtimes
                    .get(&id)
                    .filter(|runtime| runtime.stage == Stage::Open)
                    .map(|runtime| runtime.window)
            })
            .flatten()
    }

    fn primary(&self) -> Option<HWND> {
        self.window(WindowId::PRIMARY)
    }
}

/// A Rust Native tree realized inside a window the host created and owns
/// (embedding inward). Lent to the closure given to
/// [`crate::WindowsPlatform::embed`] for as long as it runs.
pub struct EmbeddedRoot<'a> {
    host: ExternalLoop<'a>,
}

impl<'a> EmbeddedRoot<'a> {
    /// Realizes `application`'s primary window inside `parent`, lends it to
    /// `run`, and destroys it (and nothing of the host's) when `run` returns
    /// or unwinds.
    pub(crate) fn run<R>(
        application: &'a mut Application,
        parent: HWND,
        run: impl FnOnce(&mut Self) -> R,
    ) -> Result<R, Error> {
        if !is_window(parent) {
            return Err(Error::windows_api("IsWindow(embed parent)"));
        }
        let mut root = Self { host: ExternalLoop::start(application, parent)? };
        let answer = run(&mut root);
        root.hide();
        root.host.finish()?;
        Ok(answer)
    }

    /// The framework's root window: a child of the host's window.
    #[must_use]
    pub fn hwnd(&self) -> HWND {
        self.host.primary().unwrap_or(std::ptr::null_mut())
    }

    /// Places the root within the host's window, in the host's client
    /// coordinates; the tree lays itself out to the new size.
    pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
        let Some(hwnd) = self.host.primary() else { return };
        let moved = put(hwnd, Rect::new(x, y, width, height));
        best_effort(moved, "SetWindowPos(embedded root)", "the root keeps its previous bounds");
    }

    /// Offers a message from the host's loop; see
    /// [`ExternalLoop::handle_message`].
    ///
    /// # Errors
    ///
    /// A native failure while handling it.
    pub fn handle_message(&mut self, message: &MSG) -> Result<bool, Error> {
        self.host.handle_message(message)
    }

    /// Takes the root out of the host's window and closes the application, as
    /// [`ExternalLoop::close`] does.
    ///
    /// # Errors
    ///
    /// As there.
    pub fn close(&mut self) -> Result<(), ServiceError> {
        if !super::context::busy() {
            self.hide();
        }
        self.host.close()
    }

    /// The first native failure the embedded tree recorded, if any; see
    /// [`ExternalLoop::error`].
    #[must_use]
    pub fn error(&self) -> Option<Error> {
        self.host.error()
    }

    /// The host's window stays; only the root is hidden before the loop's
    /// teardown destroys it, so the host never paints a half-destroyed child.
    fn hide(&self) {
        if let Some(hwnd) = self.host.primary() {
            // SAFETY: `hwnd` is the live root this value owns.
            ignored_by_contract(unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(
                    hwnd,
                    windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE,
                )
            });
        }
    }
}

impl Drop for EmbeddedRoot<'_> {
    fn drop(&mut self) {
        // The loop's own drop, next, closes the application.
        self.hide();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;
    use std::sync::Arc;

    use rustnative_core::{
        Application, Component, ComponentContext, Event, Lifecycle, MemoryStateStore, Node,
        PanicPolicy, Persisted, Platform as _, Services, Size, StateChange, StateStore, Window,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumThreadWindows, GetClassNameW, PM_REMOVE, PeekMessageW, PostMessageW, SendMessageW,
        WM_CLOSE, WM_DPICHANGED_AFTERPARENT, WM_ENDSESSION, WM_QUIT, WM_SETTINGCHANGE, WM_TIMER,
    };

    use super::*;
    use crate::native::rendering::realization::is_shown;

    struct Empty;
    impl Component for Empty {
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
            Node::label("x", "guest")
        }
        fn update(&mut self, _: Event) {}
    }

    /// The windows go, and the thread's loop is the framework's again,
    /// when the closure returns, whatever the host did with what it was
    /// lent (L6-F54, plan task 0.29). Forgetting the `&mut` it is lent does
    /// nothing, so this is no proof that a guest cannot be leaked: that
    /// proof is `tests/borrow.rs` (the guest cannot leave the closure) and the
    /// guest having no public constructor. This checks the cleanup that
    /// soundness rests on.
    // L6-F54
    #[test]
    #[allow(
        forgetting_references,
        reason = "the point: a reference is all the host is lent, so forgetting it holds nothing"
    )]
    fn a_forgotten_guest_or_root_leaves_no_window_and_no_host_loop_behind() {
        let _lock = super::super::harness::exclusive();
        let platform = crate::WindowsPlatform::new();
        let mut application = Application::new(Empty, Window::new("guest", Size::new(200, 100)));
        let primary = platform
            .with_external(&mut application, |guest| {
                let primary = guest.primary().unwrap();
                std::mem::forget(guest);
                primary
            })
            .unwrap();
        drop(application);
        assert!(!is_window(primary), "the guest's window outlived its run");
        assert_eq!(HOST_LOOPS.with(Cell::get), 0, "the thread still believes a host owns its loop");

        let host = super::super::test_support::TestWindow::top_level_class();
        let mut application = Application::new(Empty, Window::new("root", Size::new(200, 100)));
        let root = platform
            .embed(host.hwnd, &mut application, |root| {
                let hwnd = root.hwnd();
                std::mem::forget(root);
                hwnd
            })
            .unwrap();
        drop(application);
        assert!(!is_window(root), "the embedded root outlived its run");
        assert!(is_window(host.hwnd), "the host's own window stays");
        assert_eq!(HOST_LOOPS.with(Cell::get), 0);
    }

    thread_local! {
        /// How often [`hears`] was sent the number of the framework's wake.
        static HEARD: Cell<u32> = const { Cell::new(0) };
    }

    unsafe extern "system" fn hears(
        hwnd: HWND,
        message: u32,
        wparam: usize,
        lparam: isize,
        _id: usize,
        _data: usize,
    ) -> isize {
        if message == super::super::WM_FRAMEWORK_SCHEDULE {
            HEARD.set(HEARD.get() + 1);
        }
        // SAFETY: the message unchanged, to the next procedure of the chain.
        unsafe { windows_sys::Win32::UI::Shell::DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    /// Catches: `WM_APP + 1`, the first number anyone takes for a message of
    /// their own, kept from every window that is not the framework's, by a
    /// host's loop and by the framework's own.
    #[test]
    fn a_message_of_a_window_that_is_not_ours_is_left_to_it_whatever_its_number() {
        let theirs = super::super::test_support::TestWindow::new();
        // SAFETY: a live window of this thread, and a procedure that outlives it.
        let watched = unsafe {
            windows_sys::Win32::UI::Shell::SetWindowSubclass(theirs.hwnd, Some(hears), 1, 0)
        };
        assert_ne!(watched, 0);
        let at =
            |hwnd| MSG { hwnd, message: super::super::WM_FRAMEWORK_SCHEDULE, ..MSG::default() };
        let mut application = Application::new(Empty, Window::new("guest", Size::new(200, 100)));
        crate::WindowsPlatform::new()
            .with_external(&mut application, |guest| {
                let ours = guest.primary().unwrap();
                assert!(guest.handle_message(&at(ours)).unwrap(), "the framework's wake");
                assert!(!guest.handle_message(&at(theirs.hwnd)).unwrap(), "a window of the host");
                assert!(!guest.handle_message(&at(std::ptr::null_mut())).unwrap(), "its thread");
                assert_eq!(HEARD.get(), 0, "the host dispatches it");
                super::super::message_loop::handle_message(&at(theirs.hwnd)).unwrap();
                assert_eq!(HEARD.get(), 1, "the framework's own loop dispatches it");
            })
            .unwrap();
    }

    thread_local! {
        /// Whether a [`Draft`] panics once it has written.
        static FAILS: Cell<bool> = const { Cell::new(false) };
        /// Whether a panic of its would have been contained when a [`Draft`]
        /// was last told something.
        static CONTAINED: Cell<Option<bool>> = const { Cell::new(None) };
    }

    /// Writes a draft as the application ends, and nowhere before.
    struct Draft {
        heard: Rc<RefCell<Vec<Lifecycle>>>,
        text: Option<Persisted<String>>,
    }

    impl Component for Draft {
        type Props = Rc<RefCell<Vec<Lifecycle>>>;
        type Message = ();
        fn new(heard: Self::Props) -> Self {
            Self { heard, text: None }
        }
        fn props(&self) -> &Self::Props {
            &self.heard
        }
        fn set_props(&mut self, heard: Self::Props) {
            self.heard = heard;
        }
        fn view(&self) -> Node {
            Node::label("draft", "")
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            self.text = Some(context.persisted("text", String::new()));
            self.view()
        }
        fn update(&mut self, event: Event) {
            assert!(!matches!(event, Event::DeepLink { .. }), "a link it cannot follow");
            if let Event::Lifecycle(lifecycle) = event {
                self.heard.borrow_mut().push(lifecycle);
                CONTAINED.set(rustnative_core::panic::entry_contains());
                if let Some(text) = &self.text {
                    text.set(&"written at the end".to_owned());
                }
                assert!(!FAILS.get(), "the component's own");
            }
        }
    }

    /// Catches: a draft lost because the application ran in a host's loop, or
    /// in a host's window, and was not told of its end there (L3-F4).
    #[test]
    fn however_an_application_was_run_it_hears_of_its_end_and_its_draft_is_saved() {
        let _lock = super::super::harness::exclusive();
        let host = super::super::test_support::TestWindow::top_level_class();
        for how in ["run", "a host's loop", "a host's window", "a host that panics", "both panic"] {
            let store = MemoryStateStore::new();
            let heard = Rc::default();
            let mut application = Application::with_services(
                Draft::new(Rc::clone(&heard)),
                Window::new("draft", Size::new(200, 100)),
                Services::default().with_state_store(Arc::new(store.clone())),
            );
            let mut platform = crate::WindowsPlatform::new();
            match how {
                "run" => {
                    // The run ends once its window is up.
                    post_quit(0);
                    platform.run(application).unwrap();
                }
                "a host's loop" => platform.with_external(&mut application, |_| ()).unwrap(),
                "a host's window" => platform.embed(host.hwnd, &mut application, |_| ()).unwrap(),
                _ => {
                    // A second panic that left the run's end would end this
                    // process.
                    FAILS.set(how == "both panic");
                    let ran = catch_unwind(AssertUnwindSafe(|| {
                        platform.with_external(&mut application, |_| panic!("the host's own"))
                    }));
                    FAILS.set(false);
                    let payload = ran.expect_err("the panic is the host's to have");
                    assert_eq!(payload.downcast_ref::<&str>(), Some(&"the host's own"));
                }
            }
            assert_eq!(*heard.borrow(), [Lifecycle::Terminating], "{how}: told once");
            let saved = store.load("main#text").unwrap().map(String::from_utf8);
            let draft = "\"written at the end\"".to_owned();
            assert_eq!(saved, Some(Ok(draft)), "{how}: what it wrote in answer is kept");
        }
    }

    /// Has the [`Draft`] in `window` panic, as in answer to anything it hears.
    fn fail(window: HWND) {
        super::super::single_instance::deliver_later("draft://nowhere".to_owned());
        let link = super::super::single_instance::WM_FRAMEWORK_DEEP_LINK;
        // SAFETY: a live window of this thread, and a message of the
        // framework's own without pointers.
        unsafe { SendMessageW(window, link, 0, 0) };
    }

    /// Catches: `run`, or a host's program, unwound by a component that
    /// panics as it is told of the end; the first failure lost to that second
    /// one; and one that panics only then taken for an end in order.
    // Found by reading, in a second pass over the hosts.
    #[test]
    fn a_panic_in_answer_to_the_end_never_unwinds_the_run_and_its_first_failure_stays() {
        let _lock = super::super::harness::exclusive();
        let host = super::super::test_support::TestWindow::top_level_class();
        for how in ["run", "a host's loop", "a host's window", "a host that closes it"] {
            for (fails, again) in [(true, false), (true, true), (false, true)] {
                let case = format!("{how}, fails: {fails}, panics at the end: {again}");
                let store = MemoryStateStore::new();
                let heard = Rc::default();
                let mut application = Application::with_services(
                    Draft::new(Rc::clone(&heard)),
                    Window::new("draft", Size::new(200, 100)),
                    Services::default().with_state_store(Arc::new(store.clone())),
                );
                let platform = crate::WindowsPlatform::new();
                FAILS.set(again);
                let ended = catch_unwind(AssertUnwindSafe(|| match how {
                    "run" => {
                        let ready = super::super::prepare(&application, None, None)?.unwrap();
                        let link = fails.then(|| "draft://nowhere".to_owned());
                        if !fails {
                            post_quit(0);
                        }
                        super::super::run_application(&mut application, ready, link)
                    }
                    "a host's window" => platform
                        .embed(host.hwnd, &mut application, |root| {
                            if fails {
                                fail(root.hwnd());
                            }
                            root.error()
                        })?
                        .map_or(Ok(()), Err),
                    _ => platform
                        .with_external(&mut application, |guest| {
                            if fails {
                                fail(guest.primary().unwrap());
                            }
                            if how == "a host that closes it" {
                                let closed = guest.close();
                                assert_eq!(closed.is_err(), again, "{case}: {closed:?}");
                            }
                            guest.error()
                        })?
                        .map_or(Ok(()), Err),
                }));
                FAILS.set(false);
                let first = if fails { "a link it cannot follow" } else { "the component's own" };
                let ended = ended.unwrap_or_else(|_| panic!("{case}: unwound"));
                assert!(
                    matches!(&ended, Err(Error::ComponentPanicked { message, .. }) if message == first),
                    "{case}: {ended:?}"
                );
                assert_eq!(*heard.borrow(), [Lifecycle::Terminating], "{case}: told once");
                assert!(store.load("main#text").unwrap().is_some(), "{case}: its draft is kept");
            }
        }
    }

    /// Has the application whose primary window is `primary` close its window
    /// `id`, and returns that, which nothing has dispatched the closing of.
    fn closed_by_the_application(primary: HWND, id: WindowId) -> HWND {
        let window = super::super::window_handles::get(id).expect("the window is up") as HWND;
        super::super::context::with_runtime(primary, |runtime| {
            assert!(runtime.with_application(|application| application.close_window(id)));
            runtime.request_window_sync();
        })
        .unwrap();
        assert!(is_window(window), "it waits for its message");
        window
    }

    /// Whether `window` is still there once its run has ended. If it is, it
    /// loses its way to what the run has freed, which its next message would
    /// take.
    fn outlived(window: HWND) -> bool {
        let left = is_window(window);
        if left {
            // SAFETY: a live window of this thread; null is always valid.
            unsafe {
                super::super::user_data::RuntimeSlot::set(window, std::ptr::null_mut());
            }
        }
        left
    }

    /// Catches: a window that the application closed just before its host
    /// closed the application, left on the screen with a runtime that was
    /// freed: its next message, the `WM_CLOSE` it was posted, went through
    /// that.
    // Found by 4aa50470, by reading.
    #[test]
    fn a_window_the_application_has_just_closed_goes_with_its_run() {
        let _lock = super::super::harness::exclusive();
        for closes in [true, false] {
            let mut application = Application::new(Empty, Window::new("main", Size::new(200, 100)));
            let second =
                application.open_window(Empty, Window::new("second", Size::new(200, 100)), None);
            let left = crate::WindowsPlatform::new()
                .with_external(&mut application, |guest| {
                    let window = closed_by_the_application(guest.primary().unwrap(), second);
                    assert_eq!(guest.window(second), None, "none of the application's any more");
                    if closes {
                        guest.close().unwrap();
                        assert!(!outlived(window), "the host closed the application");
                    }
                    window
                })
                .unwrap();
            assert!(!outlived(left), "closed: {closes}");
        }
    }

    /// The same for a dialog, which Windows has belong to the host's window.
    #[test]
    fn a_dialog_the_application_has_just_closed_goes_with_its_root() {
        let host = super::super::test_support::TestWindow::new_top_level();
        for closes in [true, false] {
            let mut application = Application::new(Empty, Window::new("root", Size::new(200, 100)));
            let window = Window::new("dialog", Size::new(200, 100));
            let dialog = application.open_window(Empty, window, Some(WindowId::PRIMARY));
            let left = crate::WindowsPlatform::new()
                .embed(host.hwnd, &mut application, |root| {
                    let window = closed_by_the_application(root.hwnd(), dialog);
                    if closes {
                        root.close().unwrap();
                        assert!(!outlived(window), "the host closed the application");
                    }
                    window
                })
                .unwrap();
            assert!(!outlived(left), "closed: {closes}");
            assert!(super::super::context::window_state(host.hwnd).0, "the host's is usable");
        }
    }

    /// Catches: a window that could not be destroyed, whose next message goes
    /// through the runtime it no longer has.
    #[test]
    fn a_window_that_outlives_its_runtime_has_no_way_to_it() {
        use super::super::user_data::RuntimeSlot;

        let _lock = super::super::harness::exclusive();
        let mut application = Application::new(Empty, Window::new("main", Size::new(200, 100)));
        let second =
            application.open_window(Empty, Window::new("second", Size::new(200, 100)), None);
        crate::WindowsPlatform::new()
            .with_external(&mut application, |guest| {
                let window = guest.window(second).unwrap();
                assert!(!RuntimeSlot::get(window).is_null());
                let registry = &guest.run.as_ref().unwrap().registry;
                drop(registry.with(|registry| registry.runtimes.remove(&second)));
                let reaches = !RuntimeSlot::get(window).is_null();
                assert!(outlived(window), "it is still there");
                // (Gone before the answer is looked at: with no way left.)
                assert!(super::super::util::destroy_window(window));
                assert!(!reaches, "its next message finds no runtime");
            })
            .unwrap();
    }

    /// Refuses every write, as a full disk does.
    struct Full;

    impl StateStore for Full {
        fn load(&self, _: &str) -> Result<Option<Vec<u8>>, ServiceError> {
            Ok(None)
        }
        fn save(&self, _: &str, _: &[u8]) -> Result<(), ServiceError> {
            Err(ServiceError::new("the disk is full"))
        }
        fn remove(&self, _: &str) -> Result<(), ServiceError> {
            Ok(())
        }
        fn update(
            &self,
            key: &str,
            change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
        ) -> Result<(), ServiceError> {
            match change(None) {
                StateChange::Save(value) => self.save(key, &value),
                StateChange::Keep | StateChange::Remove | StateChange::SetAside => Ok(()),
            }
        }
    }

    /// Catches: a host that closes its own document because it cannot learn
    /// that what was typed in the embedded one was not saved; and one whose
    /// loop goes on for good, as it is not told that its guest has ended, or
    /// that no longer learns of what had failed in it.
    // Found by 2ef2e50d's review of the native hosts (7).
    #[test]
    fn a_host_that_closes_its_guest_learns_that_the_last_save_failed() {
        let _lock = super::super::harness::exclusive();
        let host = super::super::test_support::TestWindow::top_level_class();
        for embedded in [false, true] {
            for full in [false, true] {
                let case = format!("embedded: {embedded}, disk full: {full}");
                let kept = MemoryStateStore::new();
                let store: Arc<dyn StateStore> =
                    if full { Arc::new(Full) } else { Arc::new(kept.clone()) };
                let heard = Rc::default();
                let mut application = Application::with_services(
                    Draft::new(Rc::clone(&heard)),
                    Window::new("draft", Size::new(200, 100)),
                    Services::default().with_state_store(store),
                );
                let platform = crate::WindowsPlatform::new();
                let fails = |window| {
                    let record = |runtime: &mut super::super::runtime::Runtime| {
                        runtime.error = Some(Error::windows_api("a call of this test's"));
                    };
                    super::super::context::with_runtime(window, record).unwrap();
                };
                let (first, second, up) = if embedded {
                    let close = |root: &mut EmbeddedRoot<'_>| {
                        let window = root.hwnd();
                        // As from inside one of the application's callbacks,
                        // which has the state.
                        let inside = super::super::context::exclusive(|| root.close());
                        assert!(inside.unwrap().is_err(), "{case}: refused");
                        // (Its host in this test is shown nowhere.)
                        assert!(is_shown(window), "{case}: shown");
                        fails(window);
                        let closed = (root.close(), root.close(), is_window(window));
                        let kept = matches!(root.error(), Some(Error::WindowsApi { .. }));
                        assert!(kept, "{case}: {:?}", root.error());
                        closed
                    };
                    platform.embed(host.hwnd, &mut application, close).unwrap()
                } else {
                    let close = |guest: &mut ExternalLoop<'_>| {
                        let window = guest.primary().unwrap();
                        let inside = super::super::context::exclusive(|| guest.close());
                        assert!(inside.unwrap().is_err(), "{case}: refused");
                        let wake = super::super::WM_FRAMEWORK_SCHEDULE;
                        // SAFETY: posting to a live window of this thread.
                        unsafe { PostMessageW(window, wake, 0, 0) };
                        let mut queued = MSG::default();
                        // SAFETY: a writable message; it stays in the queue.
                        unsafe { PeekMessageW(&raw mut queued, window, wake, wake, 0) };
                        assert_eq!(queued.message, wake, "{case}: it waits");
                        fails(window);
                        assert_eq!(guest.finished(), None, "{case}: it runs");
                        let closed = (guest.close(), guest.close(), is_window(window));
                        assert_eq!(guest.finished(), Some(0), "{case}: it has ended");
                        let kept = matches!(guest.error(), Some(Error::WindowsApi { .. }));
                        assert!(kept, "{case}: {:?}", guest.error());
                        // What the host had retrieved already, or finds now.
                        let taken = guest.handle_message(&queued).unwrap();
                        assert!(!taken, "{case}: the host's");
                        // SAFETY: a message for a window that is gone.
                        unsafe {
                            windows_sys::Win32::UI::WindowsAndMessaging::DispatchMessageW(
                                &raw const queued,
                            );
                        }
                        closed
                    };
                    platform.with_external(&mut application, close).unwrap()
                };
                assert_eq!(first.is_err(), full, "{case}: {first:?}");
                assert_eq!(second, Ok(()), "{case}: closed already");
                assert!(!up, "{case}: its window is gone");
                assert_eq!(*heard.borrow(), [Lifecycle::Terminating], "{case}: told once");
                assert_eq!(kept.load("main#text").unwrap().is_some(), !full, "{case}");
            }
        }
    }

    /// Catches: an application in a host's window that hears nothing of the
    /// session's end: Windows tells top-level windows, and its primary one is
    /// a child of the host's (L3-F4).
    #[test]
    fn an_embedded_applications_windows_hear_the_session_end_from_one_of_their_own() {
        let _lock = super::super::harness::exclusive();
        let host = super::super::test_support::TestWindow::top_level_class();
        let (root, second) = (Rc::default(), Rc::default());
        let mut application = Application::new(
            Draft::new(Rc::clone(&root)),
            Window::new("draft", Size::new(200, 100)),
        );
        let id = application.open_window(
            Draft::new(Rc::clone(&second)),
            Window::new("second", Size::new(200, 100)),
            None,
        );
        crate::WindowsPlatform::new()
            .embed(host.hwnd, &mut application, |_| {
                let window = super::super::window_handles::get(id).expect("the window is up");
                // SAFETY: a live window of this thread, and a message with
                // no pointers: what Windows sends as the session ends.
                unsafe { SendMessageW(window as HWND, WM_ENDSESSION, 1, 0) };
                assert_eq!(*root.borrow(), [Lifecycle::Terminating]);
                assert_eq!(*second.borrow(), [Lifecycle::Terminating]);
            })
            .unwrap();
    }

    /// Catches: a tree in a host's window that never says it shares the monitor,
    /// or says so by its own size: it is the host's window that is snapped.
    #[test]
    fn a_root_has_the_window_mode_of_its_hosts_window() {
        use rustnative_core::{WindowMode, keys};
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, SystemParametersInfoW,
        };

        let host = super::super::test_support::TestWindow::new_top_level();
        let mut work = RECT::default();
        // SAFETY: this query writes one `RECT`.
        let known = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut work).cast(), 0) };
        assert_ne!(known, 0);
        let (half, height) = ((work.right - work.left) / 2, work.bottom - work.top);
        let place = |width, height| {
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            // SAFETY: a live window of this thread; plain values.
            unsafe {
                SetWindowPos(
                    host.hwnd,
                    std::ptr::null_mut(),
                    work.left,
                    work.top,
                    width,
                    height,
                    flags,
                )
            };
        };
        let mode = |root: &mut EmbeddedRoot<'_>| {
            super::super::context::with_runtime(root.hwnd(), |runtime| {
                runtime.with_application(|application| {
                    application.environment_for(WindowId::PRIMARY, &keys::WINDOW_MODE)
                })
            })
            .unwrap()
        };
        let mut application = Application::new(Empty, Window::new("root", Size::new(200, 100)));
        crate::WindowsPlatform::new()
            .embed(host.hwnd, &mut application, |root| {
                place(half, height);
                root.set_bounds(0, 0, 300, 150);
                let snapped = mode(root);
                assert!(matches!(snapped, WindowMode::Split { .. }), "{snapped:?}");
                place(half, height / 2);
                // As high as the monitor itself, in a host that is not.
                root.set_bounds(0, 0, 300, height);
                assert_eq!(mode(root), WindowMode::Full);
            })
            .unwrap();
    }

    /// Catches: a panic in answer to what the root's other window passes on,
    /// taken for one that ends the application: that window has none to ask.
    #[test]
    fn the_applications_policy_is_that_of_the_window_that_hears_for_its_root() {
        let _lock = super::super::harness::exclusive();
        let host = super::super::test_support::TestWindow::top_level_class();
        for (policy, contains) in
            [(PanicPolicy::ReportAndContinue, true), (PanicPolicy::Terminate, false)]
        {
            let heard = Rc::default();
            let mut application = Application::new(
                Draft::new(Rc::clone(&heard)),
                Window::new("draft", Size::new(200, 100)),
            );
            application.set_panic_policy(policy);
            CONTAINED.set(None);
            let told = |_: &mut EmbeddedRoot<'_>| {
                tell_top_level_windows(WM_ENDSESSION, 1);
                assert_eq!(*heard.borrow(), [Lifecycle::Terminating], "{policy:?}");
                assert_eq!(CONTAINED.get(), Some(contains), "{policy:?}");
            };
            crate::WindowsPlatform::new().embed(host.hwnd, &mut application, told).unwrap();
        }
    }

    /// Sends `message` as Windows does: to every top-level window of the
    /// framework's on this thread, shown or not. (The system's own windows on
    /// it are left alone.)
    fn tell_top_level_windows(message: u32, wparam: usize) {
        for window in top_level_windows("Framework") {
            // SAFETY: a message of the system's without pointers.
            unsafe { SendMessageW(window, message, wparam, 0) };
        }
    }

    /// This thread's top-level windows of a class named like `class`, shown
    /// or not.
    fn top_level_windows(class: &str) -> Vec<HWND> {
        unsafe extern "system" fn collect(hwnd: HWND, found: isize) -> i32 {
            let mut name = [0_u16; 64];
            // SAFETY: a live window and a buffer of the length passed;
            // `found` is the pair below, for the call it was passed to.
            unsafe {
                let length = GetClassNameW(hwnd, name.as_mut_ptr(), 64);
                let name = String::from_utf16_lossy(&name[..usize::try_from(length).unwrap_or(0)]);
                let (class, windows) = &mut *(found as *mut (&str, Vec<HWND>));
                if name.contains(*class) {
                    windows.push(hwnd);
                }
            }
            1
        }
        let mut found = (class, Vec::<HWND>::new());
        // SAFETY: `collect` is called before this returns, with the pointer to
        // `found`, which nothing else uses until then.
        unsafe {
            let thread = windows_sys::Win32::System::Threading::GetCurrentThreadId();
            EnumThreadWindows(thread, Some(collect), (&raw mut found) as isize);
        }
        found.1
    }

    /// Runs `f` on the runtime of `root`'s tree.
    fn with_root<R>(
        root: &EmbeddedRoot<'_>,
        f: impl FnOnce(&mut super::super::runtime::Runtime) -> R,
    ) -> R {
        super::super::context::with_runtime(root.hwnd(), f).unwrap()
    }

    /// Catches: dark mode, text size and the session's end, which Windows
    /// tells top-level windows, kept from an application whose only window is
    /// a child of a host's.
    #[test]
    fn a_root_in_a_hosts_window_hears_what_only_top_level_windows_are_told() {
        use rustnative_core::{Scalar, environment::keys::TEXT_SCALE};

        let host = super::super::test_support::TestWindow::top_level_class();
        let heard: Rc<RefCell<Vec<Lifecycle>>> = Rc::default();
        let mut application = Application::new(
            Draft::new(Rc::clone(&heard)),
            Window::new("draft", Size::new(200, 100)),
        );
        crate::WindowsPlatform::new()
            .embed(host.hwnd, &mut application, |root| {
                let scale = |set: Option<Scalar>| {
                    with_root(root, |runtime| {
                        runtime.with_application(|application| {
                            if let Some(set) = set {
                                application.set_environment(&TEXT_SCALE, set);
                            }
                            application.environment_for(WindowId::PRIMARY, &TEXT_SCALE)
                        })
                    })
                };
                // One that nobody can have set.
                assert_eq!(scale(Some(Scalar::new(3.0))), Scalar::new(3.0));
                tell_top_level_windows(WM_SETTINGCHANGE, 0);
                assert_eq!(scale(None), super::super::host_traits::read().text_scale);

                tell_top_level_windows(WM_ENDSESSION, 1);
                assert_eq!(*heard.borrow(), [Lifecycle::Terminating], "told once");
            })
            .unwrap();
    }

    /// Catches: an application with a root in a host's window and a window of
    /// its own, told of the session's end by both.
    #[test]
    fn a_root_and_a_window_beside_it_hear_the_session_end_once() {
        let host = super::super::test_support::TestWindow::top_level_class();
        let (root, second) = (Rc::default(), Rc::default());
        let mut application = Application::new(
            Draft::new(Rc::clone(&root)),
            Window::new("draft", Size::new(200, 100)),
        );
        application.open_window(
            Draft::new(Rc::clone(&second)),
            Window::new("second", Size::new(200, 100)),
            None,
        );
        crate::WindowsPlatform::new()
            .embed(host.hwnd, &mut application, |_| {
                tell_top_level_windows(WM_ENDSESSION, 1);
                assert_eq!(*root.borrow(), [Lifecycle::Terminating]);
                assert_eq!(*second.borrow(), [Lifecycle::Terminating]);
            })
            .unwrap();
    }

    /// Catches: the hidden window left behind by a root that closed, hearing
    /// for a window that is gone.
    #[test]
    fn the_window_that_hears_for_a_root_goes_with_it() {
        let host = super::super::test_support::TestWindow::top_level_class();
        let ears = || top_level_windows(super::super::ear::EAR_CLASS_NAME).len();
        let mut application = Application::new(Empty, Window::new("root", Size::new(200, 100)));
        crate::WindowsPlatform::new()
            .embed(host.hwnd, &mut application, |root| {
                assert_eq!(ears(), 1);
                for ear in top_level_windows(super::super::ear::EAR_CLASS_NAME) {
                    // SAFETY: a live window, and a message without parameters.
                    unsafe { SendMessageW(ear, WM_CLOSE, 0, 0) };
                }
                assert_eq!(ears(), 1, "it hears as long as its root is there");
                let hwnd = root.hwnd();
                // SAFETY: the live root, and a message without parameters.
                unsafe { SendMessageW(hwnd, WM_CLOSE, 0, 0) };
                assert!(!is_window(hwnd), "closed");
                assert_eq!(ears(), 0, "gone with it, while the host goes on");
            })
            .unwrap();

        let mut application = Application::new(Empty, Window::new("root", Size::new(200, 100)));
        crate::WindowsPlatform::new().embed(host.hwnd, &mut application, |_| ()).unwrap();
        assert_eq!(ears(), 0, "gone with the run");
    }

    thread_local! {
        /// The windows that were told of a changed setting, once for each time.
        static TOLD: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    }

    unsafe extern "system" fn told(
        hwnd: HWND,
        message: u32,
        wparam: usize,
        lparam: isize,
        _id: usize,
        _data: usize,
    ) -> isize {
        if message == WM_SETTINGCHANGE {
            TOLD.with_borrow_mut(|told| told.push(hwnd));
        }
        // SAFETY: the message unchanged, to the next procedure of the chain.
        unsafe { windows_sys::Win32::UI::Shell::DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    /// Catches: two trees in one host, of which one is told twice what the
    /// other is not told at all.
    #[test]
    fn two_roots_in_one_host_are_each_told_once() {
        let host = super::super::test_support::TestWindow::top_level_class();
        let (first, second) = (Rc::default(), Rc::default());
        let guest = |heard: &Rc<RefCell<Vec<Lifecycle>>>| {
            Application::new(
                Draft::new(Rc::clone(heard)),
                Window::new("draft", Size::new(200, 100)),
            )
        };
        let (mut one, mut other) = (guest(&first), guest(&second));
        crate::WindowsPlatform::new()
            .embed(host.hwnd, &mut one, |one| {
                crate::WindowsPlatform::new()
                    .embed(host.hwnd, &mut other, |other| {
                        let mut roots = [one.hwnd(), other.hwnd()];
                        for root in roots {
                            // SAFETY: a live window of this thread, and a
                            // procedure that outlives it.
                            let watched = unsafe {
                                windows_sys::Win32::UI::Shell::SetWindowSubclass(
                                    root,
                                    Some(told),
                                    1,
                                    0,
                                )
                            };
                            assert_ne!(watched, 0);
                        }
                        tell_top_level_windows(WM_SETTINGCHANGE, 0);
                        let mut told = TOLD.take();
                        told.sort_unstable();
                        roots.sort_unstable();
                        assert_eq!(told, roots, "a changed setting");

                        tell_top_level_windows(WM_ENDSESSION, 1);
                        assert_eq!(*first.borrow(), [Lifecycle::Terminating]);
                        assert_eq!(*second.borrow(), [Lifecycle::Terminating]);
                    })
                    .unwrap();
            })
            .unwrap();
    }

    /// Takes a controller's input, and keeps that and its window's sizes.
    struct Player {
        heard: Rc<RefCell<Vec<Event>>>,
    }

    impl Component for Player {
        type Props = Rc<RefCell<Vec<Event>>>;
        type Message = ();
        fn new(heard: Self::Props) -> Self {
            Self { heard }
        }
        fn props(&self) -> &Self::Props {
            &self.heard
        }
        fn set_props(&mut self, heard: Self::Props) {
            self.heard = heard;
        }
        fn view(&self) -> Node {
            Node::column("pad", [Node::label("text", "in a host's window")])
                .with_input(rustnative_core::InputInterest::new().gamepad())
        }
        fn update(&mut self, event: Event) {
            if matches!(event, Event::Gamepad { .. } | Event::WindowResized { .. }) {
                self.heard.borrow_mut().push(event);
            }
        }
    }

    /// Catches: a tree in a host's window laid out for the scale of the
    /// monitor it was made on, after its host moved to one of another.
    #[test]
    fn a_root_follows_its_host_to_a_monitor_of_another_scale() {
        use super::super::dpi::force_dpi;

        let host = super::super::test_support::TestWindow::top_level_class();
        let heard: Rc<RefCell<Vec<Event>>> = Rc::default();
        let mut application = Application::new(
            Player::new(Rc::clone(&heard)),
            Window::new("player", Size::new(300, 150)),
        );
        let before = force_dpi(96);
        crate::WindowsPlatform::new()
            .embed(host.hwnd, &mut application, |root| {
                root.set_bounds(0, 0, 300, 150);
                drop(before);
                let _now = force_dpi(144);
                heard.borrow_mut().clear();
                // SAFETY: the root, and a message without parameters: what
                // Windows sends it then.
                unsafe { SendMessageW(root.hwnd(), WM_DPICHANGED_AFTERPARENT, 0, 0) };
                let resized =
                    Event::WindowResized { window: WindowId::PRIMARY, size: Size::new(200, 100) };
                assert_eq!(*heard.borrow(), [resized]);
                assert_eq!(with_root(root, |runtime| runtime.renderer.scale_dpi()), 144);
            })
            .unwrap();
    }

    /// Catches: a tree in a host's window that gets nothing from a controller,
    /// because the active window is the host's and never the root.
    #[test]
    fn a_root_in_the_active_window_has_the_controller() {
        use rustnative_core::{GamepadInput, GamepadSource, GamepadState};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;

        use super::super::input::gamepad::{GAMEPAD_TIMER_ID, GamepadInputState};

        struct Pad;
        impl GamepadSource for Pad {
            fn slots(&self) -> u32 {
                1
            }
            fn poll(&mut self, _slot: u32) -> Option<GamepadState> {
                Some(GamepadState::new())
            }
        }

        let host = super::super::test_support::TestWindow::new_top_level();
        let heard: Rc<RefCell<Vec<Event>>> = Rc::default();
        let mut application = Application::new(
            Player::new(Rc::clone(&heard)),
            Window::new("player", Size::new(300, 150)),
        );
        crate::WindowsPlatform::new()
            .embed(host.hwnd, &mut application, |root| {
                with_root(root, |runtime| {
                    runtime.input.gamepad = GamepadInputState::with_source(Box::new(Pad));
                });
                heard.borrow_mut().clear();
                // SAFETY: a live window of this thread, and a timer's message
                // to another.
                unsafe {
                    SetActiveWindow(host.hwnd);
                    SendMessageW(root.hwnd(), WM_TIMER, GAMEPAD_TIMER_ID, 0);
                }
                let connected = Event::Gamepad {
                    target: rustnative_core::NodeId::from_key("pad"),
                    gamepad: 0,
                    input: GamepadInput::Connected,
                };
                assert_eq!(*heard.borrow(), [connected]);
            })
            .unwrap();
    }

    /// Catches: a tree told that it is 0 by 0, laid out for that, and in a
    /// window that shares the monitor no more, as its host is minimized and
    /// lays out what is in it.
    #[test]
    fn a_root_in_a_minimized_host_keeps_what_it_comes_back_to() {
        use rustnative_core::{Scalar, WindowMode, keys};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, ShowWindow,
        };

        let host = super::super::test_support::TestWindow::new_top_level();
        let show = |how| {
            // SAFETY: a live window of this thread.
            unsafe { ShowWindow(host.hwnd, how) };
        };
        let heard: Rc<RefCell<Vec<Event>>> = Rc::default();
        let mut application = Application::new(
            Player::new(Rc::clone(&heard)),
            Window::new("player", Size::new(300, 150)),
        );
        let resized = |width, height| Event::WindowResized {
            window: WindowId::PRIMARY,
            size: Size::new(width, height),
        };
        let _scale = super::super::dpi::force_dpi(96);
        crate::WindowsPlatform::new()
            .embed(host.hwnd, &mut application, |root| {
                let text = || {
                    let node = rustnative_core::NodeId::from_key("text");
                    let text = with_root(root, |runtime| {
                        runtime
                            .renderer
                            .registry
                            .get(node)
                            .map(super::super::registry::NativeObject::hwnd)
                    });
                    let rect = super::super::util::window_rect(text.unwrap()).unwrap();
                    (rect.right - rect.left, rect.bottom - rect.top)
                };
                // As if the host were snapped, which no desktop has to be for this.
                let split = WindowMode::Split { fraction: Scalar::new(0.5) };
                let mode = |set: bool| {
                    with_root(root, |runtime| {
                        runtime.with_application(|application| {
                            if set {
                                application.set_window_environment(
                                    WindowId::PRIMARY,
                                    &keys::WINDOW_MODE,
                                    split,
                                );
                            }
                            application.environment_for(WindowId::PRIMARY, &keys::WINDOW_MODE)
                        })
                    })
                };
                root.set_bounds(0, 0, 300, 150);
                let laid_out = text();
                assert_eq!(mode(true), split);
                show(SW_SHOWMINNOACTIVE);
                heard.borrow_mut().clear();
                root.set_bounds(0, 0, 0, 0);
                tell_top_level_windows(WM_SETTINGCHANGE, 0);
                with_root(root, super::super::runtime::Runtime::relayout);
                assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
                assert_eq!(text(), laid_out, "laid out as it was");
                assert_eq!(mode(false), split, "the mode it comes back to");

                // A size of its own is one, also there: it may stay.
                root.set_bounds(0, 0, 200, 100);
                assert_eq!(*heard.borrow(), [resized(200, 100)]);
                show(SW_SHOWNOACTIVATE);
                root.set_bounds(0, 0, 300, 150);
                assert_eq!(heard.borrow().last(), Some(&resized(300, 150)));
                assert_eq!(mode(false), WindowMode::Full, "asked again");
            })
            .unwrap();
    }

    /// Started from inside one of the backend's own callbacks, a guest is
    /// refused rather than run on top of the state that callback holds.
    #[test]
    fn a_guest_started_inside_a_callback_is_refused() {
        let _lock = super::super::harness::exclusive();
        let mut application = Application::new(Empty, Window::new("inner", Size::new(200, 100)));
        let arrived = std::rc::Rc::new(Cell::new(false));
        let refused = super::super::context::exclusive(|| {
            // Work the outer callback postponed is its own: the refused
            // guest's teardown must not drop it (re-review 2, finding 4).
            let arrived = arrived.clone();
            super::super::context::when_free("test", std::ptr::null_mut(), move || {
                arrived.set(true);
            });
            crate::WindowsPlatform::new().with_external(&mut application, |_| ())
        })
        .unwrap();
        assert!(matches!(refused, Err(Error::Reentered)), "{refused:?}");
        assert_eq!(HOST_LOOPS.with(Cell::get), 0);
        assert!(arrived.get(), "the refused guest dropped the outer callback's queued work");
    }

    /// Each resize renders a foreign node of a kind nobody registered, so
    /// each records a new error over the last.
    struct Failing {
        resized: u32,
    }
    impl Component for Failing {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self { resized: 0 }
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            if self.resized == 0 {
                return Node::label("x", "fine");
            }
            Node::column(
                "root",
                [Node::foreign(
                    "missing",
                    format!("missing-{}", self.resized),
                    rustnative_core::LayoutStyle::new(),
                )],
            )
        }
        fn update(&mut self, event: Event) {
            if let Event::WindowResized { .. } = event {
                self.resized += 1;
            }
        }
    }

    /// An error read from an embedded root is the caller's: a resize that
    /// records another (sent synchronously, from inside the host's code)
    /// cannot free the one already read (re-review 2, finding 1).
    // L6-F54
    #[test]
    fn an_error_read_before_a_resize_that_records_another_stays_readable() {
        let _lock = super::super::harness::exclusive();
        let host = super::super::test_support::TestWindow::top_level_class();
        let mut application =
            Application::new(Failing::new(()), Window::new("root", Size::new(200, 100)));
        crate::WindowsPlatform::new()
            .embed(host.hwnd, &mut application, |root| {
                root.set_bounds(0, 0, 120, 80);
                let first: Option<Error> = root.error();
                let first = first.map(|error| error.to_string()).unwrap_or_default();
                assert!(first.contains("missing-"), "the resize recorded an error: {first:?}");
                root.set_bounds(0, 0, 160, 90);
                let second = root.error().map(|error| error.to_string()).unwrap_or_default();
                assert_ne!(first, second, "the second resize recorded a new error");
                // Still the caller's value, after the error it was read from was replaced.
                assert!(first.contains("missing-"), "{first:?}");
            })
            .unwrap();
    }

    /// Guest-runtime mode: closing the primary window under a host's loop
    /// records the finish for the host and posts no `WM_QUIT` into a loop
    /// the framework does not own.
    #[test]
    fn under_a_host_loop_the_primary_window_closing_finishes_without_quitting() {
        let _lock = super::super::harness::exclusive();
        let mut application = Application::new(Empty, Window::new("guest", Size::new(200, 100)));
        crate::WindowsPlatform::new()
            .with_external(&mut application, |guest| {
                let primary = guest.primary().unwrap();
                assert_eq!(guest.finished(), None);
                // SAFETY: posting to a live window of this thread.
                unsafe { PostMessageW(primary, WM_CLOSE, 0, 0) };
                let mut message = MSG::default();
                let mut saw_quit = false;
                for _ in 0..1_000 {
                    // SAFETY: `message` is writable.
                    if unsafe {
                        PeekMessageW(&raw mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE)
                    } == 0
                    {
                        break;
                    }
                    saw_quit |= message.message == WM_QUIT;
                    if !guest.handle_message(&message).unwrap() {
                        // SAFETY: an ordinary retrieved message.
                        unsafe {
                            windows_sys::Win32::UI::WindowsAndMessaging::TranslateMessage(
                                &raw const message,
                            );
                            windows_sys::Win32::UI::WindowsAndMessaging::DispatchMessageW(
                                &raw const message,
                            );
                        }
                    }
                }
                assert_eq!(guest.finished(), Some(0));
                assert!(!saw_quit, "no WM_QUIT reached the host's loop");
                assert!(guest.error().is_none());
            })
            .unwrap();
    }
}
