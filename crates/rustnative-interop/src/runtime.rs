//! What generated bindings call at run time: the handle table, panic
//! containment, the thread check, and string ownership.
//!
//! Every generated `extern "C"` function returns a [`status`] code and
//! writes its result through an out-pointer, so no failure — a panic, a
//! wrong thread, a stale handle, invalid UTF-8 — can cross the boundary as
//! anything but a number, and the message behind it is available from the
//! library's `last_error`.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::{CStr, CString, c_char};
use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

/// The codes every generated function returns.
pub mod status {
    /// Success.
    pub const OK: i32 = 0;
    /// The implementation panicked; the panic was contained.
    pub const PANICKED: i32 = 1;
    /// An owner-affine call from a thread that is not the owner.
    pub const WRONG_THREAD: i32 = 2;
    /// The handle is not (or no longer) an instance.
    pub const INVALID_HANDLE: i32 = 3;
    /// A null pointer where a value was required, or invalid UTF-8.
    pub const INVALID_ARGUMENT: i32 = 4;
    /// The instance is in a call on this thread already: a host re-entered
    /// it from inside a call. (A call from another thread waits instead.)
    pub const BUSY: i32 = 5;
    /// An earlier call into the instance panicked, so its state may be
    /// half-changed: every call but `free` is refused.
    pub const POISONED: i32 = 6;
    /// Other threads' calls into the instance held it longer than
    /// [`WAIT_LIMIT`](super::WAIT_LIMIT) while this call waited its turn.
    pub const TIMED_OUT: i32 = 7;
}

/// Which threads may call a method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Affinity {
    /// Only the thread that created the instance.
    Owner,
    /// Any thread.
    Any,
}

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
}

/// Records the message the library's `last_error` returns on this thread.
pub fn set_last_error(message: &str) {
    let message = CString::new(message.replace('\0', " ")).unwrap_or_default();
    // `try_with`: a call from a thread that is exiting must not panic
    // across the boundary (L5d.3); its message is lost instead.
    LAST_ERROR.try_with(|slot| *slot.borrow_mut() = message).unwrap_or(());
}

/// This thread's last error message, valid until the next failing call on
/// this thread.
#[must_use]
pub fn last_error() -> *const c_char {
    // The one exported function not run under `guard`: nothing in it can
    // panic (`try_with`, not `with`); on an exiting thread it is null.
    LAST_ERROR.try_with(|slot| slot.borrow().as_ptr()).unwrap_or(std::ptr::null())
}

/// Why a call through the library's interface failed: what its caller gets
/// as the call's status and as `last_error`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CallError {
    /// One of the [`status`] codes.
    pub code: i32,
    /// What went wrong.
    pub message: String,
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CallError {}

/// Runs a generated function's body, containing a panic and recording the
/// message of any failure. Where the library also has `rustnative_core`'s
/// crash capture on, the panic is reported as a contained one. A callback
/// of a user interface that the body causes still goes by its application's
/// panic policy.
pub fn guard(body: impl FnOnce() -> Result<(), CallError>) -> i32 {
    match rustnative_i18n::panicking::guarded("a call into the library", None, body) {
        Ok(Ok(())) => status::OK,
        Ok(Err(CallError { code, message })) => {
            set_last_error(&message);
            code
        }
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "the implementation panicked".to_owned());
            set_last_error(&format!("panicked: {message}"));
            status::PANICKED
        }
    }
}

/// A failure to return from a body passed to [`guard`].
#[must_use]
pub fn fail(code: i32, message: impl Into<String>) -> CallError {
    CallError { code, message: message.into() }
}

/// Borrows a NUL-terminated UTF-8 argument.
///
/// # Safety
///
/// `pointer` is null or points at a NUL-terminated string that stays valid
/// and unmodified for `'a` — the IDL's "borrowed for the call".
///
/// # Errors
///
/// Null, or not UTF-8.
pub unsafe fn borrow_str<'a>(pointer: *const c_char, name: &str) -> Result<&'a str, CallError> {
    if pointer.is_null() {
        return Err(fail(status::INVALID_ARGUMENT, format!("`{name}` is null")));
    }
    // SAFETY: non-null, and NUL-terminated and live per this function's
    // contract.
    unsafe { CStr::from_ptr(pointer) }
        .to_str()
        .map_err(|_| fail(status::INVALID_ARGUMENT, format!("`{name}` is not UTF-8")))
}

/// Hands an owned string to the caller, who frees it with the library's
/// `string_free`. An interior NUL is replaced (C strings cannot hold one).
#[must_use]
pub fn owned_string(value: &str) -> *mut c_char {
    CString::new(value.replace('\0', "\u{FFFD}")).unwrap_or_default().into_raw()
}

/// Frees a string [`owned_string`] returned.
///
/// # Safety
///
/// `pointer` is null or came from [`owned_string`] and was not freed.
pub unsafe fn free_string(pointer: *mut c_char) {
    if !pointer.is_null() {
        // SAFETY: per this function's contract, `pointer` is a
        // `CString::into_raw` result not yet reclaimed.
        drop(unsafe { CString::from_raw(pointer) });
    }
}

