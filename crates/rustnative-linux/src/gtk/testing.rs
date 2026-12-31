//! Driving the real GTK backend from tests.
//!
//! # One GTK thread
//!
//! GTK allows one main thread per process, and Rust's test harness runs
//! each test on a thread of its own. [`on_gtk`] therefore sends each test's
//! body to one dedicated thread that initialized GTK, runs it there, and
//! hands the result (or the panic) back. Tests are serialized on that
//! thread, which also serializes what is process-global in GTK — the
//! default display, its style providers, the focus.
//!
//! # The harness
//!
//! [`Harness`] replaces only the outermost blocking loop: it attaches the
//! same `Backend` `run` does, brings up the application's windows through
//! the same `WindowRegistry::sync`, and iterates GTK's main context in
//! bounded steps. Every signal, every queued work item, every render is the
//! production path.

use std::any::Any;
use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gtk::glib;
use gtk::prelude::*;
use rustnative_core::{Application, NodeId, WindowId};

use super::backend::{Backend, Running};
use super::registry::WindowRegistry;

type Job = Box<dyn FnOnce() + Send>;

fn gtk_thread() -> &'static Mutex<mpsc::Sender<Job>> {
    static SENDER: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("gtk".to_owned())
            .spawn(move || {
                // A display server that is still starting (WSLg after a cold
                // start) refuses the first connections; give it a moment.
                let started = Instant::now();
                while let Err(error) = super::app::init() {
                    assert!(
                        started.elapsed() < Duration::from_secs(10),
                        "GTK must initialize for the Linux backend's tests: run them under \
                         tools/linux-session.sh, which provides a display server ({error})"
                    );
                    std::thread::sleep(Duration::from_millis(200));
                }
                for job in receiver {
                    job();
                }
            })
            .expect("spawning the GTK thread");
        Mutex::new(sender)
    })
}

/// Runs `body` on the process's GTK thread and returns what it returned,
/// re-raising a panic on the calling thread.
pub(crate) fn on_gtk<R: Send + 'static>(body: impl FnOnce() -> R + Send + 'static) -> R {
    let (reply, result) = mpsc::channel::<Result<R, Box<dyn Any + Send>>>();
    // A skip in `body` names the test, not this thread.
    let test = crate::skip::test();
    let body = move || crate::skip::on_behalf_of(test, body);
    let job: Job = Box::new(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the receiver may have hung up, and then no one is waiting for the answer"
        )]
        let _ = reply.send(outcome);
    });
    gtk_thread()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .send(job)
        .expect("the GTK thread is running");
    match result.recv().expect("the GTK thread answers every job") {
        Ok(value) => value,
        Err(panic) => {
            // `resume_unwind` does not run the panic hook, so the message
            // would otherwise be lost with the GTK thread's output.
            eprintln!(
                "panicked on the GTK thread: {}",
                rustnative_core::scheduler::panic_message(panic.as_ref())
            );
            std::panic::resume_unwind(panic)
        }
    }
}

/// How long a test's child process may take: many times what any of them
/// does, as no other test runs on the GTK thread meanwhile.
pub(crate) const CHILD_LIMIT: Duration = Duration::from_secs(60);

