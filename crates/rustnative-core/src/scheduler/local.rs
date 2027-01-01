//! The single-threaded executor seam: tasks that never leave the UI thread.
//!
//! [`super::Executor`] runs `Send` futures, which is right for work that
//! belongs on a thread pool and wrong for two kinds of host this framework
//! targets: a browser, whose DOM and most Web APIs exist only on the main
//! thread, and a single-core embedded loop with no threads to send to. Both
//! need futures that are `!Send` — ones holding an `Rc`, a host object, or a
//! main-thread-only binding — to be first-class component tasks with the
//! same ownership, cancellation, and message delivery as any other.
//!
//! [`LocalExecutor`] is that seam, and [`LocalPool`] is the implementation
//! every component tree carries: it lives on the tree's own thread, is
//! polled when the tree pumps its tasks, and wakes the host through the
//! same waker the thread-pool executor uses, so a backend that already
//! pumps tasks on wake needs no change to run local ones. A host with its
//! own main-thread executor (a browser's microtask queue, say) drives the
//! pool from it by calling [`crate::ComponentTree::pump_tasks`] when woken.
//!
//! A pump polls each ready task once (L3-F22, L3-RP2): a task that yields
//! by waking itself is polled again at the next pump, after the host's loop
//! has handled what was waiting — input, paint, a close. Only a task that
//! never returns from `poll` blocks the UI thread; split long synchronous
//! work into awaited steps, or move it off the thread
//! ([`crate::scheduler::Background::compute`]).

use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use super::ExecutorHandle;
use super::queue::RunQueue;

/// A boxed, type-erased, `!Send` unit future — what
/// [`LocalExecutor::spawn_local`] accepts.
pub type LocalBoxedTask = Pin<Box<dyn Future<Output = ()>>>;

/// An executor for futures that must stay on the thread that created them.
///
/// Sealed for now: a component tree makes its own [`LocalPool`] and takes no
/// other. It is opened when a tree can be given one.
pub trait LocalExecutor: sealed::Sealed {
    /// Takes ownership of `task`, to be polled on this executor's thread.
    fn spawn_local(&self, task: LocalBoxedTask) -> Box<dyn ExecutorHandle>;

    /// Polls each task that was ready when the call began, once, and
    /// returns. A task woken meanwhile — by itself, by another, or spawned
    /// — is polled by a later call, which its wake has asked the host for.
    /// [`crate::ComponentTree::pump_tasks`] calls this before delivering
    /// completed results.
    fn run_ready(&self);

    /// Whether a task is ready, waiting for the next [`Self::run_ready`]: a
    /// host whose own wakes are ignored while it pumps (see
    /// [`crate::ComponentTree::has_ready_tasks`]) asks this afterwards.
    fn has_ready_work(&self) -> bool;

    /// The number of tasks spawned and not yet finished or aborted.
    fn pending_task_count(&self) -> usize;

    /// Drops every task, as aborted: the thread that owns them is done (a
    /// component tree was dropped). A task can hold its own executor (a
    /// `deferred` keeps a [`crate::scheduler::Background`]), so without this
    /// it would never be dropped (M7). [`LocalPool`] drops them in the order
    /// they were started in. The default does nothing.
    ///
    /// An executor that shuts down is closed for good: a task spawned on it
    /// afterwards — from the drop of a task this shutdown drops, or from
    /// another thread — is dropped at once, never held where nothing polls
    /// it, and its handle reads as finished.
    fn shutdown(&self) {}
}

/// The default [`LocalExecutor`]: a pool polled on the component tree's own
/// thread, one bounded pass per [`LocalExecutor::run_ready`].
///
/// The pool never runs anything by itself. A task makes progress when the
/// thread that owns the pool calls [`LocalExecutor::run_ready`] — which is
/// what makes it a correct executor for a UI thread: a task is only ever
/// polled between messages, never in the middle of one, and each pass
/// polls a task at most once.
///
/// # Example
///
/// ```
/// use std::cell::Cell;
/// use std::rc::Rc;
/// use std::sync::Arc;
///
/// use rustnative_core::{LocalExecutor, LocalPool};
///
/// let pool = LocalPool::new(Arc::new(|| {}));
/// // An `Rc` is not `Send`: this future could not run on a thread pool.
/// let count = Rc::new(Cell::new(0));
/// let seen = Rc::clone(&count);
/// pool.spawn_local(Box::pin(async move { seen.set(seen.get() + 1) }));
///
/// assert_eq!(count.get(), 0, "nothing runs until the owning thread asks");
/// pool.run_ready();
/// assert_eq!(count.get(), 1);
/// assert_eq!(pool.pending_task_count(), 0);
/// ```
#[derive(Clone)]
pub struct LocalPool {
    queue: Rc<RunQueue<dyn Future<Output = ()>>>,
}