/// Writes a result through an out-pointer.
///
/// # Safety
///
/// `out` is null or valid for a write of `T`.
///
/// # Errors
///
/// `out` is null.
pub unsafe fn write<T>(out: *mut T, value: T) -> Result<(), CallError> {
    if out.is_null() {
        return Err(fail(status::INVALID_ARGUMENT, "the result pointer is null"));
    }
    // SAFETY: non-null and valid for a write per this function's contract.
    unsafe { out.write(value) };
    Ok(())
}

/// One callback's run, as long as it lasts.
#[derive(Debug)]
struct Run {
    registration: u64,
    event: &'static str,
    thread: ThreadId,
}

#[derive(Debug, Default)]
struct Callbacks {
    registered: u64,
    /// The registrations that have not ended.
    live: BTreeSet<u64>,
    running: Vec<Run>,
}

/// The event callbacks registered with one instance, and those running now:
/// what lets a host free what a callback uses once `off_<event>` or `free`
/// has returned. It is shared by the instance's events, which only a call
/// reaches, and its place in the table, which a `free` from any thread does.
#[derive(Clone, Debug, Default)]
pub struct Deliveries(Arc<(Mutex<Callbacks>, Condvar)>);

/// How long a development build waits for a callback before it says which one
/// it is waiting for.
const SAY_AFTER: Duration = Duration::from_secs(5);

impl Deliveries {
    fn callbacks(&self) -> MutexGuard<'_, Callbacks> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a callback of `event`.
    #[must_use]
    pub fn register(&self, event: &'static str) -> Registration {
        let mut callbacks = self.callbacks();
        callbacks.registered += 1;
        let id = callbacks.registered;
        callbacks.live.insert(id);
        drop(callbacks);
        Registration { id, event, deliveries: self.clone() }
    }

    /// Ends every registration, for a `free`, and waits as
    /// [`Registration::wait`] does.
    fn end(&self) {
        self.callbacks().live.clear();
        self.wait(|_| true, SAY_AFTER, say);
    }

    /// Waits until none of the callbacks `ended` names runs on another
    /// thread, however long that is: a wait that gave up would have the host
    /// free what the callback still uses. Not for one this thread is in
    /// itself, which cannot end before this returns.
    fn wait(&self, ended: impl Fn(u64) -> bool, say_after: Duration, say: impl Fn(&str)) {
        let here = std::thread::current().id();
        let mut callbacks = self.callbacks();
        let inside: Vec<u64> = callbacks
            .running
            .iter()
            .filter(|run| run.thread == here)
            .map(|run| run.registration)
            .collect();
        let awaited = |run: &&Run| ended(run.registration) && !inside.contains(&run.registration);
        let started = Instant::now();
        let mut said = !cfg!(debug_assertions);
        while let Some(event) = callbacks.running.iter().find(awaited).map(|run| run.event) {
            let left = say_after.saturating_sub(started.elapsed());
            callbacks = if said {
                self.0.1.wait(callbacks).unwrap_or_else(PoisonError::into_inner)
            } else if left.is_zero() {
                said = true;
                // Without the lock: a standard error nobody reads would hold
                // up every callback of the instance.
                drop(callbacks);
                say(event);
                self.callbacks()
            } else {
                let waited = self.0.1.wait_timeout(callbacks, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            };
        }
    }
}

/// Tells a developer what a call into the library is waiting for.
fn say(event: &str) {
    // A process without a standard error loses the line and nothing else.
    writeln!(
        std::io::stderr(),
        "an `off_` or `free` has waited {SAY_AFTER:?} for a callback of `{event}` that runs on \
         another thread: does it take a lock the caller holds, or wait for the caller's thread?"
    )
    .unwrap_or(());
}

/// A host's registration of an event callback.
#[derive(Clone, Debug)]
pub struct Registration {
    id: u64,
    event: &'static str,
    deliveries: Deliveries,
}

impl Registration {
    /// Ends the registration: no run of the callback starts from now on, also
    /// for an event raised before (an earlier handler of the same event may
    /// be the one that unregisters it).
    pub fn end(&self) {
        self.deliveries.callbacks().live.remove(&self.id);
    }

    /// Waits until no run of the callback is left on another thread, without
    /// a limit. From inside the callback itself it returns at once.
    ///
    /// Not to be called during a call on the instance, whose turn the
    /// callback may be waiting for.
    pub fn wait(&self) {
        self.deliveries.wait(|registration| registration == self.id, SAY_AFTER, say);
    }

    /// Starts a run of the callback, which lasts until the result is dropped,
    /// unless the registration has ended.
    fn run(&self) -> Option<Running<'_>> {
        let mut callbacks = self.deliveries.callbacks();
        if !callbacks.live.contains(&self.id) {
            return None;
        }
        let thread = std::thread::current().id();
        callbacks.running.push(Run { registration: self.id, event: self.event, thread });
        Some(Running(self))
    }
}

struct Running<'a>(&'a Registration);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let here = std::thread::current().id();
        let mut callbacks = self.0.deliveries.callbacks();
        let this = |run: &Run| run.registration == self.0.id && run.thread == here;
        if let Some(at) = callbacks.running.iter().position(this) {
            callbacks.running.swap_remove(at);
        }
        drop(callbacks);
        self.0.deliveries.0.1.notify_all();
    }
}

