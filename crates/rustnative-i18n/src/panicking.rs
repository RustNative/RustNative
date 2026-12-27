//! What a panic on this thread is running under. Not about messages, and not
//! for applications: it is here because this is the one crate with no
//! dependencies that `rustnative_core` already has, so `rustnative_core::panic`
//! and `rustnative_interop::runtime::guard` can share one catch, and one mark
//! that core's panic hook reads, without interop taking core with it.
//! `rustnative_core::panic` documents what each of these means.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

thread_local! {
    /// How many containing catches this thread is inside.
    static CONTAINING: Cell<usize> = const { Cell::new(0) };
    /// Whether the innermost catch leaves the report to whoever receives
    /// the panic.
    static DEFERRING: Cell<bool> = const { Cell::new(false) };
    /// The innermost callback this thread is running ([`guarded`]), and
    /// whether the application's policy contains a panic there.
    static ENTRY: Cell<Option<(&'static str, Option<bool>)>> = const { Cell::new(None) };
    /// Whether the unwind on this thread is a cancellation's.
    static CANCELLING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f`, catching a panic it raises, with this catch's own report mode:
/// a catch nested in another owns the report of a panic it catches.
///
/// # Errors
///
/// The panic's payload, when `f` panicked.
pub fn catch<R>(contains: bool, deferred: bool, f: impl FnOnce() -> R) -> std::thread::Result<R> {
    let outer = DEFERRING.with(|deferring| deferring.replace(deferred));
    if contains {
        CONTAINING.with(|depth| depth.set(depth.get() + 1));
    }
    let cancelling = CANCELLING.with(|cancelling| cancelling.replace(false));
    let outcome = catch_unwind(AssertUnwindSafe(f));
    // Still so only if this ran in a destructor of that same unwind.
    CANCELLING.with(|current| current.set(cancelling && std::thread::panicking()));
    if contains {
        CONTAINING.with(|depth| depth.set(depth.get() - 1));
    }
    DEFERRING.with(|deferring| deferring.set(outer));
    outcome
}

/// Runs the body of a callback from outside Rust, named `entry`. Whether it
/// contains a panic is decided here alone, whatever catch is around it.
///
/// `policy` is what the application's panic policy says. `None` is for a
/// catch that contains a panic itself without having asked: a callback
/// nested in it goes by the decision around it, if there is one, or asks.
///
/// # Errors
///
/// The panic's payload, when `f` panicked.
pub fn guarded<R>(
    entry: &'static str,
    policy: Option<bool>,
    f: impl FnOnce() -> R,
) -> std::thread::Result<R> {
    let outer = ENTRY.with(Cell::get);
    let decided = policy.or_else(|| outer.and_then(|(_, decided)| decided));
    ENTRY.with(|current| current.set(Some((entry, decided))));
    let containing = CONTAINING.with(|depth| depth.replace(0));
    let outcome = catch(policy.unwrap_or(true), false, f);
    CONTAINING.with(|depth| depth.set(containing));
    ENTRY.with(|current| current.set(outer));
    outcome
}

/// Whether a panic raised on this thread now will be contained.
#[must_use]
pub fn is_contained() -> bool {
    !cfg!(panic = "abort") && CONTAINING.with(Cell::get) > 0
}

/// Whether a panic raised on this thread now is reported where it is
/// delivered.
#[must_use]
pub fn is_deferred() -> bool {
    !cfg!(panic = "abort") && DEFERRING.with(Cell::get)
}

/// The callback this thread is running, and whether the application's policy
/// contains a panic there: `None` when it has not been asked.
#[must_use]
pub fn entry() -> Option<(&'static str, Option<bool>)> {
    ENTRY.with(Cell::get)
}

/// Notes whether the unwind that begins, or has ended, is a cancellation's.
pub fn set_cancelling(cancelling: bool) {
    CANCELLING.with(|current| current.set(cancelling));
}

/// Whether this thread unwinds for a cancellation.
#[must_use]
pub fn is_cancelling() -> bool {
    std::thread::panicking() && CANCELLING.with(Cell::get)
}
