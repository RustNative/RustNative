//! Task 4.4 (L5d): the kitchen-sink description — every type, receiver,
//! threading, and event shape — generated, snapshotted, compiled strictly,
//! and driven through its C ABI the way a host would misuse it.
//!
//! The generated Rust is `snapshots/kitchen_sink.rs`, included here, so this
//! file compiling under the workspace's `-D warnings` is the Rust binding's
//! strict compile. `RUSTNATIVE_BLESS=1` rewrites the snapshots.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    unsafe_code,
    reason = "a test of an FFI surface: it calls the exported functions as a C host does"
)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use rustnative_interop::runtime::status;

mod support;

mod sink {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};

    include!("snapshots/kitchen_sink.rs");

    pub struct MixedImpl {
        total: u64,
        /// Whether a call is in `bump`.
        bumping: AtomicBool,
    }

    impl Mixed for MixedImpl {
        fn new(_: bool, _: i32, count: u32, _: i64, _: u64, _: f64, _: &str) -> Self {
            Self { total: u64::from(count), bumping: AtomicBool::new(false) }
        }
        fn echo_bool(&self, value: bool) -> bool {
            value
        }
        fn echo_i32(&self, value: i32) -> i32 {
            value
        }
        fn echo_u32(&self, value: u32) -> u32 {
            value
        }
        fn echo_i64(&self, value: i64) -> i64 {
            value
        }
        fn echo_u64(&self, value: u64) -> u64 {
            value
        }
        fn echo_f64(&self, value: f64) -> f64 {
            value
        }
        fn echo_string(&self, value: &str) -> String {
            value.to_owned()
        }
        fn bump(&mut self, events: &MixedEvents) -> u64 {
            assert!(!self.bumping.swap(true, Ordering::SeqCst), "entered twice at a time");
            std::thread::yield_now();
            self.total += 1;
            self.bumping.store(false, Ordering::SeqCst);
            events.empty();
            self.total
        }
        fn total(&self) -> u64 {
            self.total
        }
        fn fire(&mut self, label: &str, flag: bool, events: &MixedEvents) {
            events.fired(label, flag, 7);
            events.empty();
        }
        fn explode(&mut self, _events: &MixedEvents) {
            self.total = u64::MAX;
            panic!("half-changed");
        }
    }

    /// Not `Send`: an owner-only service may hold anything.
    pub struct LocalImpl {
        name: Rc<RefCell<String>>,
    }

    impl Local for LocalImpl {
        fn new() -> Self {
            Self { name: Rc::new(RefCell::new("local".to_owned())) }
        }
        fn label(&self) -> String {
            self.name.borrow().clone()
        }
        fn rename(&mut self, name: &str, events: &LocalEvents) {
            name.clone_into(&mut *self.name.borrow_mut());
            events.renamed(name);
        }
    }

    export_sink!(MixedImpl, LocalImpl);
}

use sink::*;

/// L5d.3: every exported function contains a panic (`runtime::guard`, which
/// is `catch_unwind`), except the two that cannot panic: `last_error` reads
/// its slot with `try_with`, and `string_free` only frees a string the library
/// returned.
#[test]
fn every_export_but_two_runs_under_the_unwind_guard() {
    let shims = rustnative_interop::generate::rust(&support::description("kitchen_sink"));
    let mut unguarded = Vec::new();
    let mut exports = 0;
    for export in shims.split("extern \"C\" fn ").skip(1) {
        let name: String =
            export.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        let (_, body) = export.split_once("{\n").unwrap();
        if name.starts_with("rn_sink_") {
            exports += 1;
            if !body.trim_start().starts_with("::rustnative_interop::runtime::guard(") {
                unguarded.push(name);
            }
        }
    }
    assert_eq!(exports, 25, "{shims}");
    assert_eq!(unguarded, ["rn_sink_last_error", "rn_sink_string_free"]);
}

/// L5d.6: the ABI is snapshotted, so a change to it is a reviewed diff.
#[test]
fn the_generated_bindings_match_their_snapshots() {
    support::check_snapshots("kitchen_sink");
}