/// An event raised during a call, delivered once the call has returned.
pub struct Raised {
    registration: Registration,
    deliver: Box<dyn FnOnce() + Send>,
}

impl Raised {
    /// The delivery of one event to the callback `registration` names.
    pub fn new(registration: &Registration, deliver: impl FnOnce() + Send + 'static) -> Self {
        Self { registration: registration.clone(), deliver: Box::new(deliver) }
    }

    /// Runs the callback, unless its registration has ended or the instance
    /// been freed since the event was raised, both of which an earlier
    /// handler may have done (L5-F20).
    pub fn deliver(self) {
        if let Some(_running) = self.registration.run() {
            (self.deliver)();
        }
    }
}

/// How long a `[thread = any]` call (or a `free`) waits for calls from
/// other threads to finish before it gives up with [`status::TIMED_OUT`]:
/// waiting is bounded, so a host's cross-thread deadlock is a status code
/// rather than a hang.
pub const WAIT_LIMIT: Duration = Duration::from_secs(10);

/// Where an instance is: free to call, in a call on one thread, or kept
/// but unusable because a call into it panicked (L5-F20).
enum State<T> {
    Idle(Box<T>),
    InCall(ThreadId),
    Poisoned(Box<T>),
}

struct Slot<T> {
    state: State<T>,
    owner: ThreadId,
    deliveries: Deliveries,
}

impl<T> Slot<T> {
    /// A free instance, owned by this thread.
    fn new(value: T, deliveries: &Deliveries) -> Self {
        let owner = std::thread::current().id();
        Self { state: State::Idle(Box::new(value)), owner, deliveries: deliveries.clone() }
    }
}

/// A table's contents, as the guard that ends a call sees them.
trait Slots<T> {
    fn slot(&mut self, handle: u64) -> Option<&mut Slot<T>>;
}

fn poisoned() -> CallError {
    fail(status::POISONED, "an earlier call into the instance panicked: free it")
}

fn reentrant() -> CallError {
    fail(status::BUSY, "the instance is in a call on this thread already")
}

fn stale(handle: u64) -> CallError {
    fail(status::INVALID_HANDLE, format!("{handle} is not an instance"))
}

fn wrong_thread() -> CallError {
    fail(status::WRONG_THREAD, "called from a thread that does not own the instance")
}

fn timed_out() -> CallError {
    fail(
        status::TIMED_OUT,
        format!("another thread's call into the instance did not end within {WAIT_LIMIT:?}"),
    )
}

/// Takes the instance out of `slot` for a call on this thread, or says why
/// not; `Ok(None)` when another thread is in a call.
fn begin<T>(slot: &mut Slot<T>) -> Result<Option<Box<T>>, CallError> {
    let here = std::thread::current().id();
    match std::mem::replace(&mut slot.state, State::InCall(here)) {
        State::Idle(value) => Ok(Some(value)),
        State::Poisoned(value) => {
            slot.state = State::Poisoned(value);
            Err(poisoned())
        }
        State::InCall(thread) => {
            slot.state = State::InCall(thread);
            if thread == here { Err(reentrant()) } else { Ok(None) }
        }
    }
}

/// Puts an instance back when its call ends — poisoned when the call
/// panicked, so its possibly half-changed state is never used again — and
/// wakes the threads waiting for it. An instance freed during the call (an
/// owner-only one freed from another thread) is dropped here instead, on
/// the thread that was in the call.
struct Restore<'a, S: Slots<T>, T> {
    table: &'a Mutex<S>,
    idle: Option<&'a Condvar>,
    handle: u64,
    value: Option<Box<T>>,
}

impl<S: Slots<T>, T> Drop for Restore<'_, S, T> {
    fn drop(&mut self) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let freed = match (table.slot(self.handle), self.value.take()) {
            (Some(slot), Some(value)) => {
                slot.state = if std::thread::panicking() {
                    State::Poisoned(value)
                } else {
                    State::Idle(value)
                };
                None
            }
            (None, value) => value,
            (Some(_), None) => None,
        };
        drop(table);
        // Dropped outside the lock: its `Drop` may call into the table.
        drop(freed);
        if let Some(idle) = self.idle {
            idle.notify_all();
        }
    }
}

impl<S: Slots<T>, T> Restore<'_, S, T> {
    fn call<R>(mut self, f: impl FnOnce(&mut T) -> R) -> Result<R, CallError> {
        self.value.as_deref_mut().map(f).ok_or_else(reentrant)
    }
}

/// A [`HandleTable`] entry: the instance, and the tickets of the calls
/// waiting for it, first come first served.
struct Queued<T> {
    slot: Slot<T>,
    waiting: VecDeque<u64>,
}

impl<T> Slots<T> for BTreeMap<u64, Queued<T>> {
    fn slot(&mut self, handle: u64) -> Option<&mut Slot<T>> {
        self.get_mut(&handle).map(|entry| &mut entry.slot)
    }
}

