//! The scheduler's locks, counted so that no callback runs under one
//! (L3-F25, indicator L3.4.11, E.2).
//!
//! A wake, a settlement, a task's poll, and a backend's waker are code the
//! scheduler does not own: any of them may call back into the scheduler, and
//! the locks here are not reentrant, so calling one with a lock held
//! deadlocks (L3-F25: the backend waker ran while the waker slot's guard,
//! a scrutinee temporary, was still alive). Every lock in this module is a
//! [`Lock`], which counts the locks this thread holds in debug builds, and
//! every place that hands control to such code calls [`call_out`] first,
//! which asserts the count is zero.

use std::ops::{Deref, DerefMut};

#[cfg(debug_assertions)]
thread_local! {
    static HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A mutex whose guards are counted (see the [module documentation](self)).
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
        let guard = self.0.lock();
        #[cfg(debug_assertions)]
        HELD.with(|held| held.set(held.get() + 1));
        Guard(guard)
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

/// Asserts, in debug builds, that this thread holds no scheduler lock:
/// called just before the scheduler runs code it does not own (`what`).
///
/// # Panics
///
/// In debug builds, when a [`Lock`] is held: that is the deadlock L3-F25
/// describes, caught on every path rather than only the one that re-enters.
#[track_caller]
pub(crate) fn call_out(what: &str) {
    #[cfg(debug_assertions)]
    HELD.with(|held| {
        assert!(held.get() == 0, "{what} would run with {} scheduler lock(s) held", held.get());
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
}
