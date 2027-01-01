//! A pluggable async execution backend.
//!
//! The standards audit's P1.7 finding is that `rustnative-core` originally
//! hard-wired every [`super::Scheduler`] to one process-global,
//! `OnceLock`-backed, always-exactly-two-worker-thread Tokio runtime: every
//! `Application` in a process shared one executor whether or not that was
//! appropriate, tests shared global runtime state with each other and with
//! any real application in the same process, and there was no way for an
//! embedding host to supply its own executor.
//!
//! [`Executor`] is the seam that fixes this: [`super::Scheduler`] spawns
//! through a `dyn Executor` it is handed at construction rather than a
//! hard-coded free function. [`TokioExecutor`] is the default
//! implementation and preserves the exact previous behavior (via
//! [`TokioExecutor::shared`], the same process-wide runtime that always
//! existed — this is a seam being introduced, not a behavior change for
//! existing callers), but a host can now construct its own `TokioExecutor`
//! with a different worker-count policy (see [`TokioExecutor::dedicated`]),
//! or provide an entirely different [`Executor`] implementation.
//!
//! # Time is part of the executor contract (P1.18)
//!
//! An earlier version of this seam spawned tasks through [`Executor`] but
//! still read delays directly from a hard-coded Tokio timer, so a component
//! that awaited a delay could never be tested deterministically no matter
//! which executor its `Scheduler` used. [`Executor::sleep`] closes that
//! gap: [`super::Scheduler::sleep`] (and, in turn,
//! `ComponentContext::sleep`/`EffectContext::sleep`) delegate to *that*
//! scheduler's own executor, not a global runtime. [`ManualExecutor`] is
//! the deterministic backend this unlocks — see its docs — and is the
//! recommended executor for any test that spawns tasks or awaits delays and
//! wants to assert on their outcome without racing a real clock or a real
//! thread pool.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
#[cfg(all(feature = "threads", not(miri)))]
use std::sync::OnceLock;
use std::task::{Context, Poll};
use std::time::Duration;

use super::queue::RunQueue;
use super::timer::{TimerKey, Timers};
use crate::lock::{Lock, call_out};

/// A boxed, type-erased unit-returning future — what [`Executor::spawn`]
/// accepts. Callers (see `Scheduler::spawn_with_settlement`) box their own
/// `Output = M` future together with the bookkeeping (pushing the result to
/// the completion queue, waking the host) into one `Output = ()` future
/// before handing it to an executor, so the executor abstraction itself
/// never needs to know about message types.
pub type BoxedTask = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A boxed, type-erased delay future — what [`Executor::sleep`] returns.
pub type BoxedSleep = Pin<Box<dyn Future<Output = ()> + Send>>;

/// An opaque handle to one spawned task, letting its owner request
/// cancellation and observe completion without knowing which [`Executor`]
/// implementation is running it.
pub trait ExecutorHandle: Send + Sync {
    /// Requests that the task stop running as soon as possible.
    fn abort(&self);
    /// Returns whether the task has finished running or been aborted.
    fn is_finished(&self) -> bool;
}