/// Instances the host holds by handle, for a service with a method any
/// thread may call. A call has the instance to itself: a call from another
/// thread waits its turn — in the order the calls arrived, for at most
/// [`WAIT_LIMIT`] (`[thread = any]` is serialized, L5-F18, and the wait is
/// bounded and fair, L5.8) — and a call from the thread already in a call
/// gets [`status::BUSY`] rather than a deadlock or an aliased `&mut`.
pub struct HandleTable<T> {
    slots: Mutex<BTreeMap<u64, Queued<T>>>,
    idle: Condvar,
    next: AtomicU64,
    tickets: AtomicU64,
    wait_limit: Duration,
}

impl<T: Send> HandleTable<T> {
    /// An empty table (usable in a `static`).
    #[must_use]
    pub const fn new() -> Self {
        Self::waiting_at_most(WAIT_LIMIT)
    }

    const fn waiting_at_most(wait_limit: Duration) -> Self {
        Self {
            slots: Mutex::new(BTreeMap::new()),
            idle: Condvar::new(),
            next: AtomicU64::new(1),
            tickets: AtomicU64::new(0),
            wait_limit,
        }
    }

    /// Adds an instance owned by the calling thread, whose events'
    /// `deliveries` are; returns its handle (never 0, never reused).
    pub fn insert(&self, value: T, deliveries: &Deliveries) -> u64 {
        let handle = self.next.fetch_add(1, Ordering::Relaxed);
        let slot = Slot::new(value, deliveries);
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(handle, Queued { slot, waiting: VecDeque::new() });
        handle
    }

    /// Whether `handle` is an instance.
    pub fn contains(&self, handle: u64) -> bool {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&handle)
    }

    /// Waits for this call's turn on `handle` — every call that arrived
    /// before it has had the instance, and no other thread is in a call —
    /// then runs `then` on the table under its lock. `then` answers
    /// `Ok(None)` when the instance is still busy.
    fn when_free<R>(
        &self,
        handle: u64,
        affinity: Affinity,
        mut then: impl FnMut(&mut BTreeMap<u64, Queued<T>>) -> Result<Option<R>, CallError>,
    ) -> Result<R, CallError> {
        let here = std::thread::current().id();
        let deadline = Instant::now() + self.wait_limit;
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ticket = None;
        let outcome = loop {
            let Some(entry) = slots.get_mut(&handle) else { break Err(stale(handle)) };
            if affinity == Affinity::Owner && entry.slot.owner != here {
                break Err(wrong_thread());
            }
            // This thread is in a call on it: waiting would wait for itself.
            if matches!(entry.slot.state, State::InCall(thread) if thread == here) {
                break Err(reentrant());
            }
            let first = ticket
                .map_or(entry.waiting.is_empty(), |mine| entry.waiting.front() == Some(&mine));
            if first {
                match then(&mut slots) {
                    Ok(Some(result)) => break Ok(result),
                    Ok(None) => {}
                    Err(failure) => break Err(failure),
                }
            }
            let Some(entry) = slots.get_mut(&handle) else { break Err(stale(handle)) };
            if ticket.is_none() {
                let mine = self.tickets.fetch_add(1, Ordering::Relaxed);
                entry.waiting.push_back(mine);
                ticket = Some(mine);
            }
            let now = Instant::now();
            if now >= deadline {
                break Err(timed_out());
            }
            slots = self
                .idle
                .wait_timeout(slots, deadline - now)
                .map_or_else(|poison| poison.into_inner().0, |(slots, _)| slots);
        };
        if let Some(mine) = ticket {
            if let Some(entry) = slots.get_mut(&handle) {
                entry.waiting.retain(|waiting| *waiting != mine);
            }
            drop(slots);
            // The next in line may be waiting for this one to leave.
            self.idle.notify_all();
        }
        outcome
    }

    /// Calls `f` with the instance.
    ///
    /// # Errors
    ///
    /// A stale handle, the wrong thread, a call already in progress on
    /// this thread, an instance an earlier call panicked in, or a wait for
    /// other threads' calls longer than [`WAIT_LIMIT`].
    pub fn with<R>(
        &self,
        handle: u64,
        affinity: Affinity,
        f: impl FnOnce(&mut T) -> R,
    ) -> Result<R, CallError> {
        let value = self.when_free(handle, affinity, |slots| {
            slots
                .get_mut(&handle)
                .map_or_else(|| Err(stale(handle)), |entry| begin(&mut entry.slot))
        })?;
        Restore { table: &self.slots, idle: Some(&self.idle), handle, value: Some(value) }.call(f)
    }

    /// Removes and drops an instance — from any thread, its value being
    /// `Send` — once the calls that arrived before have had it, and no
    /// callback of its events runs on another thread any more.
    ///
    /// # Errors
    ///
    /// A stale handle, a call in progress on this thread, or a wait longer
    /// than [`WAIT_LIMIT`].
    pub fn remove(&self, handle: u64) -> Result<(), CallError> {
        let Queued { slot, .. } = self.when_free(handle, Affinity::Any, |slots| {
            match slots.get(&handle).map(|entry| &entry.slot.state) {
                Some(State::InCall(_)) => Ok(None),
                _ => Ok(slots.remove(&handle)),
            }
        })?;
        slot.deliveries.end();
        Ok(())
    }
}

impl<T: Send> Default for HandleTable<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// An [`OwnerTable`] entry.
struct OwnerSlot<T> {
    slot: Slot<T>,
    /// Freed from another thread: no longer an instance, and dropped by
    /// its owner thread at that thread's next call into the table.
    released: bool,
}