/// Runs a test's child process, which opens windows, while no test of this
/// process has one. They share a display server, and without a window manager
/// a window that opens takes the keyboard, which is the root window's once it
/// has closed. GTK then holds the window a test sends real keys to for
/// inactive: each key still arrives once, but Tab starts over at the first
/// control and Shift+Tab at the last. GTK's own doing: a program with nothing
/// but a window of four `GtkButton`s does it too (GTK 4.22.4 on Xvfb, no
/// window manager; from `b`, Tab goes to `a` once another process's window
/// has come and gone, and to `c` before).
///
/// A child still running at [`CHILD_LIMIT`] is killed, and the test fails.
pub(crate) fn alone_on_the_display(mut child: Command) -> Output {
    fn read(mut pipe: impl Read + Send + 'static) -> JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).expect("what the child says");
            bytes
        })
    }
    on_gtk(move || {
        let mut child = child
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the child starts");
        let stdout = read(child.stdout.take().expect("piped"));
        let stderr = read(child.stderr.take().expect("piped"));
        let until = Instant::now() + CHILD_LIMIT;
        let ended = loop {
            if let Some(status) = child.try_wait().expect("a child") {
                break Some(status);
            }
            if Instant::now() > until {
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        if ended.is_none() {
            drop(child.kill());
        }
        let status = child.wait().expect("a child");
        let [stdout, stderr] = [stdout, stderr].map(|read| read.join().expect("the child's words"));
        assert!(
            ended.is_some(),
            "the child was still running after {CHILD_LIMIT:?}: {}{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        Output { status, stdout, stderr }
    })
}

/// Drives an [`Application`] through the real GTK backend.
pub(crate) struct Harness {
    backend: Running,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.backend.detach();
        // Let GTK finish destroying what was released.
        pump_for(Duration::from_millis(20));
    }
}

/// Iterations after which [`Harness::pump_pending`] takes a main context
/// still busy for a task that keeps waking itself as settled.
const BUSY_ITERATIONS: usize = 64;

/// The caller of `asking` gives up: the handle keeps the future, and what is
/// in it, until it is dropped.
pub(crate) fn give_up(asking: gtk::glib::JoinHandle<()>) {
    asking.abort();
    drop(asking);
}

/// Iterates the main context for `duration` — for what needs the frame
/// clock (allocation happens on a frame, and frames are paced by the
/// compositor).
pub(crate) fn pump_for(duration: Duration) {
    let context = glib::MainContext::default();
    let until = Instant::now() + duration;
    while Instant::now() < until {
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Iterates the main context until `done` answers yes, or panics naming
/// `what` after `timeout`.
pub(crate) fn pump_until(what: &str, timeout: Duration, done: impl FnMut() -> bool) {
    pump_until_or(|| what.to_owned(), timeout, done);
}

/// [`pump_until`], where what is said of a failure is asked for only then:
/// what was there instead, say.
pub(crate) fn pump_until_or(
    what: impl Fn() -> String,
    timeout: Duration,
    mut done: impl FnMut() -> bool,
) {
    let context = glib::MainContext::default();
    let until = Instant::now() + timeout;
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {}", what());
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Waits until `widget` has been through `frames` more frames of its frame
/// clock — so a change GTK applies at its next layout (a scroll offset, an
/// allocation) has been applied, however loaded the machine is.
pub(crate) fn wait_frames(widget: &impl IsA<gtk::Widget>, frames: u32) {
    let seen = Rc::new(std::cell::Cell::new(0_u32));
    let counter = Rc::clone(&seen);
    // A tick callback keeps the clock running even when nothing redraws.
    let id = widget.as_ref().add_tick_callback(crate::gtk::callbacks::callback!(
        "test frame counter",
        None,
        || glib::ControlFlow::Break,
        move |_, _| {
            counter.set(counter.get() + 1);
            glib::ControlFlow::Continue
        }
    ));
    pump_until("the frames to pass", Duration::from_secs(10), || seen.get() >= frames);
    id.remove();
}

impl Harness {
    /// Attaches to `application`, creates every window it wants open, and
    /// waits until the primary window has been allocated. The application
    /// does not hear when the machine it runs on is short of memory: that
    /// comes from whatever else runs there, and has it save at once.
    ///
    /// # Safety
    ///
    /// `application` must outlive the harness: declare it before the
    /// harness in the same scope.
    pub(crate) unsafe fn attach(application: &mut Application) -> Self {
        // SAFETY: forwarded from this function's contract; `Running` detaches.
        let backend = unsafe { Backend::attach(application, false) };
        backend
            .enter(|registry| {
                registry.ignore_memory();
                registry.refresh_host_traits()?;
                registry.sync()
            })
            .expect("bringing up the application's windows");
        backend.drain();
        let harness = Self { backend };
        harness.settle();
        harness
    }

    /// Waits until every window is allocated at the size its tree is laid
    /// out at, and nothing is pending.
    pub(crate) fn settle(&self) {
        // Generous: a window manager can take seconds to map a window under
        // load (WSLg's Xwayland, a CI runner).
        pump_until("the windows to be allocated", Duration::from_secs(20), || {
            self.with_registry(|registry| {
                registry.windows.values().all(|runtime| {
                    let (width, height) = runtime.root.allocated_size();
                    width > 0 && height > 0
                })
            })
        });
        pump_for(Duration::from_millis(30));
        self.pump_pending();
    }

    /// Iterates the default main context until nothing is pending
    /// (bounded). A task that keeps waking itself keeps one resume pending
    /// at idle priority (`registry::resume_at_idle`): [`BUSY_ITERATIONS`]
    /// iterations in a row that each ran a resume source, the lowest
    /// priority so nothing else was ready, count as settled, but only while
    /// every window's continuation is for ready tasks alone, so an endless
    /// deferred loop or an unfinished backlog still fails (R6's rule, S8).
    pub(crate) fn pump_pending(&self) {
        let context = glib::MainContext::default();
        let resumes = || super::registry::IDLE_RESUMES.with(std::cell::Cell::get);
        let mut busy = 0;
        for _ in 0..10_000 {
            let before = resumes();
            if !context.iteration(false) {
                return;
            }
            busy = if resumes() > before { busy + 1 } else { 0 };
            if busy >= BUSY_ITERATIONS && self.only_ready_tasks_continue() {
                return;
            }
        }
        panic!("the main context did not settle within 10 000 iterations");
    }

    /// Whether some window has tasks ready and none has deferred work.
    fn only_ready_tasks_continue(&self) -> bool {
        self.with_registry(|registry| {
            let windows: Vec<WindowId> = registry.windows.keys().copied().collect();
            registry.with_application(|application| {
                windows.iter().any(|window| application.has_ready_tasks_for(*window))
                    && !windows.iter().any(|window| application.has_deferred_work(*window))
            })
        })
    }

    /// Runs `f` against the backend's state.
    pub(crate) fn with_registry<R>(&self, f: impl FnOnce(&mut WindowRegistry) -> R) -> R {
        self.backend.enter(f)
    }

    /// Lets queued work and GTK's own idle work run.
    pub(crate) fn pump(&self) {
        self.backend.drain();
        self.pump_pending();
        self.backend.drain();
    }

    /// The widget realizing `key` in `window` — by the node's own key, or by
    /// its local key inside a child component.
    pub(crate) fn widget(&self, window: WindowId, key: &str) -> Option<gtk::Widget> {
        self.with_registry(|registry| {
            let runtime = registry.windows.get(&window)?;
            let renderer = &runtime.renderer;
            renderer.widget(NodeId::from_key(key)).cloned().or_else(|| {
                renderer
                    .snapshot
                    .nodes()
                    .find(|node| node.id.local_key().as_deref() == Some(key))
                    .and_then(|node| renderer.widget(node.id).cloned())
            })
        })
    }

    /// [`Self::widget`], panicking when absent.
    pub(crate) fn expect(&self, key: &str) -> gtk::Widget {
        self.widget(WindowId::PRIMARY, key)
            .unwrap_or_else(|| panic!("no widget realizes node {key:?}"))
    }

    /// [`Self::expect`], as the widget type realizing it.
    pub(crate) fn expect_as<W: IsA<gtk::Widget>>(&self, key: &str) -> W {
        let widget = self.expect(key);
        let type_name = widget.type_().name();
        widget.downcast::<W>().unwrap_or_else(|_| panic!("node {key:?} is a {type_name}"))
    }

    /// Clicks the button realizing `key`, as a person would activate it.
    pub(crate) fn click(&self, key: &str) {
        let button = self.expect_as::<gtk::Button>(key);
        button.emit_clicked();
        self.pump();
    }

    /// The window's `GtkWindow`.
    pub(crate) fn gtk_window(&self, window: WindowId) -> Option<gtk::Window> {
        self.with_registry(|registry| {
            registry.windows.get(&window).and_then(|runtime| runtime.window.clone())
        })
    }

    /// Whether the backend finished (the application ended).
    pub(crate) fn finished(&self) -> bool {
        self.backend.is_finished()
    }

    /// The failure that ended the run, if any.
    pub(crate) fn take_error(&self) -> Option<crate::Error> {
        self.backend.take_error()
    }

    /// Window ids the backend has not torn down.
    pub(crate) fn live_windows(&self) -> Vec<WindowId> {
        let mut ids: Vec<WindowId> =
            self.with_registry(|registry| registry.windows.keys().copied().collect());
        ids.sort_unstable_by_key(|id| id.get());
        ids
    }
}

#[test]
fn a_skip_on_the_gtk_thread_names_its_test() {
    let test = crate::skip::test();
    assert_ne!(test, "gtk");
    assert_eq!(on_gtk(crate::skip::test), test);
}