fn new_mixed() -> u64 {
    let label = CString::new("sink").unwrap();
    let mut handle = 0;
    // SAFETY: a valid string and out-pointer.
    let code = unsafe { rn_sink_Mixed_new(1, -2, 3, -4, 5, 6.5, label.as_ptr(), &raw mut handle) };
    assert_eq!(code, status::OK);
    handle
}

fn last_error() -> String {
    // SAFETY: this thread's live message.
    unsafe { CStr::from_ptr(rn_sink_last_error()) }.to_string_lossy().into_owned()
}

#[test]
fn every_type_round_trips_and_strings_are_owned_by_the_caller() {
    let handle = new_mixed();
    let (mut flag, mut small, mut count, mut big, mut huge, mut ratio) = (0, 0, 0, 0, 0, 0.0);
    // SAFETY: valid out-pointers throughout.
    unsafe {
        assert_eq!(rn_sink_Mixed_echo_bool(handle, 1, &raw mut flag), status::OK);
        assert_eq!(rn_sink_Mixed_echo_i32(handle, i32::MIN, &raw mut small), status::OK);
        assert_eq!(rn_sink_Mixed_echo_u32(handle, u32::MAX, &raw mut count), status::OK);
        assert_eq!(rn_sink_Mixed_echo_i64(handle, i64::MIN, &raw mut big), status::OK);
        assert_eq!(rn_sink_Mixed_echo_u64(handle, u64::MAX, &raw mut huge), status::OK);
        assert_eq!(rn_sink_Mixed_echo_f64(handle, -0.25, &raw mut ratio), status::OK);
    }
    assert_eq!((flag, small, count, big, huge), (1, i32::MIN, u32::MAX, i64::MIN, u64::MAX));
    assert!((ratio + 0.25_f64).abs() < f64::EPSILON);
    let text = CString::new("Zählwerk").unwrap();
    let mut echoed: *mut c_char = std::ptr::null_mut();
    // SAFETY: a valid string and out-pointer; the result is freed once.
    unsafe {
        assert_eq!(rn_sink_Mixed_echo_string(handle, text.as_ptr(), &raw mut echoed), status::OK);
        assert_eq!(CStr::from_ptr(echoed).to_str().unwrap(), "Zählwerk");
        rn_sink_string_free(echoed);
        // Null and invalid UTF-8 are refused, never read as something else.
        assert_eq!(
            rn_sink_Mixed_echo_string(handle, std::ptr::null(), &raw mut echoed),
            status::INVALID_ARGUMENT
        );
        let invalid = [0xff_u8, 0];
        assert_eq!(
            rn_sink_Mixed_echo_string(handle, invalid.as_ptr().cast(), &raw mut echoed),
            status::INVALID_ARGUMENT
        );
        assert_eq!(rn_sink_Mixed_total(handle, std::ptr::null_mut()), status::INVALID_ARGUMENT);
    }
    assert_eq!(rn_sink_Mixed_free(handle), status::OK);
}

/// L5d.4: double-destroy and use-after-destroy are error codes.
#[test]
fn a_freed_handle_is_refused_every_time() {
    let handle = new_mixed();
    assert_eq!(rn_sink_Mixed_free(handle), status::OK);
    assert_eq!(rn_sink_Mixed_free(handle), status::INVALID_HANDLE);
    let mut total = 0;
    // SAFETY: a valid out-pointer.
    assert_eq!(unsafe { rn_sink_Mixed_total(handle, &raw mut total) }, status::INVALID_HANDLE);
    assert!(last_error().contains("not an instance"), "{}", last_error());
    assert_eq!(rn_sink_Mixed_free(0), status::INVALID_HANDLE);
}