/// An [`OwnerTable`]'s contents.
struct Owned<T> {
    slots: BTreeMap<u64, OwnerSlot<T>>,
    /// The handles of the released slots, so a sweep looks at those alone.
    released: Vec<u64>,
}

impl<T> Slots<T> for Owned<T> {
    /// A released slot is not one to put a value back in: the call that
    /// ends drops it, and a sweep removes the slot.
    fn slot(&mut self, handle: u64) -> Option<&mut Slot<T>> {
        self.slots.get_mut(&handle).filter(|entry| !entry.released).map(|entry| &mut entry.slot)
    }
}

/// Instances of a service whose every method is `[thread = owner]`: the
/// implementation need not be `Send` (it may hold a component tree, which
/// is not), because nothing but its owner thread ever reaches it.
///
/// Freeing one from another thread (a .NET finalizer does) ends its handle
/// at once; the value is dropped on its owner thread, at that thread's next
/// call into this service — never, if that thread makes none. A table that
/// is itself dropped leaks the values other threads own rather than drop
/// them on the wrong thread.
///
/// The table is shared between threads (it lives in a `static`), but it
/// moves to another thread only when its values may:
///
/// ```compile_fail
/// fn send<T: Send>(_: T) {}
/// send(rustnative_interop::runtime::OwnerTable::<std::rc::Rc<u32>>::new());
/// ```
pub struct OwnerTable<T> {
    owned: Mutex<Owned<T>>,
    next: AtomicU64,
}

// SAFETY: a value in the table is created by `insert` on its owner thread
// and is read, written, and dropped only there: `with` checks the thread
// before handing it out; `remove` drops it only on its owner and otherwise
// marks it released; `sweep` drops only released values this thread owns;
// a call's `Restore` drops a value freed during the call on the thread in
// the call, its owner; and `Drop` leaks the values other threads own.
// Another thread holding `&OwnerTable` only moves the `Box` pointers within
// the map under its lock, never touching what they point at, and uses the
// `Deliveries` beside them, which are `Sync` themselves. So sharing
// the table needs nothing of `T`; sending it (an auto trait, through the
// `Box<T>`s) still needs `T: Send`.
unsafe impl<T> Sync for OwnerTable<T> {}

impl<T> OwnerTable<T> {
    /// An empty table (usable in a `static`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            owned: Mutex::new(Owned { slots: BTreeMap::new(), released: Vec::new() }),
            next: AtomicU64::new(1),
        }
    }

    /// Drops the instances this thread owns that were freed from another.
    fn sweep(&self) {
        let here = std::thread::current().id();
        let dropped: Vec<OwnerSlot<T>> = {
            let mut owned = self.owned.lock().unwrap_or_else(PoisonError::into_inner);
            if owned.released.is_empty() {
                return;
            }
            let Owned { slots, released } = &mut *owned;
            let mut dropped = Vec::new();
            released.retain(|handle| match slots.get(handle) {
                Some(entry) if entry.slot.owner == here => {
                    dropped.extend(slots.remove(handle));
                    false
                }
                Some(_) => true,
                None => false,
            });
            dropped
        };
        drop(dropped);
    }

    /// Adds an instance owned by the calling thread, whose events'
    /// `deliveries` are; returns its handle (never 0, never reused).
    pub fn insert(&self, value: T, deliveries: &Deliveries) -> u64 {
        self.sweep();
        let handle = self.next.fetch_add(1, Ordering::Relaxed);
        let slot = Slot::new(value, deliveries);
        self.owned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .slots
            .insert(handle, OwnerSlot { slot, released: false });
        handle
    }

    /// Whether `handle` is an instance (and not freed).
    pub fn contains(&self, handle: u64) -> bool {
        self.owned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .slots
            .get(&handle)
            .is_some_and(|entry| !entry.released)
    }

    /// Calls `f` with the instance, on its owner thread only.
    ///
    /// # Errors
    ///
    /// A stale handle, the wrong thread, a call already in progress, or an
    /// instance an earlier call panicked in.
    pub fn with<R>(
        &self,
        handle: u64,
        _affinity: Affinity,
        f: impl FnOnce(&mut T) -> R,
    ) -> Result<R, CallError> {
        self.sweep();
        let value = {
            let mut owned = self.owned.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = owned
                .slots
                .get_mut(&handle)
                .filter(|entry| !entry.released)
                .ok_or_else(|| stale(handle))?;
            if entry.slot.owner != std::thread::current().id() {
                return Err(wrong_thread());
            }
            // Only the owner thread calls, so another thread is never in one.
            begin(&mut entry.slot)?.ok_or_else(reentrant)?
        };
        Restore { table: &self.owned, idle: None, handle, value: Some(value) }.call(f)
    }

    /// Removes an instance: dropped here on its owner thread; released for
    /// its owner to drop when freed from another — even while the owner is
    /// in a call on it, which then drops it when the call ends (L5-F20: a
    /// finalizer's free is never refused). From another thread it waits for
    /// a callback of the instance's events that the owner is in.
    ///
    /// # Errors
    ///
    /// A stale handle, or a free from inside a call on the instance.
    pub fn remove(&self, handle: u64) -> Result<(), CallError> {
        self.sweep();
        let removed = {
            let mut owned = self.owned.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = owned
                .slots
                .get_mut(&handle)
                .filter(|entry| !entry.released)
                .ok_or_else(|| stale(handle))?;
            if entry.slot.owner != std::thread::current().id() {
                entry.released = true;
                let deliveries = entry.slot.deliveries.clone();
                owned.released.push(handle);
                drop(owned);
                deliveries.end();
                return Ok(());
            }
            if matches!(entry.slot.state, State::InCall(_)) {
                return Err(reentrant());
            }
            owned.slots.remove(&handle)
        };
        if let Some(OwnerSlot { slot, .. }) = removed {
            slot.deliveries.end();
        }
        Ok(())
    }
}

