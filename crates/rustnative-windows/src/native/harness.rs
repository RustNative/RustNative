//! A bounded driver for the real Win32 message loop, so the native backend
//! can be tested against actual windows.
//!
//! # Why this exists
//!
//! The standards audit's P1.17 finding is that the most failure-prone code
//! in this crate had no test at all:
//!
//! > The most failure-prone code is: HWND creation; synchronous Win32
//! > callbacks; `GWLP_USERDATA`; reentrancy; menus; modal windows;
//! > destruction ordering; GDI lifetime; COM; clipboard ownership; file
//! > dialogs; scheduler wakeups.
//!
//! and that the fix is real execution rather than a proxy for it:
//!
//! > Where GUI CI is difficult, use a dedicated Windows runner with
//! > deterministic scripted interactions rather than pretending
//! > compile-time tests cover native behavior.
//!
//! The obstacle was never the assertions — it was that `run_application`
//! blocks in `GetMessageW` until `WM_QUIT`, which a test cannot drive.
//! [`NativeHarness`] replaces only that outermost blocking loop with a
//! bounded `PeekMessageW` pump. Everything inside it — window creation,
//! every `WNDPROC`, reconciliation, layout, focus, task pumping, the panic
//! boundary — is the production code path, reached through the same
//! [`message_loop::handle_message`] the real loop calls. A harness with its
//! own dispatch would test the harness.
//!
//! # What these tests are and are not
//!
//! They create genuine top-level `WS_OVERLAPPEDWINDOW` windows and show
//! them, because that is the thing under test: message-only windows (which
//! `test_support` provides for the narrower unit tests) never receive
//! `WM_SIZE`, never participate in focus, and never own a menu. The
//! consequence is that these tests need an interactive window station —
//! true on a developer's machine and on GitHub's `windows-latest` runner,
//! not true under a service account.
//!
//! # Serialization
//!
//! Rust's test harness runs tests concurrently in one process, and three
//! things here are process-global: the window-class registry, the
//! `WindowId -> HWND` table in `native::window_handles` (which several
//! tests would key with `WindowId::PRIMARY` at once), and the GDI/USER
//! handle quota that the resource-lifecycle test measures against. Every
//! harness therefore takes a process-wide lock for its lifetime, making
//! these tests sequential with respect to each other while leaving the rest
//! of the suite parallel.

use std::cell::Cell;
use std::io::Write as _;
use std::time::Duration;

use rustnative_core::{Application, NodeId, WindowId};
use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::System::StationsAndDesktops::{
    GetProcessWindowStation, GetUserObjectInformationW, HWINSTA, UOI_NAME,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowExW, GetClassNameW, HWND_MESSAGE, IsWindow, MSG, PM_REMOVE,
    PeekMessageW, SendMessageW, WM_CLOSE, WM_COMMAND, WM_KEYDOWN, WM_TIMER,
};

use super::message_loop::{LoopStep, handle_message, register_window_classes};
use super::registry::NativeObject;
use super::runtime::{OwnedRegistry, Runtime, Stage, WindowRegistry};
use super::turns::Turns;
use super::util::module_instance;
use crate::Error;

/// How many messages one [`NativeHarness::pump`] will process before giving
/// up.
///
/// A bound rather than "until the queue is empty" because some of what
/// these tests exercise is *self-sustaining*: a window that recreates
/// itself, or a scheduler wake that queues another wake, would spin
/// forever. Hitting the bound fails the test with a clear message instead
/// of hanging CI. It is generous — a full window creation with a populated
/// tree is a few dozen messages — so no legitimate scenario approaches it.
const MAX_MESSAGES_PER_PUMP: usize = 4_000;

/// Resumes in a row, and nothing else, after which
/// [`NativeHarness::try_pump`] takes the queue for drained but for a busy
/// task's continuation — only while tasks are ready and no deferred work
/// waits (R6).
const BUSY_PUMPS: usize = 64;

/// How long an empty queue may wait for a window's deferred work or
/// outstanding resume before the pump fails (S3): many timer ticks.
const QUIET_LIMIT_MS: usize = 1_000;

