//! Driving the real `AppKit` backend from tests, on the real main thread.
//!
//! The test binary starts at [`rustnative_macos_test_entry`] (`build.rs`): it
//! runs Rust's own test harness on a second thread, and serves on the main
//! one what each test sends there with [`on_main`]. So every test is an
//! ordinary `#[test]`, with the harness's filters and reports, and `AppKit`
//! has the thread it demands.
//!
//! No test disturbs the person at the Mac: the application never comes to the
//! front or into the Dock, its windows are on no screen, and events are made
//! and given to a window rather than typed.

use std::any::Any;
use std::cell::Cell;
use std::ffi::{c_char, c_int};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSControlTextDidChangeNotification, NSTextField,
    NSView,
};
use objc2_core_foundation::{CFRunLoop, kCFRunLoopDefaultMode};
use objc2_foundation::NSNotificationCenter;
use rustnative_apple::runtime::{Backend, Registry, Running};
use rustnative_core::{Application, NodeId, WindowId};

use super::window::RnWindow;
use super::{AppKit, HostObject, Presence};

type Job = Box<dyn FnOnce() + Send>;
type Jobs = (Mutex<Sender<Job>>, Mutex<Receiver<Job>>);

fn jobs() -> &'static Jobs {
    static JOBS: OnceLock<Jobs> = OnceLock::new();
    JOBS.get_or_init(|| {
        let (send, receive) = channel();
        (Mutex::new(send), Mutex::new(receive))
    })
}

unsafe extern "C" {
    /// The entry point that Rust's test harness is behind.
    fn main(argc: c_int, argv: *const *const c_char) -> c_int;
}

/// Where the test binary starts.
#[unsafe(no_mangle)]
extern "C" fn rustnative_macos_test_entry(count: c_int, words: *const *const c_char) -> c_int {
    let words = words.addr();
    std::thread::spawn(move || {
        // SAFETY: the process's own arguments, which live as long as it, given
        // to the function they were meant for.
        let code = unsafe { main(count, std::ptr::with_exposed_provenance(words)) };
        std::process::exit(code);
    });
    let jobs = jobs().1.lock().unwrap_or_else(PoisonError::into_inner);
    for job in jobs.iter() {
        autoreleasepool(|_| job());
    }
    0
}

/// Runs `body` on the main thread and returns what it returned, or panics as
/// it did.
pub(crate) fn on_main<R: Send + 'static>(
    body: impl FnOnce(MainThreadMarker) -> R + Send + 'static,
) -> R {
    let (reply, result) = channel::<Result<R, Box<dyn Any + Send>>>();
    let job: Job = Box::new(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let main = MainThreadMarker::new().expect("the main thread");
            let native = NSApplication::sharedApplication(main);
            native.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
            // Until then it answers no screen reader.
            native.finishLaunching();
            body(main)
        }));
        drop(reply.send(outcome));
    });
    jobs().0.lock().unwrap_or_else(PoisonError::into_inner).send(job).expect("the main thread");
    match result.recv().expect("the main thread answers every job") {
        Ok(value) => value,
        Err(panic) => {
            // `resume_unwind` does not say what it was.
            eprintln!(
                "panicked on the main thread: {}",
                rustnative_core::scheduler::panic_message(panic.as_ref())
            );
            std::panic::resume_unwind(panic)
        }
    }
}

/// Runs `body` on the test's own thread, as a caller of a service is on any,
/// while the main one works for it as in a running application: no other
/// test has a window then.
pub(crate) fn serving<R: Send>(body: impl FnOnce() -> R + Send) -> R {
    /// Ends the work, also where `body` panics.
    struct Done<'a>(&'a AtomicBool);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    static BUSY: Mutex<()> = Mutex::new(());
    static DONE: AtomicBool = AtomicBool::new(false);
    let _one_at_a_time = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
    DONE.store(false, Ordering::Release);
    let (ready, serves) = channel();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            on_main(move |_| {
                ready.send(()).expect("who waits for it");
                while !DONE.load(Ordering::Acquire) {
                    turn(Duration::from_millis(1));
                }
            });
        });
        let _done = Done(&DONE);
        serves.recv().expect("the main thread serves");
        body()
    })
}

/// Lets the run loop work for `duration`.
pub(crate) fn pump_for(duration: Duration) {
    let until = Instant::now() + duration;
    loop {
        turn(Duration::from_millis(1));
        if Instant::now() >= until {
            return;
        }
    }
}

fn turn(wait: Duration) {
    // SAFETY: the mode is the framework's constant.
    let mode = unsafe { kCFRunLoopDefaultMode };
    autoreleasepool(|_| {
        CFRunLoop::run_in_mode(mode, wait.as_secs_f64(), true);
    });
}