/// A pluggable async execution backend.
///
/// Implementations must run a spawned future to completion (or abortion)
/// without blocking the caller of [`Self::spawn`], and must be safe to share
/// across every component/window in one [`super::Scheduler`]. Time
/// (`Self::sleep`) is part of the contract deliberately: a backend that
/// controls both is one whose tests can control both, which is the whole
/// point of [`ManualExecutor`].
///
/// [`ExecutorHandle::abort`] is called while a component is taken down, and
/// also while a panic unwinds. A panic of its own is not contained there, and
/// can end the process.
pub trait Executor: Send + Sync + 'static {
    /// Runs `future` to completion (or abortion) without blocking the
    /// caller, returning a handle to observe/cancel it.
    ///
    /// Work given after the executor's end is over, never held in silence:
    /// once a [`super::HostExecutor`] is shut down, a spawn drops `future`
    /// at once, with no lock held, and its handle reads as finished; its
    /// time has stopped, so a delay stays pending and arms nothing (a delay
    /// ready at once would spin a loop on another executor). A
    /// [`TokioExecutor`] cannot end while
    /// an executor value exists (each holds its runtime); a task spawned
    /// from a drop during the runtime's own shutdown is dropped by Tokio,
    /// and its handle reads as finished. A [`ManualExecutor`] has no end.
    fn spawn(&self, future: BoxedTask) -> Box<dyn ExecutorHandle>;

    /// Returns a future that resolves after (at least) `duration` has
    /// elapsed according to this executor's own notion of time. A real
    /// backend measures wall-clock time; [`ManualExecutor`] measures a
    /// virtual clock that only moves when explicitly advanced.
    fn sleep(&self, duration: Duration) -> BoxedSleep;

    /// The current time by this executor's own clock: the same clock
    /// [`Self::sleep`] measures. The default is the process's monotonic
    /// clock ([`crate::SystemClock`]); [`ManualExecutor`] reports its
    /// virtual time, so timestamps and delays move together in a test.
    fn now(&self) -> Duration {
        crate::clock::process_epoch().elapsed()
    }

    /// Polls whatever this executor is ready to run, for an executor its
    /// host drives ([`super::HostExecutor`]): one bounded pass, each ready
    /// task once. It used to run to a fixed point; a caller that needs
    /// more asks [`Self::has_ready_work`] and calls again, as
    /// [`crate::ComponentTree::pump_tasks`] does within its budget. An
    /// executor with its own threads has nothing to do here; the default
    /// does nothing.
    ///
    /// The three go together (R12): an executor that overrides this also
    /// overrides [`Self::has_ready_work`] and [`Self::bind_wake`], and
    /// returns `true` from [`Self::driven_by_host`], which has no default
    /// so that no executor can leave it out by accident.
    fn run_ready(&self) {}

    /// Whether [`Self::run_ready`] has work waiting: a task ready, or a
    /// delay due. The default, for an executor with its own threads, is
    /// `false`.
    fn has_ready_work(&self) -> bool {
        false
    }

    /// Runs `work`, synchronous and possibly long, where it cannot hold up
    /// the async work this executor runs (L3-F23): a CPU-bound computation
    /// on an async worker stalls every timer and network task on it.
    /// [`TokioExecutor`] runs it on the runtime's blocking pool, a few pieces
    /// at a time. The default runs it as a task, which is all a
    /// single-threaded host can do.
    ///
    /// Work given to it must not wait for other work given to the same
    /// executor: the places are few (R7), and pieces that wait for each other
    /// can take all of them and wait forever.
    fn spawn_blocking(&self, work: Box<dyn FnOnce() + Send>) -> Box<dyn ExecutorHandle> {
        self.spawn(Box::pin(async move { work() }))
    }

    /// Gives an executor its host's wake, for an executor its host drives:
    /// [`super::Scheduler`] binds every executor it is built with to its own
    /// wake, so a ready task and a completed result reach the host the same
    /// way (H3). An executor with its own threads ignores it. Required, as
    /// [`Self::driven_by_host`] is: the two go together.
    fn bind_wake(&self, wake: Arc<dyn Fn() + Send + Sync>);

    /// Whether the host drives this executor ([`Self::run_ready`]), so it
    /// needs a host wake from the start: [`super::Scheduler::with_executor`]
    /// refuses one, and [`super::Scheduler::with_host`] takes the wake with
    /// it. Required, with no default (R12): an executor that forgot it
    /// would be built without a wake and its tasks would stall.
    fn driven_by_host(&self) -> bool;

    /// Told as a tree on this executor is dropped: once for each tree, on the
    /// tree's thread, after its components are gone and their tasks aborted,
    /// and also while a panic unwinds.
    ///
    /// The default does nothing. That is right for an executor that drops an
    /// aborted task by itself, as one with threads of its own does. One that
    /// drops it only when it is driven has to override this, and drop here
    /// every task that was aborted: nobody need drive it any more, and a task
    /// that holds its scheduler or a delay keeps the executor that keeps the
    /// task. Without that, both stay for as long as the process does.
    ///
    /// Drop them with no lock held: a task's drop is the application's code,
    /// which may spawn, wake and abort. Tasks that were not aborted belong to
    /// others where several trees share the executor. So [`ManualExecutor`]
    /// drops the aborted ones and runs on, and [`super::HostExecutor`], which
    /// is one tree's own, shuts down. Both drop them in the order they were
    /// started in.
    ///
    /// An executor that wraps another passes this call on: the default hides
    /// that it does not. A panic of it is contained: the rest of the tree goes
    /// too, and the panic goes on from there, or is written to the error log
    /// where another one unwinds already.
    fn tree_dropped(&self) {}
}

#[cfg(feature = "threads")]
struct TokioHandle {
    abort: tokio::task::AbortHandle,
}

#[cfg(feature = "threads")]
impl ExecutorHandle for TokioHandle {
    fn abort(&self) {
        self.abort.abort();
    }
    fn is_finished(&self) -> bool {
        self.abort.is_finished()
    }
}

/// Ends its runtime without waiting for it. A `Runtime` that is merely
/// dropped waits for its threads, and panics where a thread may not block:
/// in an async task, and so on its own workers. Whoever has the last clone
/// of a [`TokioExecutor`] cannot be expected to know that (U48).
#[cfg(feature = "threads")]
struct RuntimeOwner(Option<tokio::runtime::Runtime>);