/// The process-wide lock described in the module documentation. One test may
/// have it for ten minutes while others wait; the slowest known takes four
/// (`native_uia_no_client_reaches_a_component_behind_a_dialog`, on a desktop
/// nobody looks at).
pub(crate) static TURNS: Turns = Turns::new(Duration::from_secs(600));

thread_local! {
    /// How many [`Exclusive`]s this thread holds.
    static HELD: Held = const { Held(Cell::new(0)) };
}

/// A turn ends with its thread at the latest. A test that hands its window to
/// what it tests forgets the [`super::test_support::TestWindow`], and the
/// [`Exclusive`] in it.
///
/// What windows the thread still has go after that: Windows destroys them once
/// the thread has run to its end. So a test that forgets one sees to it that
/// it is destroyed.
struct Held(Cell<usize>);

impl Held {
    /// Counts `by` more, and answers how many there are then.
    fn change(by: isize) -> usize {
        HELD.with(|held| {
            held.0.set(held.0.get().checked_add_signed(by).expect("as many taken as given back"));
            held.0.get()
        })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if self.0.get() != 0 {
            drop(writeln!(std::io::stderr(), "{}", TURNS.pass_on_forgotten()));
        }
    }
}

/// The harness lock, held by this thread until dropped. Re-entrant on one
/// thread: a harness that creates a [`super::test_support::TestWindow`], or
/// a test that holds one and attaches a harness, takes it again without
/// waiting for itself (M2).
pub(crate) struct Exclusive(std::marker::PhantomData<*const ()>);

impl Drop for Exclusive {
    fn drop(&mut self) {
        if Held::change(-1) == 0 {
            TURNS.pass_on();
        }
    }
}

/// Holds the harness lock: every harness and every
/// [`super::test_support::TestWindow`] takes it, so a test cannot forget to
/// (M2). For a test that measures a process-wide quantity (the USER-object
/// count), and for every test that creates or destroys USER objects (menus)
/// some other way, so that such a measurement sees none of them.
pub(crate) fn exclusive() -> Exclusive {
    if Held::change(0) == 0 {
        TURNS.take();
    }
    Held::change(1);
    Exclusive(std::marker::PhantomData)
}

/// The name of a window station.
pub(crate) fn station_name(station: HWINSTA) -> std::io::Result<String> {
    let mut name = [0_u16; 256];
    let size = u32::try_from(size_of_val(&name)).map_err(std::io::Error::other)?;
    // SAFETY: a window station handle, live or refused, and a buffer of the
    // size stated; the length needed is not asked for.
    let told = unsafe {
        GetUserObjectInformationW(
            station,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size,
            std::ptr::null_mut(),
        )
    };
    if told == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(String::from_utf16_lossy(name.split(|unit| *unit == 0).next().unwrap_or_default()))
}

/// The name of the window station this process is on, if Windows tells it, and
/// whether CI runs the tests: by the variable its runner sets, which no
/// person's PC has by chance (`CI` some do).
pub(crate) fn where_the_tests_run() -> (Option<String>, bool) {
    // SAFETY: no arguments; the handle is the process's and is not closed.
    let station = unsafe { GetProcessWindowStation() };
    let ci = std::env::var_os("GITHUB_ACTIONS").is_some_and(|value| value == "true");
    (station_name(station).ok(), ci)
}

/// Drives an [`Application`] through the real Win32 backend for a bounded
/// number of messages.
pub(crate) struct NativeHarness {
    /// Owned as `run_application` owns it (`OwnedRegistry`): dropping it
    /// destroys the windows this harness created and discards what was
    /// postponed for them, so a second harness on the same thread starts
    /// clean.
    registry: OwnedRegistry,
    /// Dropped after `registry`: empties the thread's queue of what the
    /// teardown posted.
    _drain: DrainQueue,
    /// Set once `WM_QUIT` has been seen, so a test can assert that the
    /// backend asked to exit (the panic boundary's observable effect).
    quit: bool,
    /// Declared after `registry` so it is dropped after it, as in
    /// `run_application`.
    _ole: super::app::OleApartment,
    /// After everything that is torn down, and while no other harness runs.
    _failures: NoFailures,
    _lock: Exclusive,
}