/// Drives an [`Application`] through the real backend. Only the outermost
/// loop is the test's: every callback, every queued piece of work, and every
/// render is what a person's run has.
pub(crate) struct Harness {
    backend: Running<AppKit>,
}

impl Harness {
    /// Brings up every window that `application` wants open.
    ///
    /// # Safety
    ///
    /// `application` outlives the harness: declare it before.
    pub(crate) unsafe fn attach(application: &mut Application, main: MainThreadMarker) -> Self {
        let toolkit = Rc::new(AppKit::new(main, Presence::Unseen));
        // SAFETY: this function's own contract.
        let backend = unsafe { Backend::attach(application, toolkit, None) };
        backend
            .enter(|registry| {
                registry.refresh_host_traits()?;
                registry.sync()
            })
            .expect("the application's windows");
        let harness = Self { backend };
        harness.pump();
        harness
    }

    /// Runs `f` against the backend's state.
    pub(crate) fn with_registry<R>(&self, f: impl FnOnce(&mut Registry<AppKit>) -> R) -> R {
        self.backend.enter(f)
    }

    /// Runs what waits.
    pub(crate) fn pump(&self) {
        self.backend.drain();
        for _ in 0..8 {
            turn(Duration::ZERO);
        }
        self.backend.drain();
    }

    /// Runs `f` on what realizes `key` in `window`: by the node's own key, or
    /// by its key inside a child component.
    pub(crate) fn object<R>(
        &self,
        window: WindowId,
        key: &str,
        f: impl FnOnce(&HostObject) -> R,
    ) -> Option<R> {
        self.with_registry(|registry| {
            let renderer = &registry.windows.get(&window)?.renderer;
            let node = Some(NodeId::from_key(key))
                .filter(|node| renderer.objects.get(*node).is_some())
                .or_else(|| {
                    let mut nodes = renderer.snapshot.nodes();
                    nodes.find(|it| it.id.local_key().as_deref() == Some(key)).map(|it| it.id)
                })?;
            renderer.objects.get(node).map(f)
        })
    }

    /// The node that `key` names in `window`, as [`Self::object`] finds it.
    pub(crate) fn node(&self, window: WindowId, key: &str) -> Option<NodeId> {
        self.object(window, key, |object| super::node_of(&object.view())).flatten()
    }

    /// The system's window of `id`, while it is open.
    pub(crate) fn window(&self, id: WindowId) -> Option<Retained<RnWindow>> {
        self.with_registry(|registry| {
            Some(registry.windows.get(&id)?.window.as_ref()?.window.clone())
        })
    }

    /// Has the system's news of `field` say that a person typed in it.
    pub(crate) fn says_it_was_typed_in(&self, field: &NSTextField) {
        // SAFETY: the framework's constant, sent with a field as it does.
        unsafe {
            NSNotificationCenter::defaultCenter()
                .postNotificationName_object(NSControlTextDidChangeNotification, Some(field));
        }
        self.pump();
    }

    /// The system's view of class `V` that realizes `key`.
    pub(crate) fn native<V: objc2::DowncastTarget>(&self, key: &str) -> Retained<V> {
        let view = self
            .object(WindowId::PRIMARY, key, |object| object.part.speaker())
            .unwrap_or_else(|| panic!("nothing realizes {key:?}"));
        view.downcast::<V>().unwrap_or_else(|view| panic!("{key:?} is a {}", view.class()))
    }

    /// The outermost view that realizes `key`.
    pub(crate) fn outer(&self, key: &str) -> Retained<NSView> {
        self.object(WindowId::PRIMARY, key, HostObject::view)
            .unwrap_or_else(|| panic!("nothing realizes {key:?}"))
    }

    /// Whether the application has ended.
    pub(crate) fn finished(&self) -> bool {
        self.backend.is_finished()
    }
}

thread_local! {
    static MENUS: Cell<usize> = const { Cell::new(0) };
}

/// A drop-down was about to open its menu, in place of which it calls this:
/// the menu would be on the person's screen, and has a loop of its own, which
/// only they could end.
pub(crate) fn menu_opens() {
    MENUS.with(|menus| menus.set(menus.get() + 1));
}

/// Does `open`. Whether a menu would have opened.
pub(crate) fn opens_a_menu(open: impl FnOnce()) -> bool {
    let before = MENUS.get();
    open();
    MENUS.get() > before
}

/// Another reference to `value`.
#[allow(dead_code, reason = "used as suites need it")]
pub(crate) fn kept<T: Message>(value: &T) -> Retained<T> {
    value.retain()
}