#[cfg(feature = "threads")]
impl Drop for RuntimeOwner {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            // Miri fails a test whose threads are still there as it ends, so
            // it waits for them. It does not see what they would do after
            // this, nor a race of theirs with what comes next.
            #[cfg(miri)]
            if tokio::runtime::Handle::try_current().is_err() {
                return runtime.shutdown_timeout(Duration::from_secs(60));
            }
            runtime.shutdown_background();
        }
    }
}

/// The default [`Executor`], backed by a Tokio multi-thread runtime.
///
/// The last clone may be dropped on any thread, in async code too. That ends
/// the runtime without waiting: its tasks are dropped where they next wait,
/// synchronous work not yet started never starts, and work that has started
/// runs on by itself to its end, or the process's.
///
/// It exists with the `threads` feature (on by default); a build for a host
/// without threads — a browser, a WASI sandbox — turns the feature off and
/// uses [`super::HostExecutor`].
#[cfg(feature = "threads")]
#[derive(Clone)]
pub struct TokioExecutor {
    runtime: tokio::runtime::Handle,
    /// Held by every clone, and by nothing that runs on the runtime.
    _owner: Arc<RuntimeOwner>,
    /// Places for synchronous work running at once ([`Executor::spawn_blocking`]).
    computing: Arc<tokio::sync::Semaphore>,
}

/// How much synchronous work one [`TokioExecutor`] runs at once (M4).
///
/// Such work is CPU-bound and cannot be cancelled once started (a
/// `deferred` recomputed for every keystroke starts one each time). Tokio's
/// blocking pool would start up to 512 threads, so stale computations
/// would compete with each other and with the UI thread for the cores. One
/// per core but one leaves a core for the UI thread; work past that waits
/// in line, where cancelling it still removes it.
///
/// At least two (R7): with one place, a piece that waits for a second piece
/// it started (a channel the other fills) would hold the only place the
/// second needs, and every later piece would queue behind them for good.
/// Two cost a one- or two-core machine some time-slicing, and remove that
/// case; pieces that wait for each other beyond that are still a deadlock,
/// which [`Executor::spawn_blocking`] documents as the caller's to avoid.
#[cfg(feature = "threads")]
fn computing_places() -> usize {
    std::thread::available_parallelism().map_or(2, |cores| cores.get().saturating_sub(1).max(2))
}

#[cfg(feature = "threads")]
impl TokioExecutor {
    /// Builds a new, independently owned Tokio runtime with `worker_threads`
    /// workers. Use this when a host wants an executor whose lifetime and
    /// resource usage is scoped to one `Application` (or one test) rather
    /// than shared process-wide — see [`Self::shared`] for the default the
    /// rest of this crate uses when nothing else is specified.
    ///
    /// # Panics
    ///
    /// Panics if the underlying Tokio runtime fails to start (for example,
    /// if the process cannot spawn threads, or cannot have an I/O driver
    /// where the program uses Tokio's `net`), matching this crate's existing
    /// policy of treating executor startup failure as unrecoverable rather
    /// than something every `Scheduler::new()` call site should have to
    /// handle.
    #[must_use]
    #[allow(
        clippy::expect_used,
        reason = "documented in this method's own `# Panics` \n    /// section: a host that cannot start a thread pool has no working executor, and \n    /// returning a `Result` would push that unrecoverable case onto every call site"
    )]
    pub fn dedicated(worker_threads: usize) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(worker_threads.max(1))
            .thread_name("rustnative-async")
            // The timer, and I/O where the program has it: a task may use a
            // client over Tokio's sockets (`tokio/net`), which panics on a
            // runtime without the driver (U48).
            .enable_all()
            .build()
            .expect("failed to start a dedicated framework async runtime");
        Self {
            runtime: runtime.handle().clone(),
            _owner: Arc::new(RuntimeOwner(Some(runtime))),
            computing: Arc::new(tokio::sync::Semaphore::new(computing_places())),
        }
    }

    /// Returns the process-wide default executor: a two-worker-thread Tokio
    /// runtime, created lazily on first use and shared by every
    /// [`super::Scheduler`] that does not request its own via
    /// [`super::Scheduler::with_executor`]. This is the same runtime shape
    /// `rustnative-core` has always defaulted to; what changed is that it is
    /// now an opt-in default behind [`Executor`] rather than the only
    /// executor `Scheduler` could ever use.
    #[cfg(not(miri))]
    pub fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<TokioExecutor>> = OnceLock::new();
        Arc::clone(SHARED.get_or_init(|| Arc::new(Self::dedicated(2))))
    }

    /// The same under Miri, but that the last user ends it. Miri fails a
    /// test whose threads are still there as it ends, and the flag against
    /// that turns its search for leaks off too. What it costs: it is one
    /// runtime for the process only while somebody has it, and who comes
    /// after that gets a new one. Work that would go on is dropped with it.
    #[cfg(miri)]
    pub fn shared() -> Arc<Self> {
        static SHARED: Lock<std::sync::Weak<TokioExecutor>> = Lock::new(std::sync::Weak::new());
        let mut shared = SHARED.lock();
        shared.upgrade().unwrap_or_else(|| {
            let new = Arc::new(Self::dedicated(2));
            *shared = Arc::downgrade(&new);
            new
        })
    }
}