/// Empties this thread's queue when it is dropped. What is left there is
/// removed without dispatching, except what is for COM's own window: a call
/// of another thread's into an object of this one, which is answered. A lost
/// one of UI Automation's had Windows refuse the providers of every later
/// window of the thread.
struct DrainQueue;

/// Whether `hwnd` is the window COM has on this thread for the calls into it
/// (<https://learn.microsoft.com/windows/win32/com/single-threaded-apartments>).
fn is_coms(hwnd: HWND) -> bool {
    let mut name = [0; 32];
    // SAFETY: a writable buffer of the length given; a null or dead window
    // has no class, which is an answer.
    let length = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), 32) };
    let name = &name[..usize::try_from(length).unwrap_or_default()];
    String::from_utf16_lossy(name) == "OleMainThreadWndClass"
}

/// The window COM has on this thread for the calls into it.
pub(crate) fn com_window() -> Option<HWND> {
    let class = crate::ffi::wide_string("OleMainThreadWndClass");
    let mut before = std::ptr::null_mut();
    loop {
        // SAFETY: a class name that outlives the call; message-only windows,
        // after the one found before.
        let window =
            unsafe { FindWindowExW(HWND_MESSAGE, before, class.as_ptr(), std::ptr::null()) };
        if window.is_null() {
            // SAFETY: any value may be asked about.
            if before.is_null() || unsafe { IsWindow(before) } != 0 {
                return None;
            }
            // `before` was another thread's and is gone: from the start.
        } else if super::context::window_thread(window) == super::context::current_thread() {
            return Some(window);
        }
        before = window;
    }
}

/// Leaves COM on this thread until the thread ends, for a call that comes
/// once a harness is over: the next one here answers it, already while it
/// waits for its turn. An application's run takes COM along (`OWED.md` says
/// what that costs, either way).
fn keep_com() {
    thread_local! {
        static KEPT: Cell<bool> = const { Cell::new(false) };
    }
    if !KEPT.replace(true) {
        std::mem::forget(crate::ffi::Apartment::single_threaded());
    }
}