impl std::fmt::Debug for LocalPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPool").field("pending", &self.pending_task_count()).finish()
    }
}

impl LocalPool {
    /// A pool that calls `wake_host` whenever one of its tasks becomes
    /// ready, so the host knows to call [`LocalExecutor::run_ready`].
    #[must_use]
    pub fn new(wake_host: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { queue: Rc::new(RunQueue::new(Some(wake_host))) }
    }
}

mod sealed {
    /// What [`super::LocalExecutor`] is implemented for.
    pub trait Sealed {}
    impl Sealed for super::LocalPool {}
}

impl LocalExecutor for LocalPool {
    fn spawn_local(&self, task: LocalBoxedTask) -> Box<dyn ExecutorHandle> {
        self.queue.spawn(task)
    }

    fn run_ready(&self) {
        self.queue.run_pass();
    }

    fn has_ready_work(&self) -> bool {
        self.queue.has_ready_work()
    }

    fn pending_task_count(&self) -> usize {
        self.queue.len()
    }

    fn shutdown(&self) {
        self.queue.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Poll;

    /// A pool shut down takes no more work: a spawn is dropped at once and
    /// its handle reads as finished.
    #[test]
    fn a_spawn_on_a_shut_down_pool_is_dropped_at_once() {
        struct Flag(Rc<Cell<bool>>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let pool = LocalPool::new(Arc::new(|| {}));
        pool.shutdown();
        let dropped = Rc::new(Cell::new(false));
        let flag = Flag(Rc::clone(&dropped));
        let handle = pool.spawn_local(Box::pin(async move {
            let _flag = flag;
            std::future::pending::<()>().await;
        }));
        assert!(dropped.get(), "dropped at once");
        assert!(handle.is_finished());
        assert_eq!(pool.pending_task_count(), 0);
    }

    #[test]
    fn a_ready_task_wakes_the_host_and_runs_when_polled() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let pool = LocalPool::new(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let ran = Rc::new(Cell::new(false));
        let flag = Rc::clone(&ran);
        pool.spawn_local(Box::pin(async move { flag.set(true) }));
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "spawning asks the host for a pass");
        pool.run_ready();
        assert!(ran.get());
    }

    #[test]
    fn an_aborted_task_is_dropped_without_running() {
        let pool = LocalPool::new(Arc::new(|| {}));
        let ran = Rc::new(Cell::new(false));
        let flag = Rc::clone(&ran);
        let handle = pool.spawn_local(Box::pin(async move { flag.set(true) }));
        handle.abort();
        pool.run_ready();
        assert!(!ran.get());
        assert!(handle.is_finished());
        assert_eq!(pool.pending_task_count(), 0);
    }

    #[test]
    fn a_task_spawned_while_polling_runs_in_the_next_pass() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let pool = LocalPool::new(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let ran = Rc::new(Cell::new(false));
        let inner_pool = pool.clone();
        let flag = Rc::clone(&ran);
        pool.spawn_local(Box::pin(async move {
            inner_pool.spawn_local(Box::pin(async move { flag.set(true) }));
        }));
        pool.run_ready();
        assert!(!ran.get());
        assert!(pool.has_ready_work());
        assert_eq!(wakes.load(Ordering::SeqCst), 2, "the spawn asked the host for that pass");
        pool.run_ready();
        assert!(ran.get());
        assert!(!pool.has_ready_work());
    }

    // L3-F22, L3-RP2, indicator L3.4.13: a task that yields forever by
    // waking itself used to keep one call polling it for good.
    #[test]
    fn a_pass_returns_while_a_task_wakes_itself_forever() {
        let pool = LocalPool::new(Arc::new(|| {}));
        let spins = Rc::new(Cell::new(0_u32));
        let counter = Rc::clone(&spins);
        pool.spawn_local(Box::pin(std::future::poll_fn(move |cx| {
            counter.set(counter.get() + 1);
            cx.waker().wake_by_ref();
            Poll::<()>::Pending
        })));
        let ran = Rc::new(Cell::new(false));
        let flag = Rc::clone(&ran);
        pool.spawn_local(Box::pin(async move { flag.set(true) }));
        pool.run_ready();
        assert_eq!(spins.get(), 1, "polled once in the pass");
        assert!(ran.get(), "the task beside it still ran");
        pool.run_ready();
        assert_eq!(spins.get(), 2);
    }
}