#[cfg(feature = "threads")]
impl Executor for TokioExecutor {
    fn spawn(&self, future: BoxedTask) -> Box<dyn ExecutorHandle> {
        let join_handle = self.runtime.spawn(future);
        Box::new(TokioHandle { abort: join_handle.abort_handle() })
    }

    fn sleep(&self, duration: Duration) -> BoxedSleep {
        // `tokio::time::sleep` reads the ambient runtime from a thread-local
        // at construction time, so it must be built while a runtime context
        // is entered. `Runtime::enter` just sets that thread-local for the
        // duration of the closure; it does not block or run anything, and
        // the guard is dropped immediately after — the future itself is
        // polled later, by whichever thread eventually drives it (normally
        // one of this same runtime's own workers, which already have the
        // context entered).
        let _guard = self.runtime.enter();
        Box::pin(tokio::time::sleep(duration))
    }

    fn spawn_blocking(&self, work: Box<dyn FnOnce() + Send>) -> Box<dyn ExecutorHandle> {
        // On the blocking pool, apart from the async workers, which stay
        // free for timers and I/O (L3-F23); at most `computing_places()` at
        // once (M4). The task waiting for a place is an ordinary async one,
        // so aborting it before the work starts removes the work; the place
        // goes into the work itself, so it is held until the work ends,
        // even when the handle is aborted meanwhile.
        // The runtime is reached through the task's own context, not
        // captured: a task holding the last clone of its executor would
        // keep the runtime alive for itself.
        let computing = Arc::clone(&self.computing);
        let join_handle = self.runtime.spawn(async move {
            let Ok(place) = computing.acquire_owned().await else { return };
            let running = tokio::task::spawn_blocking(move || {
                let _place = place;
                work();
            });
            // A failed join is a panic in `work`, which reports its own.
            drop(running.await);
        });
        Box::new(TokioHandle { abort: join_handle.abort_handle() })
    }

    fn driven_by_host(&self) -> bool {
        false
    }

    /// Its own threads run its tasks: there is no host to wake.
    fn bind_wake(&self, _wake: Arc<dyn Fn() + Send + Sync>) {}
}

// ---------------------------------------------------------------------
// ManualExecutor — deterministic, virtual-time backend for tests (P1.18)
// ---------------------------------------------------------------------

struct ClockState {
    now: Duration,
    timers: Timers,
}

struct ManualInner {
    queue: RunQueue<dyn Future<Output = ()> + Send>,
    clock: Lock<ClockState>,
}

impl Default for ManualInner {
    fn default() -> Self {
        Self {
            queue: RunQueue::new(None),
            clock: Lock::new(ClockState { now: Duration::ZERO, timers: Timers::default() }),
        }
    }
}

/// How many passes one [`ManualExecutor::run_until_stalled`] makes before
/// it concludes a task wakes itself forever.
const STALL_PASSES: usize = 1_000_000;

/// A deterministic, single-threaded, virtual-time [`Executor`] for tests.
///
/// Nothing runs implicitly: [`Self::spawn`]ed futures only make progress
/// when the test calls [`Self::run_until_stalled`], and [`Self::sleep`]
/// futures only resolve when the test calls [`Self::advance`] (which also
/// drives [`Self::run_until_stalled`] afterward) past their deadline. This
/// gives component/effect/task-scope tests exactly the two properties a
/// real thread pool and a real clock cannot: no flaky timing-dependent
/// sleeps in the test suite, and the ability to assert "nothing has
/// happened yet" as a real, checkable state rather than a race.
///
/// Finished and aborted tasks leave the internal registry as soon as a pass
/// sees them, so a long-running test that spawns many short-lived tasks
/// does not retain them forever — the same bounded-registry property
/// [`super::TaskScope`] itself provides for production use (P1.5). A delay
/// that is dropped disarms (L3-RP6).
///
/// It runs the same queue as [`super::LocalPool`] and
/// [`super::HostExecutor`], one bounded pass at a time, but a test drives
/// it to a fixed point: [`Self::run_until_stalled`] repeats passes until
/// one polls nothing, and panics if a task is still waking itself after a
/// million — a hang made a failure.
///
/// # Example
///
/// Testing time-dependent behavior without racing a real clock:
///
/// ```
/// use std::sync::Arc;
/// use std::sync::atomic::{AtomicBool, Ordering};
/// use std::time::Duration;
///
/// use rustnative_core::{Executor, ManualExecutor, Scheduler};
///
/// let executor = ManualExecutor::new();
/// let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
///
/// let fired = Arc::new(AtomicBool::new(false));
/// let flag = Arc::clone(&fired);
/// let delay = scheduler.sleep(Duration::from_secs(30));
/// executor.spawn(Box::pin(async move {
///     delay.await;
///     flag.store(true, Ordering::SeqCst);
/// }));
///
/// // Nothing runs until asked to.
/// executor.run_until_stalled();
/// assert!(!fired.load(Ordering::SeqCst), "the delay has not elapsed yet");
///
/// // Time only moves when the test moves it, so this is deterministic
/// // rather than a 30-second wait or a hopeful sleep.
/// executor.advance(Duration::from_secs(30));
/// executor.run_until_stalled();
/// assert!(fired.load(Ordering::SeqCst));
/// ```
#[derive(Clone, Default)]
pub struct ManualExecutor {
    inner: Arc<ManualInner>,
}

