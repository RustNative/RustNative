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
//! its state written, as at the end of `Platform::run`. The guest is never the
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

use rustnative_core::{Application, WindowId};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MSG, PostQuitMessage, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
};

use super::app::OleApartment;
use super::message_loop::register_window_classes;
use super::runtime::Run;
use super::util::{is_window, module_instance};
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
        // SAFETY: `PostQuitMessage` takes an exit code and no pointers; it
        // only queues `WM_QUIT` so the loop unwinds through its ordinary
        // exit path.
        unsafe { PostQuitMessage(code) };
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
    // loop marker and OLE.
    run: Run<'a>,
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
        Ok(run(&mut guest))
    }

    fn start(application: &'a mut Application, parent: HWND) -> Result<Self, Error> {
        rustnative_core::log::set_error_log(crate::crash::log);
        register_window_classes(module_instance())?;
        let ole = OleApartment::enter();
        let host = HostLoop::enter();
        super::host_traits::apply(application, &super::host_traits::read());
        // The guest lives only in `run`'s stack frame and is dropped there:
        // nothing outside `run` can own it, and so nothing can forget it.
        let run = Run::start(application, parent)?;
        Ok(Self { run, _host: host, _ole: ole })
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
        super::message_loop::handle_for_host(message)
    }

    /// Whether the application asked to end — its primary window closed,
    /// or a native error — and with which code. The host decides what that
    /// means for its own loop, but should end it soon: after a panic the
    /// application's policy ends the run (`PanicPolicy::Terminate`), the
    /// framework only records it here, and the work it had queued for its
    /// windows is still delivered while the host keeps dispatching.
    #[must_use]
    pub fn finished(&self) -> Option<i32> {
        QUIT_REQUESTED.with(Cell::get)
    }

    /// The first native failure a window recorded, if any: a copy, the
    /// caller's to keep. (It used to be a borrow, which a later failure —
    /// recorded by a message sent while it was held — could free.)
    #[must_use]
    pub fn error(&self) -> Option<Error> {
        self.run
            .registry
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
            .registry
            .get(|registry| {
                registry
                    .runtimes
                    .get(&id)
                    .filter(|runtime| !runtime.destroyed)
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
        Ok(run(&mut root))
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
        // SAFETY: `hwnd` is the live root this value owns; a null
        // insert-after with `SWP_NOZORDER` is documented as "keep the
        // z-order".
        let moved = unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        best_effort(
            moved != 0,
            "SetWindowPos(embedded root)",
            "the root keeps its previous bounds",
        );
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

    /// The first native failure the embedded tree recorded, if any; see
    /// [`ExternalLoop::error`].
    #[must_use]
    pub fn error(&self) -> Option<Error> {
        self.host.error()
    }
}

impl Drop for EmbeddedRoot<'_> {
    fn drop(&mut self) {
        // The host's window stays; only the root is hidden before the
        // loop's teardown destroys it, so the host never paints a
        // half-destroyed child.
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;
    use std::sync::Arc;

    use rustnative_core::{
        Application, Component, ComponentContext, Event, Lifecycle, MemoryStateStore, Node,
        Persisted, Platform as _, Services, Size, StateStore as _, Window,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PM_REMOVE, PeekMessageW, PostMessageW, SendMessageW, WM_CLOSE, WM_ENDSESSION, WM_QUIT,
    };

    use super::*;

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
    /// proof is the `compile_fail` doctest on `WindowsPlatform::with_external`
    /// (the guest cannot leave the closure) and the guest having no public
    /// constructor. This checks the cleanup that soundness rests on.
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
        /// Whether a [`Draft`] panics once it has written.
        static FAILS: Cell<bool> = const { Cell::new(false) };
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
            if let Event::Lifecycle(lifecycle) = event {
                self.heard.borrow_mut().push(lifecycle);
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
                    // SAFETY: a number; the run ends once its window is up.
                    unsafe { PostQuitMessage(0) };
                    platform.run(&mut application).unwrap();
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