impl<T> Default for OwnerTable<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for OwnerTable<T> {
    fn drop(&mut self) {
        let here = std::thread::current().id();
        let owned = self.owned.get_mut().unwrap_or_else(PoisonError::into_inner);
        for (_, entry) in std::mem::take(&mut owned.slots) {
            if entry.slot.owner != here {
                // Never dropped off its owner thread: leaked instead.
                std::mem::forget(entry);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn a_reentrant_call_is_busy_and_a_panic_is_contained() {
        let table = HandleTable::new();
        let handle = table.insert(5_u32, &Deliveries::default());
        let inner = table.with(handle, Affinity::Owner, |value| {
            *value += 1;
            (
                table.with(handle, Affinity::Owner, |_| ()).unwrap_err().code,
                table.remove(handle).unwrap_err().code,
            )
        });
        assert_eq!(inner, Ok((status::BUSY, status::BUSY)));
        assert_eq!(table.with(handle, Affinity::Any, |value| *value), Ok(6));
        let code = guard(|| table.with(handle, Affinity::Owner, |_| -> () { panic!("boom") }));
        assert_eq!(code, status::PANICKED);
        // SAFETY: `last_error` points at this thread's live message.
        let message = unsafe { CStr::from_ptr(last_error()) }.to_str().unwrap().to_owned();
        assert!(message.contains("boom"), "{message}");
        // L5-F20: the instance the panic may have half-changed is kept from
        // every later call, and can still be freed.
        assert_eq!(
            table.with(handle, Affinity::Owner, |value| *value).unwrap_err().code,
            status::POISONED
        );
        table.remove(handle).unwrap();
        assert!(!table.contains(handle));
        assert_eq!(
            table.with(handle, Affinity::Owner, |_| ()).unwrap_err().code,
            status::INVALID_HANDLE
        );
    }

    // The panic of the payload's drop left through the exported function,
    // which ends the host's process: so this runs in one of its own.
    #[test]
    #[cfg_attr(miri, ignore = "it starts a process")]
    fn a_payload_whose_drop_panics_does_not_end_the_host() {
        struct Bomb;
        impl Drop for Bomb {
            fn drop(&mut self) {
                panic!("the payload's own drop");
            }
        }
        extern "C" fn exported() -> i32 {
            guard(|| std::panic::panic_any(Bomb))
        }
        const ALONE: &str = "RUSTNATIVE_TEST_ALONE";
        if std::env::var_os(ALONE).is_some() {
            assert_eq!(exported(), status::PANICKED);
            // SAFETY: `last_error` is this thread's string, which nothing has changed since.
            let message = unsafe { CStr::from_ptr(last_error()) }.to_str().unwrap();
            assert!(message.contains("the implementation panicked"), "{message}");
            return;
        }
        let name = "runtime::tests::a_payload_whose_drop_panics_does_not_end_the_host";
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(ALONE, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && said.contains("1 passed"), "{}\n{said}", output.status);
    }

    #[test]
    fn owner_affinity_is_checked() {
        let table = Arc::new(HandleTable::new());
        let handle = table.insert(1_u32, &Deliveries::default());
        let other = Arc::clone(&table);
        let codes = std::thread::spawn(move || {
            (
                other.with(handle, Affinity::Owner, |_| ()).unwrap_err().code,
                other.with(handle, Affinity::Any, |value| *value).unwrap(),
            )
        })
        .join()
        .unwrap();
        assert_eq!(codes, (status::WRONG_THREAD, 1));
    }

    // L5-F18: `[thread = any]` calls from many threads wait their turn; none
    // is refused.
    #[test]
    fn any_thread_calls_under_contention_are_serialized_never_busy() {
        // Under Miri the many took fifty minutes.
        const CALLS: u64 = if cfg!(miri) { 100 } else { 10_000 };
        let table = Arc::new(HandleTable::new());
        let handle = table.insert(0_u64, &Deliveries::default());
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let table = Arc::clone(&table);
                std::thread::spawn(move || {
                    (0..CALLS)
                        .filter(|_| table.with(handle, Affinity::Any, |count| *count += 1).is_err())
                        .count()
                })
            })
            .collect();
        let refused: usize = threads.into_iter().map(|thread| thread.join().unwrap()).sum();
        assert_eq!(refused, 0);
        assert_eq!(table.with(handle, Affinity::Any, |count| *count), Ok(8 * CALLS));
        // Freeing waits for a call in progress on another thread, too.
        let (entered, release) = (channel(), channel::<()>());
        let busy = Arc::clone(&table);
        let caller = std::thread::spawn(move || {
            busy.with(handle, Affinity::Any, |_| {
                entered.0.send(()).unwrap();
                release.1.recv().unwrap();
            })
        });
        entered.1.recv().unwrap();
        let freer = Arc::clone(&table);
        let free = std::thread::spawn(move || freer.remove(handle));
        release.0.send(()).unwrap();
        assert_eq!(caller.join().unwrap(), Ok(()));
        assert_eq!(free.join().unwrap(), Ok(()));
        assert_eq!(table.remove(handle).unwrap_err().code, status::INVALID_HANDLE);
    }

    fn waiting(table: &HandleTable<u64>, handle: u64) -> usize {
        table.slots.lock().unwrap().get(&handle).map_or(0, |entry| entry.waiting.len())
    }

    /// Holds `handle`'s instance in a call on another thread until the
    /// returned sender is dropped.
    fn hold(
        table: &Arc<HandleTable<u64>>,
        handle: u64,
    ) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
        let (entered, release) = (channel(), channel::<()>());
        let holder = Arc::clone(table);
        let thread = std::thread::spawn(move || {
            holder
                .with(handle, Affinity::Any, |_| {
                    entered.0.send(()).unwrap();
                    assert!(release.1.recv().is_err(), "released by dropping the sender");
                })
                .unwrap();
        });
        entered.1.recv().unwrap();
        (release.0, thread)
    }

