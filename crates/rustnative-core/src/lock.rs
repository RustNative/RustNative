//! The core's only lock, counted so that no callback runs under one
//! (L3-F25, indicator L3.4.11, E.2).
//!
//! A wake, a settlement, a task's poll, and a backend's waker are code the
//! scheduler does not own: any of them may call back into the scheduler, and
//! the locks here are not reentrant, so calling one with a lock held
//! deadlocks (L3-F25: the backend waker ran while the waker slot's guard,
//! a scrutinee temporary, was still alive). The same holds for a store, a
//! service, or a crash report's queue, whose lock such code can come back
//! to. So every lock in the core is a [`Lock`], which counts the locks this
//! thread holds in debug builds, and every place that hands control to such
//! code calls [`call_out`] first, which asserts the count is zero. A lock
//! taken any other way would not be counted:
//! `rustnative-conformance/tests/architecture.rs` refuses one.

use std::ops::{Deref, DerefMut};
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::time::Duration;

#[cfg(debug_assertions)]
thread_local! {
    static HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A mutex whose guards are counted (see the [module documentation](self)).
/// It is not poisoned by a panic: what it holds is what the panic left.
#[derive(Default)]
pub(crate) struct Lock<T: ?Sized>(parking_lot::Mutex<T>);

/// A held [`Lock`].
pub(crate) struct Guard<'a, T: ?Sized>(parking_lot::MutexGuard<'a, T>);

impl<T> Lock<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(parking_lot::Mutex::new(value))
    }
}

impl<T: ?Sized> Lock<T> {
    pub(crate) fn lock(&self) -> Guard<'_, T> {
        Guard::counted(self.0.lock())
    }

    /// The lock, or `None` if another holds it for all of `wait`. Only a
    /// lock another holds is waited for by the clock, which
    /// `wasm32-unknown-unknown` has none of: reading it there is a panic.
    pub(crate) fn try_lock_for(&self, wait: Duration) -> Option<Guard<'_, T>> {
        self.0.try_lock_for(wait).map(Guard::counted)
    }
}

/// As for `std`'s mutex, which every value here was behind before: a type
/// that holds a lock may be used across `catch_unwind`.
impl<T: ?Sized> UnwindSafe for Lock<T> {}
impl<T: ?Sized> RefUnwindSafe for Lock<T> {}

impl<T: ?Sized + std::fmt::Debug> std::fmt::Debug for Lock<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl<'a, T: ?Sized> Guard<'a, T> {
    fn counted(guard: parking_lot::MutexGuard<'a, T>) -> Self {
        #[cfg(debug_assertions)]
        HELD.with(|held| held.set(held.get() + 1));
        Self(guard)
    }
}

impl<T: ?Sized> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        HELD.with(|held| held.set(held.get() - 1));
    }
}

impl<T: ?Sized> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

/// Asserts, in debug builds, that this thread holds no lock of the core's:
/// called just before the core runs code it does not own (`what`).
///
/// # Panics
///
/// In debug builds, when a [`Lock`] is held: that is the deadlock L3-F25
/// describes, caught on every path rather than only the one that re-enters.
#[track_caller]
pub(crate) fn call_out(what: &str) {
    #[cfg(debug_assertions)]
    HELD.with(|held| {
        assert!(held.get() == 0, "{what} would run with {} of the core's lock(s) held", held.get());
    });
    #[cfg(not(debug_assertions))]
    let _ = what;
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;

    #[test]
    fn a_call_out_under_a_lock_is_caught() {
        let lock = Lock::new(0_u8);
        call_out("nothing held");
        let guard = lock.lock();
        let caught = std::panic::catch_unwind(|| call_out("a callback")).is_err();
        drop(guard);
        assert!(caught);
        call_out("released");
    }

    #[test]
    fn a_lock_waited_for_is_counted_and_one_not_had_is_not() {
        let lock = Lock::new(0_u8);
        let guard = lock.try_lock_for(Duration::ZERO);
        let had = guard.is_some();
        let counted = HELD.with(std::cell::Cell::get);
        let refused = lock.try_lock_for(Duration::ZERO).is_none();
        let after = HELD.with(std::cell::Cell::get);
        // A guard that was not counted would take one off a count of none
        // when it is dropped, and fail there instead of below.
        if counted == 0 {
            std::mem::forget(guard);
        } else {
            drop(guard);
        }
        assert!(had, "nobody held it");
        assert_eq!(counted, 1, "the one waited for is counted");
        assert!(refused, "it is held");
        assert_eq!(after, 1, "the one refused is not");
        call_out("released");
    }
}