impl Drop for DrainQueue {
    fn drop(&mut self) {
        let mut message = MSG::default();
        // SAFETY: `message` is writable.
        while unsafe { PeekMessageW(&raw mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0
        {
            if is_coms(message.hwnd) {
                // SAFETY: the message just removed. The registry of this
                // harness is gone, and its windows and runtimes with it: a
                // provider that is asked says so, and no handler of theirs
                // runs.
                unsafe { DispatchMessageW(&raw const message) };
            }
        }
    }
}

/// Fails a test in which a best-effort call failed, the teardown's included.
/// A test that expects one takes it first (`win32::failures`).
struct NoFailures;

impl Drop for NoFailures {
    fn drop(&mut self) {
        let failures = super::win32::failures();
        assert!(failures.is_empty() || std::thread::panicking(), "{failures:#?}");
    }
}

impl NativeHarness {
    /// The registry, read between messages.
    /// Answers `f` from the registry, between pumps (when no callback
    /// holds it); see `OwnedRegistry::get`.
    fn registry<R: Default>(&self, f: impl FnOnce(&WindowRegistry) -> R) -> R {
        self.registry.get(f).unwrap_or_default()
    }

    /// Attaches to `application`, creating every window it currently wants
    /// open, and pumps until the UI has settled.
    ///
    /// # Safety
    ///
    /// `application` must outlive the returned harness. In practice this
    /// means declaring it as a local *before* the harness in the same test
    /// function, so drop order guarantees it — the same obligation
    /// `WindowRegistry::new` documents and `run_application` discharges by
    /// owning both in one stack frame.
    ///
    /// # Panics
    ///
    /// Panics if window-class registration or initial window creation
    /// fails, both of which are test-environment failures rather than
    /// conditions under test.
    pub(crate) unsafe fn attach(application: &mut Application) -> Self {
        let lock = exclusive();
        // What failed before this harness is another test's.
        super::win32::failures();
        register_window_classes(module_instance())
            .expect("registering this backend's window classes must succeed");

        keep_com();
        let ole = super::app::OleApartment::enter();
        // SAFETY: forwarded from this function's own contract above.
        let registry = unsafe { OwnedRegistry::new(application, std::ptr::null_mut()) };
        let mut harness = Self {
            registry,
            _drain: DrainQueue,
            quit: false,
            _ole: ole,
            _failures: NoFailures,
            _lock: lock,
        };
        // Through the one entry, as `run_application` does.
        harness
            .registry
            .with(WindowRegistry::sync)
            .expect("no callback holds the state while a harness attaches")
            .expect("bringing up the application's initial windows");
        harness.pump();
        harness
    }

    /// Processes every message currently queued for this thread, then
    /// returns.
    ///
    /// # Panics
    ///
    /// Panics if the queue does not drain within [`MAX_MESSAGES_PER_PUMP`]
    /// messages, or if the backend reports a native error.
    pub(crate) fn pump(&mut self) {
        self.try_pump().expect("pumping the native message loop must not fail");
    }

    /// Pumps like [`Self::pump`], returning how many messages it handled —
    /// the probe for "no wakes while idle" (`PLAN.md` Milestone 54).
    pub(crate) fn pump_counting(&mut self) -> Vec<u32> {
        let mut seen = Vec::new();
        self.each_message(|message, handled| {
            if !handled {
                seen.push(message.message);
            }
        });
        seen
    }

    /// Pumps like [`Self::pump`], and shows `see` each message just before it
    /// is handled (`false`) and just after (`true`).
    pub(crate) fn pump_seeing(&mut self, see: impl FnMut(&MSG, bool)) {
        self.each_message(see);
        self.pump();
    }

    fn each_message(&mut self, mut see: impl FnMut(&MSG, bool)) {
        let mut message = MSG::default();
        for _ in 0..MAX_MESSAGES_PER_PUMP {
            // SAFETY: as in `try_pump`.
            let available =
                unsafe { PeekMessageW(&raw mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) }
                    != 0;
            if !available {
                break;
            }
            see(&message, false);
            let step = handle_message(&message).expect("pumping must not fail");
            see(&message, true);
            if step == LoopStep::Quit {
                self.quit = true;
                break;
            }
        }
    }

    /// [`Self::pump`], surfacing a backend error instead of panicking on
    /// it — used by the tests that deliberately drive a failure path.
    ///
    /// A task that keeps waking itself keeps one resume of its window
    /// posted for as long as nothing else waits (`runtime::resume_tasks`):
    /// [`BUSY_PUMPS`] resumes in a row, with nothing else between them,
    /// count as drained, but only while every window's continuation is for
    /// ready tasks alone (R6). Deferred work posts the same resume, and an
    /// endless deferred loop or an unfinished backlog must still hit the
    /// panic below rather than pass as drained. The tasks timer, the same
    /// resume while paint waits, counts as one too.
    ///
    /// An empty queue is drained only when no live window has deferred
    /// work or a resume outstanding: the timer's resume arrives a tick
    /// later, and returning before it would pass a backlog as done (S3).
    /// The harness waits for it, and fails loudly after [`QUIET_LIMIT_MS`]
    /// of an empty queue, since by then the continuation was lost.
    pub(crate) fn try_pump(&mut self) -> Result<(), Error> {
        let mut message = MSG::default();
        let mut busy = 0;
        let mut handled = 0;
        let mut quiet_ms = 0;
        while handled < MAX_MESSAGES_PER_PUMP {
            // SAFETY: `message` is a valid, exclusively borrowed `MSG` for
            // `PeekMessageW` to write into; a null `hWnd` filter is the
            // documented way to retrieve messages for every window owned by
            // this thread, and `PM_REMOVE` takes them off the queue exactly
            // as `GetMessageW` would.
            let available =
                unsafe { PeekMessageW(&raw mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) }
                    != 0;
            if !available {
                if !self.work_still_coming() {
                    return Ok(());
                }
                assert!(
                    quiet_ms < QUIET_LIMIT_MS,
                    "the native message queue did not drain: it stayed empty for \
                     {QUIET_LIMIT_MS} ms while a window still had deferred work or a resume \
                     outstanding, so its continuation was lost"
                );
                quiet_ms += 1;
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            quiet_ms = 0;
            handled += 1;
            let resume = (message.message == super::WM_FRAMEWORK_SCHEDULE
                && message.wParam == super::SCHEDULE_RESUME)
                || (message.message == WM_TIMER
                    && message.wParam == super::runtime::TASKS_TIMER_ID);
            busy = if resume { busy + 1 } else { 0 };
            if handle_message(&message)? == LoopStep::Quit {
                self.quit = true;
                return Ok(());
            }
            if busy >= BUSY_PUMPS && self.only_ready_tasks_continue() {
                return Ok(());
            }
        }
        panic!(
            "the native message queue did not drain within {MAX_MESSAGES_PER_PUMP} messages, \
             which means something in the backend is generating messages faster than they are \
             consumed"
        );
    }

    /// Handles one message after another until `done`, and leaves the rest
    /// in the queue: what is asked then finds the application between two.
    /// `by_host` dispatches the framework's own message as a host's loop that
    /// knows nothing of it does.
    pub(crate) fn pump_until(by_host: bool, done: impl Fn() -> bool) {
        let mut message = MSG::default();
        for _ in 0..MAX_MESSAGES_PER_PUMP {
            if done() {
                return;
            }
            // SAFETY: as in `try_pump`.
            let available =
                unsafe { PeekMessageW(&raw mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) }
                    != 0;
            if !available {
                // A task is run by another thread, which posts a message.
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            if by_host && message.message == super::WM_FRAMEWORK_SCHEDULE {
                // SAFETY: a message just taken off this thread's queue.
                unsafe { DispatchMessageW(&raw const message) };
                continue;
            }
            let step = handle_message(&message).expect("pumping must not fail");
            assert_ne!(step, LoopStep::Quit, "the application goes on");
        }
        let state = super::test_support::who_has_what();
        panic!("it did not come about within {MAX_MESSAGES_PER_PUMP} messages: {state}");
    }

    /// Whether a live window has deferred work or a resume outstanding: its
    /// next pump is still to come (S3).
    fn work_still_coming(&self) -> bool {
        self.live_window_ids().into_iter().any(|id| {
            self.with_runtime(id, |runtime| {
                let window = runtime.window_id;
                runtime.with_application(|application| {
                    application.has_deferred_work(window)
                        || application
                            .scheduler_for(window)
                            .is_some_and(rustnative_core::Scheduler::resume_outstanding)
                })
            })
        })
    }

    /// Whether some window has tasks ready and none has deferred work: the
    /// only state in which a stream of resumes is a busy task's, not a
    /// backlog that has not drained (R6).
    fn only_ready_tasks_continue(&self) -> bool {
        let (ready, deferred) =
            self.live_window_ids().into_iter().fold((false, false), |(ready, deferred), id| {
                self.with_runtime(id, |runtime| {
                    let window = runtime.window_id;
                    runtime.with_application(|application| {
                        (
                            ready || application.has_ready_tasks_for(window),
                            deferred || application.has_deferred_work(window),
                        )
                    })
                })
            });
        ready && !deferred
    }

    /// Whether `WM_QUIT` has been seen — the backend's way of asking the
    /// application to exit.
    pub(crate) fn quit_requested(&self) -> bool {
        self.quit
    }

    /// Every window id the backend currently has a `Runtime` for, including
    /// ones already torn down (see [`Self::is_destroyed`]).
    pub(crate) fn window_ids(&self) -> Vec<WindowId> {
        let mut ids: Vec<_> = self.registry(|registry| registry.runtimes.keys().copied().collect());
        ids.sort_unstable_by_key(|id| id.get());
        ids
    }

    /// When the application is asked again to save what it persisted, on
    /// `SystemClock`.
    pub(crate) fn next_save(&self) -> Option<std::time::Duration> {
        self.registry(|registry| registry.save_timer.at())
    }

    /// The window ids the backend still considers live.
    pub(crate) fn live_window_ids(&self) -> Vec<WindowId> {
        let open = |id: &WindowId| self.stage(*id) == Some(Stage::Open);
        self.window_ids().into_iter().filter(open).collect()
    }

    /// Runs `f` against one window's `Runtime`.
    ///
    /// # Panics
    ///
    /// Panics if `id` names no window the backend created.
    pub(crate) fn with_runtime<R>(&self, id: WindowId, f: impl FnOnce(&Runtime) -> R) -> R {
        self.registry
            .get(|registry| registry.runtimes.get(&id).map(|runtime| f(runtime)))
            .flatten()
            .expect("the harness was asked about an unknown window, or inside a callback")
    }

    /// Runs `f` against one window's `Runtime` mutably — for tests that
    /// stand in a fake device (a controller source) or drive a backend
    /// entry point directly with a native structure of their own.
    ///
    /// # Panics
    ///
    /// Panics if `id` names no window the backend created.
    pub(crate) fn with_runtime_mut<R>(
        &mut self,
        id: WindowId,
        f: impl FnOnce(&mut Runtime) -> R,
    ) -> R {
        // Through the one entry, like any callback: what `f` sends is
        // postponed until it returns.
        let result = self
            .registry
            .with(|registry| {
                f(registry
                    .runtimes
                    .get_mut(&id)
                    .expect("the harness was asked about an unknown window"))
            })
            .expect("no callback holds the state between pumps");
        self.pump();
        result
    }

    /// Posts `message` to `hwnd` — through the queue, so it reaches the
    /// loop's pre-dispatch pass exactly as real input does — and pumps.
    pub(crate) fn post(&mut self, hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) {
        // SAFETY: `hwnd` is a live window owned by this thread;
        // `PostMessageW` takes no pointer arguments beyond it.
        let posted = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd, message, wparam, lparam)
        } != 0;
        assert!(posted, "posting a test message must succeed");
        self.pump();
    }

    /// Sends `message` to `hwnd` synchronously, then pumps whatever it
    /// caused to be posted.
    pub(crate) fn send(
        &mut self,
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> isize {
        // SAFETY: as in `post`.
        let result = unsafe { SendMessageW(hwnd, message, wparam, lparam) };
        self.pump();
        result
    }

    /// One window's native top-level `HWND`.
    pub(crate) fn hwnd(&self, id: WindowId) -> HWND {
        self.with_runtime(id, |runtime| runtime.window)
    }

    /// Whether the backend has torn this window's native window down.
    pub(crate) fn is_destroyed(&self, id: WindowId) -> bool {
        self.stage(id).is_none_or(|stage| stage == Stage::Destroyed)
    }

    fn stage(&self, id: WindowId) -> Option<Stage> {
        self.registry(|registry| registry.runtimes.get(&id).map(|runtime| runtime.stage))
    }

    /// The native error a window recorded, if any. This is what
    /// `run_application` collects and returns from `Platform::run`, so it
    /// is the same value a real application would see.
    pub(crate) fn error_for(&self, id: WindowId) -> Option<String> {
        // A failure reconciling the window set is the registry's
        // (`run_application` reports it the same way).
        self.with_runtime(id, |runtime| runtime.error.as_ref().map(ToString::to_string))
            .or_else(|| self.registry(|registry| registry.error.as_ref().map(ToString::to_string)))
    }

    /// The `HWND` realizing `key`'s node in `window`, if the backend
    /// created one.
    pub(crate) fn control(&self, window: WindowId, key: &str) -> Option<HWND> {
        self.with_runtime(window, |runtime| {
            let registry = &runtime.renderer.registry;
            // A root-component node's identity is its bare key; a child
            // component's is scoped, so it is found by its local key.
            registry.get(NodeId::from_key(key)).map(NativeObject::hwnd).or_else(|| {
                runtime
                    .renderer
                    .snapshot
                    .nodes()
                    .find(|node| node.id.local_key().as_deref() == Some(key))
                    .and_then(|node| registry.get(node.id))
                    .map(NativeObject::hwnd)
            })
        })
    }

    /// [`Self::control`], panicking with the node key when it is absent.
    ///
    /// # Panics
    ///
    /// Panics if no native object exists for `key`.
    pub(crate) fn expect_control(&self, window: WindowId, key: &str) -> HWND {
        self.control(window, key)
            .unwrap_or_else(|| panic!("no native control was realized for node {key:?}"))
    }

    /// Simulates activating a button: Win32 delivers a click as a
    /// `BN_CLICKED` notification to the control's parent, which is exactly
    /// what a real press produces.
    ///
    /// Sent rather than posted so the effect is observable the moment this
    /// returns, and sent to the control's *parent* because that is where
    /// Win32 addresses `WM_COMMAND`.
    ///
    /// # Panics
    ///
    /// Panics if `key` names no realized control.
    pub(crate) fn click(&mut self, window: WindowId, key: &str) {
        const BN_CLICKED: u16 = 0;
        let control = self.expect_control(window, key);
        // SAFETY: `control` is a live HWND from this window's registry, and
        // `GetParent` returns null only for a top-level window, which a
        // realized control never is; `wparam`/`lparam` are packed exactly as
        // `WM_COMMAND` documents for a control notification.
        let parent = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetParent(control) };
        let wparam = pack_notification(BN_CLICKED, 0);
        // SAFETY: `parent` is a live HWND owned by this backend; the
        // message and its parameters match `WM_COMMAND`'s documented shape
        // for a control notification, which `container_proc`/`window_proc`
        // already handle.
        unsafe {
            SendMessageW(parent, WM_COMMAND, wparam, control as LPARAM);
        }
        self.pump();
    }

    /// Simulates selecting a native menu item by its command id. Win32
    /// delivers these as a `WM_COMMAND` with a null `lParam` and a zero
    /// notification code, which is how `window_proc` distinguishes them
    /// from control notifications.
    pub(crate) fn select_menu_command(&mut self, window: WindowId, command_id: u16) {
        let hwnd = self.hwnd(window);
        // SAFETY: `hwnd` is this window's live top-level handle; the
        // parameters match `WM_COMMAND`'s documented menu shape.
        unsafe {
            SendMessageW(hwnd, WM_COMMAND, pack_notification(0, command_id), 0);
        }
        self.pump();
    }

    /// Sends a key press to the window, as Win32 would after a real
    /// keystroke.
    ///
    /// Posted rather than sent: `WM_KEYDOWN` is handled in the loop's
    /// *pre-dispatch* pass (see `message_loop::pre_dispatch`), not in
    /// `window_proc`, so it has to travel through the queue to be seen at
    /// all — which is itself part of what this exercises.
    pub(crate) fn press_key(&mut self, window: WindowId, virtual_key: u32) {
        let hwnd = self.hwnd(window);
        // SAFETY: `hwnd` is this window's live top-level handle;
        // `PostMessageW` takes no pointer arguments beyond it.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                hwnd,
                WM_KEYDOWN,
                virtual_key as WPARAM,
                0,
            );
        }
        self.pump();
    }

    /// Asks a window to close, exactly as its title-bar close button does.
    pub(crate) fn request_close(&mut self, window: WindowId) {
        let hwnd = self.hwnd(window);
        // SAFETY: `hwnd` is this window's live top-level handle.
        unsafe {
            SendMessageW(hwnd, WM_CLOSE, 0, 0);
        }
        self.pump();
    }

    /// Whether Win32 still recognizes `hwnd` as a window — the ground truth
    /// for "was this actually destroyed", independent of any bookkeeping
    /// this crate keeps.
    pub(crate) fn window_exists(hwnd: HWND) -> bool {
        // SAFETY: `IsWindow` is documented to accept any handle value,
        // including a stale or null one, and is the supported way to ask
        // this question.
        unsafe { IsWindow(hwnd) != 0 }
    }
}

/// Packs a `WM_COMMAND` `wParam` the way Win32 does: notification code in
/// the high word, control or menu id in the low word.
fn pack_notification(notification: u16, id: u16) -> WPARAM {
    (usize::from(notification) << 16) | usize::from(id)
}