    // L5.8: waiting is first come, first served.
    #[test]
    fn waiting_calls_take_the_instance_in_the_order_they_arrived() {
        let table = Arc::new(HandleTable::new());
        let handle = table.insert(0_u64, &Deliveries::default());
        let (release, holder) = hold(&table, handle);
        let order = Arc::new(Mutex::new(Vec::new()));
        let waiters: Vec<_> = (0..6)
            .map(|index| {
                let (shared, order) = (Arc::clone(&table), Arc::clone(&order));
                let waiter = std::thread::spawn(move || {
                    shared.with(handle, Affinity::Any, |_| order.lock().unwrap().push(index))
                });
                while waiting(&table, handle) < index + 1 {
                    assert!(!waiter.is_finished(), "it ended without waiting for its turn");
                    std::thread::yield_now();
                }
                waiter
            })
            .collect();
        drop(release);
        holder.join().unwrap();
        for waiter in waiters {
            assert_eq!(waiter.join().unwrap(), Ok(()));
        }
        assert_eq!(*order.lock().unwrap(), vec![0, 1, 2, 3, 4, 5]);
    }

    // L5.8: waiting is bounded; one that gives up leaves the line.
    #[test]
    fn a_wait_longer_than_the_limit_times_out_and_leaves_the_line() {
        let table = Arc::new(HandleTable::waiting_at_most(Duration::from_millis(50)));
        let handle = table.insert(0_u64, &Deliveries::default());
        let (release, holder) = hold(&table, handle);
        let other = Arc::clone(&table);
        let codes = std::thread::spawn(move || {
            (
                other.with(handle, Affinity::Any, |_| ()).unwrap_err().code,
                other.remove(handle).unwrap_err().code,
            )
        })
        .join()
        .unwrap();
        assert_eq!(codes, (status::TIMED_OUT, status::TIMED_OUT));
        assert_eq!(waiting(&table, handle), 0);
        drop(release);
        holder.join().unwrap();
        assert_eq!(table.with(handle, Affinity::Any, |value| *value), Ok(0));
    }

    /// Sets its flag when dropped; `!Send`, like a component tree.
    struct Tracked(Arc<AtomicBool>, std::marker::PhantomData<*const ()>);

    impl Tracked {
        fn new() -> (Self, Arc<AtomicBool>) {
            let dropped = Arc::new(AtomicBool::new(false));
            (Self(Arc::clone(&dropped), std::marker::PhantomData), dropped)
        }
    }

