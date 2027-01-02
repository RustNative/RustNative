//! The one place the group turns the `Application` borrow a run holds back
//! into a live reference.
//!
//! 1. The run owns the `Application`, or borrows it, until its loop has
//!    ended, so it outlives every window, callback, and queued work item that
//!    runs while the loop does.
//! 2. It is only reached from the main thread, which a debug build checks.
//! 3. Every use goes through [`HostRef::with`], and the work queue runs one
//!    item at a time, never nested (`Backend::enter`).
//!
//! A view's action can outlive the loop, so the reference is withdrawn when
//! the run ends (`Backend::detach`): a callback reached later finds no
//! application rather than a dangling one.

use std::marker::PhantomData;
use std::ptr::NonNull;

use objc2::MainThreadMarker;

/// A non-owning reference to a value a run borrows for its whole extent.
pub struct HostRef<T> {
    ptr: NonNull<T>,
    _owner: PhantomData<*mut T>,
}

fn assert_main() {
    debug_assert!(
        MainThreadMarker::new().is_some(),
        "the application is only reached from the main thread"
    );
}

impl<T> Clone for HostRef<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for HostRef<T> {}

impl<T> std::fmt::Debug for HostRef<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostRef").finish_non_exhaustive()
    }
}

impl<T> HostRef<T> {
    /// Captures a borrow the run holds for its whole extent.
    ///
    /// # Safety
    ///
    /// The referent outlives every use of this reference and its copies, and
    /// the original borrow is not used while one may still be.
    pub unsafe fn new(value: &mut T) -> Self {
        assert_main();
        Self { ptr: NonNull::from(value), _owner: PhantomData }
    }

    /// Runs `f` with a unique borrow of the referent.
    ///
    /// # Safety
    ///
    /// No other borrow of the referent is live while `f` runs, and `f` does
    /// not reach another use of this reference.
    pub unsafe fn with<R>(self, f: impl FnOnce(&mut T) -> R) -> R {
        assert_main();
        // SAFETY: not null by construction; live and unaliased by this
        // function's contract and the module's points 1 to 3.
        f(unsafe { &mut *self.ptr.as_ptr() })
    }
}
