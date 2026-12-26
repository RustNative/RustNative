//! Which process this is, for a test that restarts an application inside one.
//!
//! What outlives a component but not the process (who sends which stored
//! mutation, say) is a `static`, which a real restart empties. One that a test
//! harness only plays does not, so it says that another process begins, and
//! such a `static` is kept for each number.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

thread_local! {
    static NUMBER: Cell<u64> = const { Cell::new(0) };
}

/// The process this thread plays: 0, the real one, unless
/// [`begin_another_process`] was called on this thread.
///
/// It is the thread's own. What another thread than the test's builds is in
/// process 0, whatever the test restarted.
#[doc(hidden)]
#[must_use]
pub fn process_number() -> u64 {
    NUMBER.get()
}

/// This thread plays another process from now on, one that no thread has
/// played before. For test harnesses only.
#[doc(hidden)]
pub fn begin_another_process() {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NUMBER.set(NEXT.fetch_add(1, Ordering::Relaxed));
}