impl ManualExecutor {
    /// Creates an executor whose virtual clock starts at zero.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The executor's current virtual time, starting at zero and moving
    /// only when [`Self::advance`] is called.
    #[must_use]
    pub fn now(&self) -> Duration {
        self.inner.clock.lock().now
    }

    /// The number of tasks still tracked (not yet finished or aborted).
    /// Exposed so tests can assert a task scope leaves no residue behind,
    /// mirroring the guarantee `TaskScope` itself makes in production.
    #[must_use]
    pub fn pending_task_count(&self) -> usize {
        self.inner.queue.len()
    }

    /// How many delays are armed: one per delay awaited and not yet due or
    /// dropped (L3-RP6).
    #[must_use]
    pub fn armed_timer_count(&self) -> usize {
        self.inner.clock.lock().timers.len()
    }

    /// The earliest armed deadline on the virtual clock, or `None`: where a
    /// harness that settles between delays steps to next.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Duration> {
        self.inner.clock.lock().timers.next_deadline()
    }

    /// Polls every ready task to a fixed point: runs passes, each polling
    /// the tasks ready when it began once, until a pass polls nothing.
    /// Tasks spawned or woken during the call, from inside another task's
    /// poll included, are picked up by a later pass of the same call.
    ///
    /// # Panics
    ///
    /// When tasks are still ready after a million passes: a task that
    /// wakes itself forever would otherwise hang the test.
    pub fn run_until_stalled(&self) {
        let stalled = (0..STALL_PASSES).any(|_| !self.inner.queue.run_pass());
        assert!(stalled, "a task is still waking itself after {STALL_PASSES} passes");
    }

    /// Advances the virtual clock by `duration` as a real clock would pass
    /// it: steps to each due deadline in turn, in deadline order and, for
    /// equal deadlines, the order they were armed, wakes those delays and
    /// drives everything they wake via [`Self::run_until_stalled`] before
    /// the next step. A delay armed during the call whose deadline falls
    /// within it therefore fires in the same call, at its own time.
    ///
    /// # Panics
    ///
    /// When a million steps in a row leave the clock where it was: a task
    /// that arms a zero delay forever would otherwise hang the test. Steps
    /// that move the clock are not counted, so a ticker advanced by a day
    /// is finite however many ticks that is (L6).
    pub fn advance(&self, duration: Duration) {
        let target = self.inner.clock.lock().now.saturating_add(duration);
        let mut standing = 0;
        loop {
            let (due, moved) = {
                let mut clock = self.inner.clock.lock();
                match clock.timers.next_deadline() {
                    Some(deadline) if deadline <= target => {
                        let moved = deadline > clock.now;
                        clock.now = clock.now.max(deadline);
                        let now = clock.now;
                        (clock.timers.take_due(now), moved)
                    }
                    _ => {
                        clock.now = target;
                        (Vec::new(), true)
                    }
                }
            };
            if due.is_empty() {
                break;
            }
            standing = if moved { 0 } else { standing + 1 };
            assert!(standing < STALL_PASSES, "delays are still due after {STALL_PASSES} steps");
            // Wake and drain one delay at a time rather than waking all and
            // sweeping once: a pass's order is wake order, and draining after
            // each wake matches the order a real clock would deliver these
            // in, including for any follow-up a woken continuation spawns.
            for waker in due {
                call_out("a delay's waker");
                waker.wake();
                self.run_until_stalled();
            }
        }
        // Nothing was due; still drive anything that was already ready.
        self.run_until_stalled();
    }
}

/// A manual executor is the clock its virtual time is ([`crate::Clock`]).
impl crate::clock::Clock for ManualExecutor {
    fn now(&self) -> Duration {
        Self::now(self)
    }
}

impl Executor for ManualExecutor {
    fn spawn(&self, future: BoxedTask) -> Box<dyn ExecutorHandle> {
        self.inner.queue.spawn(future)
    }

    fn now(&self) -> Duration {
        ManualExecutor::now(self)
    }

