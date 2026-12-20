//! What generated bindings call at run time: the handle table, panic
//! containment, the thread check, and string ownership.
//!
//! Every generated `extern "C"` function returns a [`status`] code and
//! writes its result through an out-pointer, so no failure — a panic, a
//! wrong thread, a stale handle, invalid UTF-8 — can cross the boundary as
//! anything but a number, and the message behind it is available from the
//! library's `last_error`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::ThreadId;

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
}

/// Which threads may call a method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

/// Runs a generated function's body, containing a panic and recording the
/// message of any failure.
pub fn guard(body: impl FnOnce() -> Result<(), (i32, String)>) -> i32 {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(Ok(())) => status::OK,
        Ok(Err((code, message))) => {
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
pub fn fail(code: i32, message: impl Into<String>) -> (i32, String) {
    (code, message.into())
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
pub unsafe fn borrow_str<'a>(pointer: *const c_char, name: &str) -> Result<&'a str, (i32, String)> {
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
pub unsafe fn write<T>(out: *mut T, value: T) -> Result<(), (i32, String)> {
    if out.is_null() {
        return Err(fail(status::INVALID_ARGUMENT, "the result pointer is null"));
    }
    // SAFETY: non-null and valid for a write per this function's contract.
    unsafe { out.write(value) };
    Ok(())
}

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
}

/// A table entry that holds a [`Slot`].
trait Entry<T> {
    fn slot(&mut self) -> &mut Slot<T>;
}

impl<T> Entry<T> for Slot<T> {
    fn slot(&mut self) -> &mut Slot<T> {
        self
    }
}

fn poisoned() -> (i32, String) {
    fail(status::POISONED, "an earlier call into the instance panicked: free it")
}

fn reentrant() -> (i32, String) {
    fail(status::BUSY, "the instance is in a call on this thread already")
}

fn stale(handle: u64) -> (i32, String) {
    fail(status::INVALID_HANDLE, format!("{handle} is not an instance"))
}

fn wrong_thread() -> (i32, String) {
    fail(status::WRONG_THREAD, "called from a thread that does not own the instance")
}

/// Takes the instance out of `slot` for a call on this thread, or says why
/// not; `Ok(None)` when another thread is in a call.
fn begin<T>(slot: &mut Slot<T>) -> Result<Option<Box<T>>, (i32, String)> {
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
/// wakes the threads waiting for it.
struct Restore<'a, E: Entry<T>, T> {
    slots: &'a Mutex<BTreeMap<u64, E>>,
    idle: Option<&'a Condvar>,
    handle: u64,
    value: Option<Box<T>>,
}

impl<E: Entry<T>, T> Drop for Restore<'_, E, T> {
    fn drop(&mut self) {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let (Some(entry), Some(value)) = (slots.get_mut(&self.handle), self.value.take()) {
            entry.slot().state =
                if std::thread::panicking() { State::Poisoned(value) } else { State::Idle(value) };
        }
        drop(slots);
        if let Some(idle) = self.idle {
            idle.notify_all();
        }
    }
}

impl<E: Entry<T>, T> Restore<'_, E, T> {
    fn call<R>(mut self, f: impl FnOnce(&mut T) -> R) -> Result<R, (i32, String)> {
        self.value.as_deref_mut().map(f).ok_or_else(reentrant)
    }
}

/// Instances the host holds by handle, for a service with a method any
/// thread may call. A call has the instance to itself: a call from another
/// thread waits until it is free (`[thread = any]` is serialized, L5-F18);
/// a call from the thread already in a call gets [`status::BUSY`] rather
/// than a deadlock or an aliased `&mut`.
pub struct HandleTable<T> {
    slots: Mutex<BTreeMap<u64, Slot<T>>>,
    idle: Condvar,
    next: AtomicU64,
}

impl<T: Send> HandleTable<T> {
    /// An empty table (usable in a `static`).
    #[must_use]
    pub const fn new() -> Self {
        Self { slots: Mutex::new(BTreeMap::new()), idle: Condvar::new(), next: AtomicU64::new(1) }
    }

    /// Adds an instance owned by the calling thread; returns its handle
    /// (never 0, never reused).
    pub fn insert(&self, value: T) -> u64 {
        let handle = self.next.fetch_add(1, Ordering::Relaxed);
        let slot = Slot { state: State::Idle(Box::new(value)), owner: std::thread::current().id() };
        self.slots.lock().unwrap_or_else(PoisonError::into_inner).insert(handle, slot);
        handle
    }

    /// Waits until no other thread is in a call on `handle`, then runs
    /// `then` on its slot under the table's lock.
    fn when_free<R>(
        &self,
        handle: u64,
        affinity: Affinity,
        then: impl Fn(&mut BTreeMap<u64, Slot<T>>) -> Result<Option<R>, (i32, String)>,
    ) -> Result<R, (i32, String)> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let slot = slots.get(&handle).ok_or_else(|| stale(handle))?;
            if affinity == Affinity::Owner && slot.owner != std::thread::current().id() {
                return Err(wrong_thread());
            }
            if let Some(result) = then(&mut slots)? {
                return Ok(result);
            }
            slots = self.idle.wait(slots).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Calls `f` with the instance.
    ///
    /// # Errors
    ///
    /// A stale handle, the wrong thread, a call already in progress on
    /// this thread, or an instance an earlier call panicked in.
    pub fn with<R>(
        &self,
        handle: u64,
        affinity: Affinity,
        f: impl FnOnce(&mut T) -> R,
    ) -> Result<R, (i32, String)> {
        let value = self.when_free(handle, affinity, |slots| {
            slots.get_mut(&handle).map_or_else(|| Err(stale(handle)), begin)
        })?;
        Restore { slots: &self.slots, idle: Some(&self.idle), handle, value: Some(value) }.call(f)
    }

    /// Removes and drops an instance — from any thread, its value being
    /// `Send` — once no other thread is in a call on it.
    ///
    /// # Errors
    ///
    /// A stale handle, or a call in progress on this thread.
    pub fn remove(&self, handle: u64) -> Result<(), (i32, String)> {
        let removed = self.when_free(handle, Affinity::Any, |slots| {
            let here = std::thread::current().id();
            match slots.get(&handle).map(|slot| &slot.state) {
                Some(State::InCall(thread)) if *thread == here => Err(reentrant()),
                Some(State::InCall(_)) => Ok(None),
                _ => Ok(slots.remove(&handle)),
            }
        })?;
        drop(removed);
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

impl<T> Entry<T> for OwnerSlot<T> {
    fn slot(&mut self) -> &mut Slot<T> {
        &mut self.slot
    }
}

// SAFETY: an `OwnerSlot`'s value is read, written, and dropped only on its
// `owner` thread: `OwnerTable::take` checks the thread before handing the
// value out, and `sweep` drops only released slots this thread owns. Other
// threads only move the `Box` pointer within the map or set `released`,
// never touching the value it points at.
unsafe impl<T> Send for OwnerSlot<T> {}

/// Instances of a service whose every method is `[thread = owner]`: the
/// implementation need not be `Send` (it may hold a component tree, which
/// is not), because nothing but its owner thread ever reaches it.
///
/// Freeing one from another thread (a .NET finalizer does) ends its handle
/// at once; the value is dropped on its owner thread, at that thread's next
/// call into this service — never, if that thread makes none.
pub struct OwnerTable<T> {
    slots: Mutex<BTreeMap<u64, OwnerSlot<T>>>,
    next: AtomicU64,
}

impl<T> OwnerTable<T> {
    /// An empty table (usable in a `static`).
    #[must_use]
    pub const fn new() -> Self {
        Self { slots: Mutex::new(BTreeMap::new()), next: AtomicU64::new(1) }
    }

    /// Drops the instances this thread owns that were freed from another.
    fn sweep(&self) {
        let here = std::thread::current().id();
        let released: Vec<OwnerSlot<T>> = {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            let handles: Vec<u64> = slots
                .iter()
                .filter(|(_, entry)| entry.released && entry.slot.owner == here)
                .map(|(handle, _)| *handle)
                .collect();
            handles.iter().filter_map(|handle| slots.remove(handle)).collect()
        };
        drop(released);
    }

    /// Adds an instance owned by the calling thread; returns its handle
    /// (never 0, never reused).
    pub fn insert(&self, value: T) -> u64 {
        self.sweep();
        let handle = self.next.fetch_add(1, Ordering::Relaxed);
        let slot = Slot { state: State::Idle(Box::new(value)), owner: std::thread::current().id() };
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(handle, OwnerSlot { slot, released: false });
        handle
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
    ) -> Result<R, (i32, String)> {
        self.sweep();
        let value = {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = slots
                .get_mut(&handle)
                .filter(|entry| !entry.released)
                .ok_or_else(|| stale(handle))?;
            if entry.slot.owner != std::thread::current().id() {
                return Err(wrong_thread());
            }
            // Only the owner thread calls, so another thread is never in one.
            begin(&mut entry.slot)?.ok_or_else(reentrant)?
        };
        Restore { slots: &self.slots, idle: None, handle, value: Some(value) }.call(f)
    }

    /// Removes an instance: dropped here on its owner thread, released for
    /// its owner to drop when freed from another.
    ///
    /// # Errors
    ///
    /// A stale handle, or a call in progress.
    pub fn remove(&self, handle: u64) -> Result<(), (i32, String)> {
        self.sweep();
        let removed = {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = slots
                .get_mut(&handle)
                .filter(|entry| !entry.released)
                .ok_or_else(|| stale(handle))?;
            if matches!(entry.slot.state, State::InCall(_)) {
                return Err(fail(status::BUSY, "the instance is in a call"));
            }
            if entry.slot.owner != std::thread::current().id() {
                entry.released = true;
                return Ok(());
            }
            slots.remove(&handle)
        };
        drop(removed);
        Ok(())
    }
}

impl<T> Default for OwnerTable<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reentrant_call_is_busy_and_a_panic_is_contained() {
        let table = HandleTable::new();
        let handle = table.insert(5_u32);
        let inner = table.with(handle, Affinity::Owner, |value| {
            *value += 1;
            table.with(handle, Affinity::Owner, |_| ()).unwrap_err().0
        });
        assert_eq!(inner, Ok(status::BUSY));
        assert_eq!(table.with(handle, Affinity::Any, |value| *value), Ok(6));
        let code = guard(|| table.with(handle, Affinity::Owner, |_| -> () { panic!("boom") }));
        assert_eq!(code, status::PANICKED);
        // SAFETY: `last_error` points at this thread's live message.
        let message = unsafe { CStr::from_ptr(last_error()) }.to_str().unwrap().to_owned();
        assert!(message.contains("boom"), "{message}");
        // L5-F20: the instance the panic may have half-changed is kept from
        // every later call, and can still be freed.
        assert_eq!(
            table.with(handle, Affinity::Owner, |value| *value).unwrap_err().0,
            status::POISONED
        );
        table.remove(handle).unwrap();
        assert_eq!(
            table.with(handle, Affinity::Owner, |_| ()).unwrap_err().0,
            status::INVALID_HANDLE
        );
    }

    #[test]
    fn owner_affinity_is_checked() {
        let table = std::sync::Arc::new(HandleTable::new());
        let handle = table.insert(1_u32);
        let other = std::sync::Arc::clone(&table);
        let codes = std::thread::spawn(move || {
            (
                other.with(handle, Affinity::Owner, |_| ()).unwrap_err().0,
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
        let table = std::sync::Arc::new(HandleTable::new());
        let handle = table.insert(0_u64);
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let table = std::sync::Arc::clone(&table);
                std::thread::spawn(move || {
                    (0..10_000)
                        .filter(|_| table.with(handle, Affinity::Any, |count| *count += 1).is_err())
                        .count()
                })
            })
            .collect();
        let refused: usize = threads.into_iter().map(|thread| thread.join().unwrap()).sum();
        assert_eq!(refused, 0);
        assert_eq!(table.with(handle, Affinity::Any, |count| *count), Ok(80_000));
        // Freeing waits for a call in progress on another thread, too.
        let (entered, release) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
        let busy = std::sync::Arc::clone(&table);
        let caller = std::thread::spawn(move || {
            busy.with(handle, Affinity::Any, |_| {
                entered.0.send(()).unwrap();
                release.1.recv().unwrap();
            })
        });
        entered.1.recv().unwrap();
        let freer = std::sync::Arc::clone(&table);
        let free = std::thread::spawn(move || freer.remove(handle));
        release.0.send(()).unwrap();
        assert_eq!(caller.join().unwrap(), Ok(()));
        assert_eq!(free.join().unwrap(), Ok(()));
        assert_eq!(table.remove(handle).unwrap_err().0, status::INVALID_HANDLE);
    }

    // L5-F20: an owner-only instance freed from another thread (a .NET
    // finalizer) loses its handle at once and is dropped on its owner.
    #[test]
    fn an_owner_instance_freed_elsewhere_is_dropped_on_its_owner() {
        struct Tracked(std::rc::Rc<std::cell::Cell<bool>>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let dropped = std::rc::Rc::new(std::cell::Cell::new(false));
        let table = std::sync::Arc::new(OwnerTable::new());
        let handle = table.insert(Tracked(std::rc::Rc::clone(&dropped)));
        let other = std::sync::Arc::clone(&table);
        let codes = std::thread::spawn(move || {
            (other.with(handle, Affinity::Owner, |_| ()).unwrap_err().0, other.remove(handle))
        })
        .join()
        .unwrap();
        assert_eq!(codes, (status::WRONG_THREAD, Ok(())));
        assert!(!dropped.get(), "not dropped on the finalizer's thread");
        assert_eq!(
            table.with(handle, Affinity::Owner, |_| ()).unwrap_err().0,
            status::INVALID_HANDLE
        );
        assert!(dropped.get(), "dropped at the owner's next call");
        assert_eq!(table.remove(handle).unwrap_err().0, status::INVALID_HANDLE);
    }

    // L5d.3: the one export outside `guard` cannot panic.
    #[test]
    fn last_error_is_this_threads_message() {
        set_last_error("one\0two");
        // SAFETY: `last_error` points at this thread's live message.
        let message = unsafe { CStr::from_ptr(last_error()) }.to_str().unwrap().to_owned();
        assert_eq!(message, "one two");
    }
}