/// L5d.7: owner-thread methods refuse other threads; `[thread = any]`
/// methods from many threads are serialized, never `BUSY` (L5-F18), also
/// with a callback that calls back into the instance.
#[test]
fn threads_follow_the_description() {
    // Under Miri the many took half an hour.
    const CALLS: u64 = if cfg!(miri) { 50 } else { 2_000 };
    let mut handle = new_mixed();
    let context = (&raw mut handle).cast::<c_void>();
    assert_eq!(rn_sink_Mixed_on_empty(handle, Some(read_back), context), status::OK);
    let codes: Vec<(i32, i32)> = (0..8)
        .map(|_| {
            std::thread::spawn(move || {
                let mut flag = 0;
                // SAFETY: a valid out-pointer.
                let wrong = unsafe { rn_sink_Mixed_echo_bool(handle, 1, &raw mut flag) };
                let mut worst = status::OK;
                for _ in 0..CALLS {
                    let mut total = 0;
                    // SAFETY: a valid out-pointer.
                    let code = unsafe { rn_sink_Mixed_bump(handle, &raw mut total) };
                    worst = worst.max(code);
                }
                (wrong, worst)
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert!(codes.iter().all(|&codes| codes == (status::WRONG_THREAD, status::OK)), "{codes:?}");
    let mut total = 0;
    // SAFETY: a valid out-pointer.
    assert_eq!(unsafe { rn_sink_Mixed_total(handle, &raw mut total) }, status::OK);
    assert_eq!(total, 3 + 8 * CALLS);
    // Freed from another thread: allowed, the value being `Send`.
    assert_eq!(std::thread::spawn(move || rn_sink_Mixed_free(handle)).join().unwrap(), status::OK);
}

unsafe extern "C" fn read_back(context: *mut c_void) {
    let mut total = 0;
    // SAFETY: the context is the handle the test registered with, which it
    // keeps until the threads that raise the event are done.
    let handle = unsafe { *context.cast::<u64>() };
    // SAFETY: a valid out-pointer.
    assert_eq!(unsafe { rn_sink_Mixed_total(handle, &raw mut total) }, status::OK);
}

// A handler is removed by its address, and Rust does not promise one address
// to a function named twice (Miri gives two): each is named once, here.
static ON_FIRED: unsafe extern "C" fn(*mut c_void, *const c_char, u8, u32) = on_fired;
static SECOND_EMPTY: unsafe extern "C" fn(*mut c_void) = second_empty;
static SECOND_RENAMED: unsafe extern "C" fn(*mut c_void, *const c_char) = second_renamed;
static SLOW_EMPTY: unsafe extern "C" fn(*mut c_void) = slow_empty;
static REMOVE_ITSELF: unsafe extern "C" fn(*mut c_void) = remove_itself;

static FIRED: AtomicU32 = AtomicU32::new(0);
static READ_BACK: AtomicI32 = AtomicI32::new(-1);

unsafe extern "C" fn on_fired(context: *mut c_void, label: *const c_char, flag: u8, count: u32) {
    // SAFETY: the context is the handle this test registered with.
    let handle = unsafe { *context.cast::<u64>() };
    // SAFETY: the library passes a live NUL-terminated string.
    let label = unsafe { CStr::from_ptr(label) }.to_str().unwrap();
    assert_eq!((label, flag, count), ("bang", 1, 7));
    // L5-F20: the handler reads the instance that raised the event.
    let mut total = 0;
    // SAFETY: a valid out-pointer.
    READ_BACK.store(unsafe { rn_sink_Mixed_total(handle, &raw mut total) }, Ordering::SeqCst);
    FIRED.fetch_add(1, Ordering::SeqCst);
}

unsafe extern "C" fn on_empty(_context: *mut c_void) {}

/// L5-F20: a handler may call back into the instance; a handler can be
/// removed; a panic poisons the instance rather than leaving it half-changed.
#[test]
fn events_run_after_the_call_and_can_be_removed_and_a_panic_poisons() {
    let mut handle = new_mixed();
    let context = (&raw mut handle).cast::<c_void>();
    let label = CString::new("bang").unwrap();
    assert_eq!(rn_sink_Mixed_on_fired(handle, Some(ON_FIRED), context), status::OK);
    assert_eq!(rn_sink_Mixed_on_empty(handle, Some(on_empty), context), status::OK);
    assert_eq!(rn_sink_Mixed_on_fired(handle, None, context), status::INVALID_ARGUMENT);
    // SAFETY: a valid string.
    assert_eq!(unsafe { rn_sink_Mixed_fire(handle, label.as_ptr(), 1) }, status::OK);
    assert_eq!((FIRED.load(Ordering::SeqCst), READ_BACK.load(Ordering::SeqCst)), (1, status::OK));
    assert_eq!(rn_sink_Mixed_off_fired(handle, Some(ON_FIRED), context), status::OK);
    assert_eq!(rn_sink_Mixed_off_fired(handle, Some(ON_FIRED), context), status::INVALID_ARGUMENT);
    // SAFETY: a valid string.
    assert_eq!(unsafe { rn_sink_Mixed_fire(handle, label.as_ptr(), 1) }, status::OK);
    assert_eq!(FIRED.load(Ordering::SeqCst), 1, "a removed handler is not called");

    // SAFETY: no arguments to violate.
    assert_eq!(unsafe { rn_sink_Mixed_explode(handle) }, status::PANICKED);
    assert!(last_error().contains("half-changed"), "{}", last_error());
    let mut total = 0;
    // SAFETY: a valid out-pointer.
    assert_eq!(unsafe { rn_sink_Mixed_total(handle, &raw mut total) }, status::POISONED);
    assert_eq!(rn_sink_Mixed_free(handle), status::OK);
}

/// What the first of two handlers does to the second, and what it saw.
struct Order {
    handle: u64,
    free: bool,
    status: AtomicI32,
    second_ran: AtomicU32,
}

impl Order {
    fn new(handle: u64, free: bool) -> Self {
        Self { handle, free, status: AtomicI32::new(-1), second_ran: AtomicU32::new(0) }
    }

    fn context(&self) -> *mut c_void {
        std::ptr::from_ref(self).cast_mut().cast()
    }

    /// # Safety
    ///
    /// `context` came from [`Order::context`] on an `Order` still alive.
    unsafe fn from<'a>(context: *mut c_void) -> &'a Self {
        // SAFETY: per this function's contract.
        unsafe { &*context.cast::<Self>() }
    }
}

unsafe extern "C" fn first_empty(context: *mut c_void) {
    // SAFETY: registered with an `Order` the test keeps alive.
    let order = unsafe { Order::from(context) };
    let code = if order.free {
        rn_sink_Mixed_free(order.handle)
    } else {
        rn_sink_Mixed_off_empty(order.handle, Some(SECOND_EMPTY), context)
    };
    order.status.store(code, Ordering::SeqCst);
}

unsafe extern "C" fn second_empty(context: *mut c_void) {
    // SAFETY: registered with an `Order` the test keeps alive.
    unsafe { Order::from(context) }.second_ran.fetch_add(1, Ordering::SeqCst);
}

unsafe extern "C" fn first_renamed(context: *mut c_void, _name: *const c_char) {
    // SAFETY: registered with an `Order` the test keeps alive.
    let order = unsafe { Order::from(context) };
    let code = if order.free {
        rn_sink_Local_free(order.handle)
    } else {
        rn_sink_Local_off_renamed(order.handle, Some(SECOND_RENAMED), context)
    };
    order.status.store(code, Ordering::SeqCst);
}

unsafe extern "C" fn second_renamed(context: *mut c_void, _name: *const c_char) {
    // SAFETY: registered with an `Order` the test keeps alive.
    unsafe { Order::from(context) }.second_ran.fetch_add(1, Ordering::SeqCst);
}

/// L5-F20 (R3): events wait until their call returns, so an earlier handler
/// may remove a later one, or free the instance, before the later one's
/// turn: it then does not run — for either kind of table.
#[test]
fn a_handler_removed_or_freed_by_an_earlier_one_does_not_run() {
    let label = CString::new("x").unwrap();
    for free in [false, true] {
        let handle = new_mixed();
        let order = Order::new(handle, free);
        assert_eq!(rn_sink_Mixed_on_empty(handle, Some(first_empty), order.context()), status::OK);
        assert_eq!(rn_sink_Mixed_on_empty(handle, Some(SECOND_EMPTY), order.context()), status::OK);
        // SAFETY: a valid string.
        assert_eq!(unsafe { rn_sink_Mixed_fire(handle, label.as_ptr(), 0) }, status::OK);
        let seen = (order.status.load(Ordering::SeqCst), order.second_ran.load(Ordering::SeqCst));
        assert_eq!(seen, (status::OK, 0), "mixed, free: {free}");
        assert_eq!(rn_sink_Mixed_free(handle) == status::OK, !free);

        let mut handle = 0;
        // SAFETY: a valid out-pointer.
        assert_eq!(unsafe { rn_sink_Local_new(&raw mut handle) }, status::OK);
        let order = Order::new(handle, free);
        assert_eq!(
            rn_sink_Local_on_renamed(handle, Some(first_renamed), order.context()),
            status::OK
        );
        assert_eq!(
            rn_sink_Local_on_renamed(handle, Some(SECOND_RENAMED), order.context()),
            status::OK
        );
        // SAFETY: a valid string.
        assert_eq!(unsafe { rn_sink_Local_rename(handle, label.as_ptr()) }, status::OK);
        let seen = (order.status.load(Ordering::SeqCst), order.second_ran.load(Ordering::SeqCst));
        assert_eq!(seen, (status::OK, 0), "local, free: {free}");
        assert_eq!(rn_sink_Local_free(handle) == status::OK, !free);
    }
}

/// A callback that says when it runs, and then runs until it is told that
/// what should wait for it has returned (`early`), or for a while.
struct Slow {
    entered: Sender<()>,
    returned: Mutex<Receiver<()>>,
    early: AtomicBool,
}

impl Slow {
    fn new() -> (Self, Receiver<()>, Sender<()>) {
        let (entered, was_entered) = channel();
        let (returns, returned) = channel();
        let slow = Self { entered, returned: Mutex::new(returned), early: AtomicBool::new(false) };
        (slow, was_entered, returns)
    }

    fn run(&self) {
        self.entered.send(()).unwrap();
        // That a call does not return is seen only by waiting for it: the
        // time runs out where it waits, as it should. A time too short for
        // the machine finds less, and never fails.
        let early = self.returned.lock().unwrap().recv_timeout(Duration::from_millis(300));
        self.early.store(early != Err(RecvTimeoutError::Timeout), Ordering::SeqCst);
    }
}

unsafe extern "C" fn slow_empty(context: *mut c_void) {
    // SAFETY: registered with a `Slow` the test keeps alive.
    unsafe { &*context.cast::<Slow>() }.run();
}

unsafe extern "C" fn slow_renamed(context: *mut c_void, _name: *const c_char) {
    // SAFETY: registered with a `Slow` the test keeps alive.
    unsafe { &*context.cast::<Slow>() }.run();
}

/// What a callback uses may go once `off_` or `free` has returned: neither
/// does while the callback runs on another thread. (It could also start
/// after they had returned.)
#[test]
fn removing_a_callback_or_freeing_waits_until_it_runs_no_more() {
    for free in [false, true] {
        let handle = new_mixed();
        let (slow, entered, returns) = Slow::new();
        let context = std::ptr::from_ref(&slow).cast_mut().cast::<c_void>();
        assert_eq!(rn_sink_Mixed_on_empty(handle, Some(SLOW_EMPTY), context), status::OK);
        let raising = std::thread::spawn(move || {
            let mut total = 0;
            // SAFETY: a valid out-pointer.
            unsafe { rn_sink_Mixed_bump(handle, &raw mut total) }
        });
        entered.recv().unwrap();
        let code = if free {
            rn_sink_Mixed_free(handle)
        } else {
            rn_sink_Mixed_off_empty(handle, Some(SLOW_EMPTY), context)
        };
        returns.send(()).unwrap();
        assert_eq!((code, raising.join().unwrap()), (status::OK, status::OK));
        assert!(!slow.early.load(Ordering::SeqCst), "free: {free}");
        assert_eq!(rn_sink_Mixed_free(handle) == status::OK, !free);
    }
}

/// The same for a service of one thread, which another may free.
#[test]
fn freeing_from_another_thread_waits_for_the_owners_callback() {
    let mut handle = 0;
    // SAFETY: a valid out-pointer.
    assert_eq!(unsafe { rn_sink_Local_new(&raw mut handle) }, status::OK);
    let (slow, entered, returns) = Slow::new();
    let context = std::ptr::from_ref(&slow).cast_mut().cast::<c_void>();
    assert_eq!(rn_sink_Local_on_renamed(handle, Some(slow_renamed), context), status::OK);
    let name = CString::new("x").unwrap();
    let code = std::thread::scope(|scope| {
        let freeing = scope.spawn(move || {
            entered.recv().unwrap();
            let code = rn_sink_Local_free(handle);
            returns.send(()).unwrap();
            code
        });
        // SAFETY: a valid string.
        assert_eq!(unsafe { rn_sink_Local_rename(handle, name.as_ptr()) }, status::OK);
        freeing.join().unwrap()
    });
    assert_eq!((code, slow.early.load(Ordering::SeqCst)), (status::OK, false));
}

/// How often [`remove_itself`] ran.
static REMOVED_ITSELF: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn remove_itself(context: *mut c_void) {
    REMOVED_ITSELF.fetch_add(1, Ordering::SeqCst);
    // SAFETY: the context is the handle the test registered with.
    let handle = unsafe { *context.cast::<u64>() };
    assert_eq!(rn_sink_Mixed_off_empty(handle, Some(REMOVE_ITSELF), context), status::OK);
}

/// A callback that removes itself does not wait for itself, and is not run
/// again.
#[test]
fn a_callback_may_remove_itself() {
    let mut handle = new_mixed();
    let context = (&raw mut handle).cast::<c_void>();
    assert_eq!(rn_sink_Mixed_on_empty(handle, Some(REMOVE_ITSELF), context), status::OK);
    for _ in 0..2 {
        let mut total = 0;
        // SAFETY: a valid out-pointer.
        assert_eq!(unsafe { rn_sink_Mixed_bump(handle, &raw mut total) }, status::OK);
    }
    assert_eq!(REMOVED_ITSELF.load(Ordering::SeqCst), 1);
    assert_eq!(rn_sink_Mixed_free(handle), status::OK);
}

/// An owner-only instance: other threads get `WRONG_THREAD` for calls, and
/// a free from another thread (a .NET finalizer) ends the handle at once.
#[test]
fn an_owner_only_service_stays_on_its_thread() {
    let mut handle = 0;
    // SAFETY: a valid out-pointer.
    assert_eq!(unsafe { rn_sink_Local_new(&raw mut handle) }, status::OK);
    let codes = std::thread::spawn(move || {
        let mut label: *mut c_char = std::ptr::null_mut();
        // SAFETY: a valid out-pointer.
        (unsafe { rn_sink_Local_label(handle, &raw mut label) }, rn_sink_Local_free(handle))
    })
    .join()
    .unwrap();
    assert_eq!(codes, (status::WRONG_THREAD, status::OK));
    let mut label: *mut c_char = std::ptr::null_mut();
    // SAFETY: a valid out-pointer.
    assert_eq!(unsafe { rn_sink_Local_label(handle, &raw mut label) }, status::INVALID_HANDLE);
    assert_eq!(rn_sink_Local_free(handle), status::INVALID_HANDLE);
}

/// L5d.2: the header compiles warning-free as C11 and as C++ with MSVC.
#[cfg(windows)]
#[test]
fn the_generated_header_compiles_strictly_with_msvc() {
    support::compile_header_with_msvc(&support::scratch("sink-msvc", "kitchen_sink", ""));
}

/// L5d.2: the header compiles warning-free with the system C compiler, as
/// C11 and C++, pedantic.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[cfg_attr(miri, ignore = "it starts the C compiler")]
fn the_generated_header_compiles_strictly_with_cc() {
    support::compile_header_with_cc(&support::scratch("sink-cc", "kitchen_sink", ""));
}

/// L5d.2: the C# binding compiles with warnings as errors.
#[cfg(windows)]
#[test]
fn the_generated_csharp_compiles_with_warnings_as_errors() {
    support::compile_csharp(&support::scratch("sink-csharp", "kitchen_sink", ""), "kitchen_sink");
}