    fn sleep(&self, duration: Duration) -> BoxedSleep {
        Box::pin(ManualSleep {
            inner: Arc::clone(&self.inner),
            duration,
            deadline: None,
            key: None,
        })
    }

    /// Driven by its test ([`ManualExecutor::run_until_stalled`]), not by a
    /// host's wake.
    fn driven_by_host(&self) -> bool {
        false
    }

    /// Its test drives it: there is no host to wake.
    fn bind_wake(&self, _wake: Arc<dyn Fn() + Send + Sync>) {}

    fn tree_dropped(&self) {
        self.inner.queue.drop_aborted();
    }
}

struct ManualSleep {
    inner: Arc<ManualInner>,
    duration: Duration,
    deadline: Option<Duration>,
    key: Option<TimerKey>,
}

impl Future for ManualSleep {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        // All fields are `Unpin`, so projecting to a plain `&mut Self` is
        // sound without pin-project.
        let this = self.get_mut();
        // Cloned, and the replaced waker dropped, with no lock held.
        let waker = cx.waker().clone();
        let mut clock = this.inner.clock.lock();
        let deadline =
            *this.deadline.get_or_insert_with(|| clock.now.saturating_add(this.duration));
        if clock.now >= deadline {
            let fired = this.key.take().and_then(|key| clock.timers.disarm(key));
            drop(clock);
            drop(fired);
            Poll::Ready(())
        } else {
            let (_, replaced) = clock.timers.arm(&mut this.key, deadline, waker);
            drop(clock);
            drop(replaced);
            Poll::Pending
        }
    }
}

impl Drop for ManualSleep {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let waker = self.inner.clock.lock().timers.disarm(key);
            drop(waker);
        }
    }
}