    impl Drop for Tracked {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    // L5-F20: an owner-only instance freed from another thread (a .NET
    // finalizer) loses its handle at once and is dropped on its owner.
    #[test]
    fn an_owner_instance_freed_elsewhere_is_dropped_on_its_owner() {
        let (tracked, dropped) = Tracked::new();
        let table = OwnerTable::new();
        let handle = table.insert(tracked, &Deliveries::default());
        let codes = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    (
                        table.with(handle, Affinity::Owner, |_| ()).unwrap_err().code,
                        table.remove(handle),
                    )
                })
                .join()
                .unwrap()
        });
        assert_eq!(codes, (status::WRONG_THREAD, Ok(())));
        assert!(!dropped.load(Ordering::SeqCst), "not dropped on the finalizer's thread");
        assert!(!table.contains(handle));
        assert_eq!(
            table.with(handle, Affinity::Owner, |_| ()).unwrap_err().code,
            status::INVALID_HANDLE
        );
        assert!(dropped.load(Ordering::SeqCst), "dropped at the owner's next call");
        assert_eq!(table.remove(handle).unwrap_err().code, status::INVALID_HANDLE);
    }

    // L5-F20: a finalizer's free is not refused while the owner is in a
    // call on the instance; the call ends, then the instance is dropped.
    #[test]
    fn an_owner_instance_freed_elsewhere_during_a_call_is_dropped_when_it_ends() {
        let (tracked, dropped) = Tracked::new();
        let table = OwnerTable::new();
        let handle = table.insert(tracked, &Deliveries::default());
        let freed = table.with(handle, Affinity::Owner, |_| {
            let freed =
                std::thread::scope(|scope| scope.spawn(|| table.remove(handle)).join().unwrap());
            assert!(!dropped.load(Ordering::SeqCst), "not dropped during the call");
            freed
        });
        assert_eq!(freed, Ok(Ok(())));
        assert!(!table.contains(handle));
        assert!(dropped.load(Ordering::SeqCst), "dropped when the call ended");
        table.sweep();
        assert!(table.owned.lock().unwrap().slots.is_empty(), "and its slot swept");
    }

    // R4: a table shared by threads is `Sync` whatever it holds, and one
    // dropped on a thread never drops another thread's value.
    #[test]
    #[cfg_attr(miri, ignore = "it leaks another thread's value, as it says")]
    fn a_dropped_table_leaks_the_values_other_threads_own() {
        static SHARED: OwnerTable<std::rc::Rc<u32>> = OwnerTable::new();
        let handle = SHARED.insert(std::rc::Rc::new(1), &Deliveries::default());
        assert_eq!(SHARED.with(handle, Affinity::Owner, |value| **value), Ok(1));
        let table = OwnerTable::new();
        let (mine, mine_dropped) = Tracked::new();
        table.insert(mine, &Deliveries::default());
        let theirs_dropped = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let (theirs, dropped) = Tracked::new();
                    table.insert(theirs, &Deliveries::default());
                    dropped
                })
                .join()
                .unwrap()
        });
        drop(table);
        assert!(mine_dropped.load(Ordering::SeqCst), "this thread's value is dropped");
        assert!(!theirs_dropped.load(Ordering::SeqCst), "another thread's value is leaked");
    }

    // R10: a sweep looks at the released slots alone.
    #[test]
    #[cfg_attr(miri, ignore = "it leaks another thread's value")]
    fn a_sweep_drops_only_this_threads_released_instances() {
        let table = OwnerTable::new();
        let handles: Vec<u64> =
            (0..4).map(|_| table.insert(Tracked::new().0, &Deliveries::default())).collect();
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    for handle in &handles {
                        table.remove(*handle).unwrap();
                    }
                    table.insert(Tracked::new().0, &Deliveries::default())
                })
                .join()
                .unwrap()
        });
        assert_eq!(table.owned.lock().unwrap().released.len(), 4);
        table.sweep();
        let owned = table.owned.lock().unwrap();
        assert_eq!(owned.released, Vec::<u64>::new());
        assert_eq!(owned.slots.len(), 1, "the other thread's instance stays");
    }

    // L5-F20: a registration that ended, or a freed instance, stops the
    // events raised before.
    #[test]
    fn a_raised_event_is_delivered_only_while_both_are_live() {
        let delivered = Arc::new(AtomicU64::new(0));
        let raise = |registration: &Registration| {
            let delivered = Arc::clone(&delivered);
            Raised::new(registration, move || {
                delivered.fetch_add(1, Ordering::SeqCst);
            })
        };
        let deliveries = Deliveries::default();
        let (removed, kept) = (deliveries.register("changed"), deliveries.register("changed"));
        raise(&removed).deliver();
        let (ended, still) = (raise(&removed), raise(&kept));
        removed.end();
        ended.deliver();
        still.deliver();
        assert_eq!(delivered.load(Ordering::SeqCst), 2, "one ended, the other not");
        let freed = raise(&kept);
        deliveries.end();
        freed.deliver();
        assert_eq!(delivered.load(Ordering::SeqCst), 2);
    }

    // L5d.3: the one export outside `guard` cannot panic.
    #[test]
    fn last_error_is_this_threads_message() {
        set_last_error("one\0two");
        // SAFETY: `last_error` points at this thread's live message.
        let message = unsafe { CStr::from_ptr(last_error()) }.to_str().unwrap().to_owned();
        assert_eq!(message, "one two");
    }

    // What a development build says of a wait that lasts: the event, once.
    #[test]
    #[cfg(debug_assertions)]
    fn a_wait_for_a_callback_that_lasts_names_its_event() {
        let deliveries = Deliveries::default();
        let registration = deliveries.register("changed");
        let (entered, release) = (channel(), channel::<()>());
        let running = std::thread::spawn({
            let registration = registration.clone();
            move || {
                Raised::new(&registration, move || {
                    entered.0.send(()).unwrap();
                    release.1.recv().unwrap();
                })
                .deliver();
            }
        });
        entered.1.recv().unwrap();
        registration.end();
        let said = RefCell::new(Vec::new());
        deliveries.wait(
            |_| true,
            Duration::from_millis(20),
            |event| {
                said.borrow_mut().push(event.to_owned());
                release.0.send(()).unwrap();
            },
        );
        assert_eq!(said.take(), ["changed"]);
        running.join().unwrap();
    }
}
