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

#[cfg(not(all(test, loom)))]
use std::ops::{Deref, DerefMut};
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::time::Duration;

// Miri refuses the system call with which `parking_lot_core` 0.9.12 waits
// for a lock another thread holds, so under Miri these are the standard
// library's locks and the core's threads are checked too (TST-15).
#[cfg(not(any(miri, all(test, loom))))]
use parking_lot::{Mutex, MutexGuard};
#[cfg(all(miri, not(all(test, loom))))]
use std::sync::{Mutex, MutexGuard};

#[cfg(all(debug_assertions, not(all(test, loom))))]
thread_local! {
    static HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
// A model's threads are all on one of the system's.
#[cfg(all(debug_assertions, test, loom))]
loom::thread_local! {
    static HELD: std::cell::Cell<usize> = std::cell::Cell::new(0);
}

/// A mutex whose guards are counted (see the [module documentation](self)).
/// It is not poisoned by a panic: what it holds is what the panic left.
#[cfg(not(all(test, loom)))]
#[derive(Default)]
pub(crate) struct Lock<T: ?Sized>(Mutex<T>);

/// A held [`Lock`].
#[cfg(not(all(test, loom)))]
pub(crate) struct Guard<'a, T: ?Sized>(MutexGuard<'a, T>);

#[cfg(all(test, loom))]
pub(crate) use modelled::{Guard, Lock};

#[cfg(not(all(test, loom)))]
impl<T> Lock<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }
}

#[cfg(not(all(test, loom)))]
impl<T: ?Sized> Lock<T> {
    pub(crate) fn lock(&self) -> Guard<'_, T> {
        let guard = self.0.lock();
        #[cfg(miri)]
        let guard = guard.unwrap_or_else(std::sync::PoisonError::into_inner);
        Guard::counted(guard)
    }

    /// The lock, or `None` if another holds it for all of `wait`. Only a
    /// lock another holds is waited for by the clock, which
    /// `wasm32-unknown-unknown` has none of: reading it there is a panic.
    pub(crate) fn try_lock_for(&self, wait: Duration) -> Option<Guard<'_, T>> {
        #[cfg(not(miri))]
        let guard = self.0.try_lock_for(wait);
        #[cfg(miri)]
        let guard = self.try_during(wait);
        guard.map(Guard::counted)
    }

    /// The standard library's lock does not wait for a time.
    #[cfg(miri)]
    fn try_during(&self, mut wait: Duration) -> Option<MutexGuard<'_, T>> {
        use std::sync::TryLockError;
        loop {
            match self.0.try_lock() {
                Ok(guard) => return Some(guard),
                Err(TryLockError::Poisoned(guard)) => return Some(guard.into_inner()),
                Err(TryLockError::WouldBlock) if wait.is_zero() => return None,
                Err(TryLockError::WouldBlock) => {
                    let nap = wait.min(Duration::from_millis(1));
                    std::thread::sleep(nap);
                    wait -= nap;
                }
            }
        }
    }
}

/// As for `std`'s mutex, which every value here was behind before: a type
/// that holds a lock may be used across `catch_unwind`.
impl<T: ?Sized> UnwindSafe for Lock<T> {}
impl<T: ?Sized> RefUnwindSafe for Lock<T> {}

#[cfg(not(all(test, loom)))]
impl<T: ?Sized + std::fmt::Debug> std::fmt::Debug for Lock<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(not(all(test, loom)))]
impl<'a, T: ?Sized> Guard<'a, T> {
    fn counted(guard: MutexGuard<'a, T>) -> Self {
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

#[cfg(not(all(test, loom)))]
impl<T: ?Sized> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

#[cfg(not(all(test, loom)))]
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

/// The same lock in a model (`scheduler/models.rs`): loom's, which switches
/// threads at it, taken around the value's own, which is then never waited
/// for. Made at its first use, as loom's cannot be a constant and some of the
/// core's locks are in statics.
#[cfg(all(test, loom))]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::unnecessary_wraps,
    reason = "only in a model, where a panic is the finding; the waits are the real lock's"
)]
mod modelled {
    use super::{Duration, HELD};

    #[derive(Default)]
    pub(crate) struct Lock<T: ?Sized> {
        turn: std::sync::OnceLock<loom::sync::Mutex<()>>,
        value: parking_lot::Mutex<T>,
    }

    /// Fields are dropped in order: the value is let go before the turn.
    pub(crate) struct Guard<'a, T: ?Sized> {
        value: parking_lot::MutexGuard<'a, T>,
        _turn: loom::sync::MutexGuard<'a, ()>,
    }

    impl<T> Lock<T> {
        pub(crate) const fn new(value: T) -> Self {
            Self { turn: std::sync::OnceLock::new(), value: parking_lot::Mutex::new(value) }
        }
    }

    impl<T: ?Sized> Lock<T> {
        pub(crate) fn lock(&self) -> Guard<'_, T> {
            let turn = self.turn.get_or_init(loom::sync::Mutex::default).lock().unwrap();
            HELD.with(|held| held.set(held.get() + 1));
            Guard { value: self.value.try_lock().expect("its turn came"), _turn: turn }
        }

        pub(crate) fn try_lock_for(&self, _wait: Duration) -> Option<Guard<'_, T>> {
            Some(self.lock())
        }
    }

    impl<T: ?Sized> std::fmt::Debug for Lock<T> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Lock")
        }
    }

    impl<T: ?Sized> std::ops::Deref for Guard<'_, T> {
        type Target = T;
        fn deref(&self) -> &T {
            &self.value
        }
    }

    impl<T: ?Sized> std::ops::DerefMut for Guard<'_, T> {
        fn deref_mut(&mut self) -> &mut T {
            &mut self.value
        }
    }
}

#[cfg(all(test, debug_assertions, not(loom)))]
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