#[cfg(test)]
mod tests {
    /// Polls `condition` until it holds or a generous deadline passes,
    /// returning whether it held.
    ///
    /// Every "did the executor get there yet?" assertion in this module goes
    /// through this instead of sleeping a fixed interval and hoping. The
    /// deadline is long enough that only a real hang reaches it, and the
    /// poll interval is short enough that a passing test costs milliseconds.
    #[cfg(feature = "threads")]
    fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if condition() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        condition()
    }

    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

    #[cfg(feature = "threads")]
    #[test]
    fn dedicated_executor_is_independent_of_the_shared_one() {
        let dedicated = TokioExecutor::dedicated(1);
        let ran = Arc::new(AtomicBool::new(false));
        let ran_clone = Arc::clone(&ran);
        let handle = dedicated.spawn(Box::pin(async move {
            ran_clone.store(true, AtomicOrdering::SeqCst);
        }));
        assert!(
            wait_until(|| handle.is_finished()),
            "a task spawned on a dedicated executor must run there"
        );
        assert!(ran.load(AtomicOrdering::SeqCst));
    }

    // U48 re-review R2: whoever has the last clone, on whatever thread.
    #[cfg(feature = "threads")]
    #[tokio::test]
    async fn the_last_clone_of_an_executor_may_be_dropped_in_async_code() {
        // Here, in a task of another runtime, with work of both kinds left.
        let executor = TokioExecutor::dedicated(1);
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let _work = executor.spawn_blocking(Box::new(move || {
            blocked.recv().ok();
        }));
        let task = executor.spawn(Box::pin(std::future::pending()));
        drop(executor);
        assert!(wait_until(|| task.is_finished()), "its tasks are dropped");
        drop(release);

        // On the runtime's own worker.
        let executor = TokioExecutor::dedicated(1);
        let last = executor.clone();
        let (go, gone) = tokio::sync::oneshot::channel();
        let (say, dropped) = std::sync::mpsc::channel();
        let _task = executor.spawn(Box::pin(async move {
            gone.await.ok();
            drop(last);
            say.send(()).ok();
        }));
        drop(executor);
        go.send(()).ok();
        let dropped = dropped.recv_timeout(Duration::from_secs(10));
        assert_eq!(dropped, Ok(()), "the worker went on after the drop");
    }

    #[cfg(feature = "threads")]
    #[test]
    fn abort_prevents_further_progress_of_a_pending_task() {
        let executor = TokioExecutor::dedicated(1);
        let handle = executor.spawn(Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }));
        handle.abort();
        // Polled to a deadline rather than asserted after a fixed sleep.
        // Abort is asynchronous — it unparks the worker, which then drops
        // the future — so a fixed wait is a bet on scheduler latency, and
        // that bet loses on a loaded machine (this test failed exactly that
        // way once a task-retention stress test started running alongside
        // it). A deadline is both faster in the common case and not a race.
        assert!(
            wait_until(|| handle.is_finished()),
            "an aborted task must stop making progress rather than running its 60s sleep"
        );
    }

    #[test]
    fn manual_executor_does_not_run_a_spawned_task_until_polled() {
        let executor = ManualExecutor::new();
        let ran = Arc::new(AtomicBool::new(false));
        let ran_clone = Arc::clone(&ran);
        let handle = executor.spawn(Box::pin(async move {
            ran_clone.store(true, AtomicOrdering::SeqCst);
        }));
        assert!(!ran.load(AtomicOrdering::SeqCst), "nothing should run before run_until_stalled");
        executor.run_until_stalled();
        assert!(ran.load(AtomicOrdering::SeqCst));
        assert!(handle.is_finished());
    }

    #[test]
    fn manual_executor_sleep_only_resolves_after_advancing_past_its_deadline() {
        let executor = ManualExecutor::new();
        let woke = Arc::new(AtomicBool::new(false));
        let woke_clone = Arc::clone(&woke);
        let sleep_duration = Duration::from_millis(100);
        let spawn_executor = executor.clone();
        executor.spawn(Box::pin(async move {
            Executor::sleep(&spawn_executor, sleep_duration).await;
            woke_clone.store(true, AtomicOrdering::SeqCst);
        }));
        executor.run_until_stalled();
        assert!(!woke.load(AtomicOrdering::SeqCst), "sleep must not resolve before its deadline");

        executor.advance(Duration::from_millis(50));
        assert!(!woke.load(AtomicOrdering::SeqCst), "sleep must not resolve early");

        executor.advance(Duration::from_millis(50));
        assert!(
            woke.load(AtomicOrdering::SeqCst),
            "sleep must resolve once virtual time reaches it"
        );
    }

    #[test]
    fn manual_executor_prunes_finished_tasks() {
        let executor = ManualExecutor::new();
        for _ in 0..8 {
            executor.spawn(Box::pin(async {}));
        }
        executor.run_until_stalled();
        assert_eq!(executor.pending_task_count(), 0, "finished tasks must not be retained");
    }

    #[test]
    fn manual_executor_advance_wakes_multiple_sleepers_in_deadline_order() {
        let executor = ManualExecutor::new();
        let order = Arc::new(Lock::new(Vec::<u32>::new()));
        for (id, millis) in [(1u32, 30u64), (2, 10), (3, 20)] {
            let spawn_executor = executor.clone();
            let order = Arc::clone(&order);
            executor.spawn(Box::pin(async move {
                Executor::sleep(&spawn_executor, Duration::from_millis(millis)).await;
                order.lock().push(id);
            }));
        }
        executor.run_until_stalled();
        executor.advance(Duration::from_millis(30));
        assert_eq!(
            *order.lock(),
            vec![2, 3, 1],
            "sleepers must resolve in deadline order regardless of spawn order"
        );
    }

    // U38: a delay armed while `advance` ran was measured from the end of
    // the advance, so one that fell within it never fired.
    #[test]
    fn a_delay_armed_during_an_advance_fires_within_it() {
        let executor = ManualExecutor::new();
        let fired = Arc::new(Lock::new(Vec::<Duration>::new()));
        let clock = executor.clone();
        let record = Arc::clone(&fired);
        executor.spawn(Box::pin(async move {
            Executor::sleep(&clock, Duration::from_secs(5)).await;
            record.lock().push(clock.now());
            Executor::sleep(&clock, Duration::from_secs(2)).await;
            record.lock().push(clock.now());
            Executor::sleep(&clock, Duration::ZERO).await;
            record.lock().push(clock.now());
        }));
        executor.run_until_stalled();
        executor.advance(Duration::from_secs(10));
        assert_eq!(
            *fired.lock(),
            [5, 7, 7].map(Duration::from_secs),
            "each delay fires at its own time inside the advance"
        );
        assert_eq!(executor.now(), Duration::from_secs(10));
    }

    // L6 (U35 review): a million steps was a ceiling on finite work too (a
    // 16 ms ticker advanced by a day takes 5.4 million). A 1 ms ticker past
    // a million ticks shows it at the least cost.
    #[test]
    #[cfg_attr(miri, ignore = "a million steps are what it is about")]
    fn a_ticker_past_a_million_steps_is_finite() {
        let executor = ManualExecutor::new();
        let ticks = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let count = Arc::clone(&ticks);
        let clock = executor.clone();
        executor.spawn(Box::pin(async move {
            loop {
                Executor::sleep(&clock, Duration::from_millis(1)).await;
                count.fetch_add(1, AtomicOrdering::Relaxed);
            }
        }));
        executor.run_until_stalled();
        executor.advance(Duration::from_secs(1_050));
        assert_eq!(ticks.load(AtomicOrdering::Relaxed), 1_050_000);
    }

    // M4: blocking work runs at most `computing_places()` at a time, the
    // rest waiting for a place, and every piece still runs.
    #[cfg(feature = "threads")]
    #[test]
    fn blocking_work_is_bounded_to_the_computing_places() {
        let executor = TokioExecutor::dedicated(2);
        let places = computing_places();
        let running = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let most = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let handles: Vec<_> = (0..places * 3 + 2)
            .map(|_| {
                let (running, most) = (Arc::clone(&running), Arc::clone(&most));
                executor.spawn_blocking(Box::new(move || {
                    let now = running.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                    most.fetch_max(now, AtomicOrdering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    running.fetch_sub(1, AtomicOrdering::SeqCst);
                }))
            })
            .collect();
        assert!(wait_until(|| handles.iter().all(|handle| handle.is_finished())), "all ran");
        let most = most.load(AtomicOrdering::SeqCst);
        assert!(most <= places, "{most} pieces of blocking work ran at once, places: {places}");
    }

    // R7: a piece of blocking work that waits for a second piece it started
    // finishes on any machine: there are always at least two places.
    #[cfg(feature = "threads")]
    #[test]
    fn blocking_work_waiting_for_one_more_piece_finishes() {
        let executor = Arc::new(TokioExecutor::dedicated(2));
        let inner = Arc::clone(&executor);
        let answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = Arc::clone(&answered);
        let first = executor.spawn_blocking(Box::new(move || {
            let (sent, received) = std::sync::mpsc::channel();
            let _second = inner.spawn_blocking(Box::new(move || {
                let _delivered = sent.send(());
            }));
            // Bounded, so a deadlock ends as a failure rather than a hang.
            let got = received.recv_timeout(Duration::from_secs(20)).is_ok();
            seen.store(got, AtomicOrdering::SeqCst);
        }));
        assert!(wait_until(|| first.is_finished()), "the first piece finished");
        assert!(answered.load(AtomicOrdering::SeqCst), "the second piece got a place");
    }

    proptest::proptest! {
        // Task 3.5, indicator L3.4.4, through the executor (M9): tasks that
        // sleep random delays on the virtual clock, advanced in random
        // steps, wake in deadline order — equal deadlines in the order they
        // were armed — each exactly once and at its own time.
        #[test]
        fn manual_delays_fire_in_order_at_their_time(
            delays in proptest::collection::vec(0_u64..50, 0..30),
            steps in proptest::collection::vec(0_u64..30, 1..8),
        ) {
            let executor = ManualExecutor::new();
            let fired = Arc::new(std::sync::Mutex::new(Vec::new()));
            for (index, delay) in delays.iter().copied().enumerate() {
                let clock = executor.clone();
                let fired = Arc::clone(&fired);
                executor.spawn(Box::pin(async move {
                    Executor::sleep(&clock, Duration::from_millis(delay)).await;
                    let now = Executor::now(&clock);
                    fired.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((index, now));
                }));
            }
            executor.run_until_stalled();
            for step in steps {
                executor.advance(Duration::from_millis(step));
            }
            executor.advance(Duration::from_millis(50));
            let fired = fired.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            let mut expected: Vec<usize> = (0..delays.len()).collect();
            expected.sort_by_key(|index| delays[*index]);
            let order: Vec<usize> = fired.iter().map(|(index, _)| *index).collect();
            proptest::prop_assert_eq!(order, expected, "deadline order, then armed order, once each");
            for (index, now) in fired {
                proptest::prop_assert_eq!(now, Duration::from_millis(delays[index]), "at its own time");
            }
        }
    }

    // L3-RP6 (`ManualExecutor` had the same shape) and L3-F28 (a new entry
    // per pending poll).
    #[test]
    fn manual_delays_keep_one_entry_and_disarm_when_dropped() {
        let executor = ManualExecutor::new();
        let mut handles = Vec::new();
        let delays = if cfg!(miri) { 50 } else { 1_000 };
        for _ in 0..delays {
            let mut delay = Executor::sleep(&executor, Duration::from_secs(60));
            let mut polls = 0;
            handles.push(executor.spawn(Box::pin(std::future::poll_fn(move |cx| {
                polls += 1;
                if polls < 3 {
                    cx.waker().wake_by_ref();
                }
                delay.as_mut().poll(cx)
            }))));
        }
        executor.run_until_stalled();
        assert_eq!(executor.armed_timer_count(), delays, "polled three times, armed once");
        for handle in &handles {
            handle.abort();
        }
        executor.run_until_stalled();
        assert_eq!(executor.armed_timer_count(), 0);
        assert_eq!(executor.pending_task_count(), 0);
    }

    #[test]
    #[cfg_attr(miri, ignore = "a million passes are what it is about")]
    fn manual_executor_reports_a_task_that_wakes_itself_forever() {
        let executor = ManualExecutor::new();
        executor.spawn(Box::pin(std::future::poll_fn(|cx| {
            cx.waker().wake_by_ref();
            Poll::<()>::Pending
        })));
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| executor.run_until_stalled()));
        assert!(outcome.is_err());
    }
}
