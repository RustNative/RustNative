//! An executor for hosts that own their loop and have no thread pool: a
//! browser page running a WebAssembly subtree, a sandboxed request on an
//! edge runtime, a server rendering one request on one thread.
//!
//! [`super::TokioExecutor`] needs threads to run on, which is exactly what
//! those hosts do not have (or must not reach for — a per-request host that
//! lazily creates a process-wide runtime pays for it on every cold start).
//! [`HostExecutor`] runs nothing by itself: the host drives it, through
//! [`crate::ComponentTree::pump_tasks`] (which calls
//! [`super::Executor::run_ready`]) whenever it is woken, and it measures
//! time only through the [`Clock`] the host gives it — so a target whose
//! standard library has no clock (`wasm32-unknown-unknown`) never reaches
//! one.
//!
//! A task's waker and a delay that needs a timer both wake the host through
//! the [`super::Scheduler`] it is built into ([`super::Scheduler::with_host`]
//! takes the host's [`super::HostWake`], so a host-driven scheduler cannot
//! exist without one): a browser host answers a wake with a task and a
//! delay with `setTimeout` for [`HostExecutor::next_deadline`]; a server
//! host blocks its request thread until either happens.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use super::executor::{BoxedSleep, BoxedTask, Executor, ExecutorHandle};
use super::queue::RunQueue;
use super::timer::{TimerKey, Timers};
use crate::clock::Clock;
use crate::lock::{Lock, call_out};

struct Inner {
    clock: Arc<dyn Clock>,
    queue: RunQueue<dyn Future<Output = ()> + Send>,
    timers: Lock<Timers>,
}

/// A single-threaded executor driven by its host, for hosts with no thread
/// pool (a browser's WebAssembly subtree, a sandboxed request): it runs
/// nothing by itself — [`crate::ComponentTree::pump_tasks`] polls it through
/// [`Executor::run_ready`] — and measures time only through the [`Clock`] it
/// is given, so a target with no system clock never reaches one. It wakes
/// its host through the scheduler it is built into
/// ([`super::Scheduler::with_host`]): soon for a ready task, at
/// [`Self::next_deadline`] for a delay.
///
/// Each [`Executor::run_ready`] is one bounded pass: the delays due fire,
/// and each task ready when the pass began is polled once. A task woken
/// during the pass waits for the next one, which its wake has already asked
/// the host for, so a task that keeps waking itself cannot keep the host
/// from its own loop (L3-F22).
///
/// # Example
///
/// ```
/// use std::sync::Arc;
/// use std::sync::atomic::{AtomicBool, Ordering};
/// use std::time::Duration;
///
/// use rustnative_core::{Executor, HostExecutor, ManualClock};
///
/// let clock = ManualClock::new();
/// let executor = HostExecutor::new(Arc::new(clock.clone()));
/// let done = Arc::new(AtomicBool::new(false));
/// let flag = Arc::clone(&done);
/// let delay = executor.sleep(Duration::from_millis(40));
/// executor.spawn(Box::pin(async move {
///     delay.await;
///     flag.store(true, Ordering::SeqCst);
/// }));
///
/// executor.run_ready();
/// assert_eq!(executor.next_deadline(), Some(Duration::from_millis(40)));
/// clock.advance(Duration::from_millis(40));
/// executor.run_ready();
/// assert!(done.load(Ordering::SeqCst));
/// ```
#[derive(Clone)]
pub struct HostExecutor {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for HostExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostExecutor").field("pending", &self.pending_task_count()).finish()
    }
}

impl HostExecutor {
    /// An executor measuring time with `clock`.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            inner: Arc::new(Inner { clock, queue: RunQueue::new(None), timers: Lock::default() }),
        }
    }

    /// The earliest time, by this executor's clock, at which an armed delay
    /// is due — what a host sets its timer for — or `None` if no delay is
    /// armed. A delay that was dropped is not armed.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Duration> {
        self.inner.timers.lock().next_deadline()
    }

    /// How many delays are armed: one per delay awaited and not yet due or
    /// dropped (L3-RP6).
    #[must_use]
    pub fn armed_timer_count(&self) -> usize {
        self.inner.timers.lock().len()
    }

    /// Drops every task and armed delay: the host is done with them (a
    /// request has been answered, a page closed). A task's future is
    /// dropped here even when it holds this executor (a delay it awaits
    /// does), which would otherwise keep it alive forever.
    ///
    /// Closed for good: a task spawned afterwards is dropped at once and its
    /// handle reads as finished (see [`Executor::spawn`]). Its time has
    /// stopped: a delay, armed before or polled after, stays pending until
    /// its deadline passes on the clock, and nothing is armed. A tree using
    /// this executor must not be pumped after its shutdown.
    ///
    /// The tasks are dropped in the order they were started in. One whose drop
    /// spawns a task with the same drop again recurses here, as that one is
    /// dropped at once, and without an end it overflows the stack.
    pub fn shutdown(&self) {
        // Closed for good: a task spawned later, from a dropped task or
        // another thread, is dropped at once and its handle reads finished;
        // a delay polled later stays pending and arms nothing. Ready at once
        // would spin a loop of delays on another executor.
        self.inner.queue.close();
        // Emptied, not replaced: a delay that outlives this keeps its key,
        // and key allocation goes on past it (L4).
        let armed = self.inner.timers.lock().close();
        drop(armed);
    }

    /// Tasks spawned and not yet finished or aborted.
    #[must_use]
    pub fn pending_task_count(&self) -> usize {
        self.inner.queue.len()
    }

    /// Whether a task is ready to be polled, or a delay is due, now.
    #[must_use]
    pub fn has_ready_work(&self) -> bool {
        let now = self.inner.clock.now();
        self.inner.queue.has_ready_work()
            || self.inner.timers.lock().next_deadline().is_some_and(|deadline| deadline <= now)
    }
}

impl Executor for HostExecutor {
    fn spawn(&self, future: BoxedTask) -> Box<dyn ExecutorHandle> {
        self.inner.queue.spawn(future)
    }

    fn sleep(&self, duration: Duration) -> BoxedSleep {
        Box::pin(HostSleep { executor: self.clone(), duration, deadline: None, key: None })
    }

    fn now(&self) -> Duration {
        self.inner.clock.now()
    }

    fn run_ready(&self) {
        let now = self.inner.clock.now();
        let due = self.inner.timers.lock().take_due(now);
        for waker in due {
            call_out("a delay's waker");
            waker.wake();
        }
        // One pass (L3-F22): a delay armed already due (a zero delay) is
        // ready at its first poll, and anything woken now is the next
        // pass's, which its wake has asked the host for.
        self.inner.queue.run_pass();
    }

    fn has_ready_work(&self) -> bool {
        Self::has_ready_work(self)
    }

    fn bind_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.inner.queue.set_wake(wake);
    }

    fn driven_by_host(&self) -> bool {
        true
    }

    fn tree_dropped(&self) {
        self.shutdown();
    }
}

struct HostSleep {
    executor: HostExecutor,
    duration: Duration,
    deadline: Option<Duration>,
    key: Option<TimerKey>,
}

impl Future for HostSleep {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        // Every field is `Unpin`.
        let this = self.get_mut();
        let now = this.executor.inner.clock.now();
        let duration = this.duration;
        let deadline = *this.deadline.get_or_insert_with(|| now.saturating_add(duration));
        if now >= deadline {
            this.disarm();
            return Poll::Ready(());
        }
        // Cloned, and the replaced waker dropped, with no lock held.
        let waker = cx.waker().clone();
        let mut timers = this.executor.inner.timers.lock();
        if timers.is_closed() {
            // Shut down: time has stopped. Pending, with nothing stored, so
            // a loop of delays on another executor cannot spin.
            drop(timers);
            this.key = None;
            return Poll::Pending;
        }
        let (armed, replaced) = timers.arm(&mut this.key, deadline, waker);
        drop(timers);
        drop(replaced);
        if armed {
            // The host sets its timer for the new deadline.
            this.executor.inner.queue.wake_host();
        }
        Poll::Pending
    }
}

impl HostSleep {
    fn disarm(&mut self) {
        if let Some(key) = self.key.take() {
            let waker = self.executor.inner.timers.lock().disarm(key);
            drop(waker);
        }
    }
}

impl Drop for HostSleep {
    fn drop(&mut self) {
        self.disarm();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// After a shutdown a spawn is dropped at once and reads as finished.
    #[test]
    fn a_task_spawned_after_a_shutdown_is_dropped_at_once() {
        struct Flag(Arc<AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let executor = HostExecutor::new(Arc::new(ManualClock::new()));
        executor.shutdown();
        let dropped = Arc::new(AtomicBool::new(false));
        let held = Flag(Arc::clone(&dropped));
        let handle = executor.spawn(Box::pin(async move {
            let _held = held;
            std::future::pending::<()>().await;
        }));
        assert!(dropped.load(Ordering::SeqCst), "the late task was dropped");
        assert!(handle.is_finished());
        assert_eq!(executor.pending_task_count(), 0);
    }

    /// A delay polled after a shutdown stays pending (time has stopped) and
    /// arms nothing: ready at once would spin a loop of delays.
    #[test]
    fn a_delay_polled_after_a_shutdown_stays_pending_and_arms_nothing() {
        let executor = HostExecutor::new(Arc::new(ManualClock::new()));
        let mut delay = executor.sleep(Duration::from_secs(3600));
        executor.shutdown();
        let polled = delay.as_mut().poll(&mut Context::from_waker(std::task::Waker::noop()));
        assert!(polled.is_pending(), "the delay stays pending");
        assert_eq!(executor.armed_timer_count(), 0, "and armed nothing");
    }

    #[test]
    fn nothing_runs_until_the_host_asks() {
        let executor = HostExecutor::new(Arc::new(ManualClock::new()));
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&runs);
        executor.spawn(Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        executor.run_ready();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(executor.pending_task_count(), 0);
    }

    #[test]
    fn spawning_and_arming_a_delay_wake_the_host() {
        let executor = HostExecutor::new(Arc::new(ManualClock::new()));
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        executor.bind_wake(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let delay = executor.sleep(Duration::from_secs(1));
        executor.spawn(Box::pin(delay));
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "the spawn");
        executor.run_ready();
        assert_eq!(wakes.load(Ordering::SeqCst), 2, "the armed delay");
        executor.run_ready();
        assert_eq!(wakes.load(Ordering::SeqCst), 2, "a re-poll of an armed delay does not");
        assert_eq!(executor.next_deadline(), Some(Duration::from_secs(1)));
        // The task waits for a delay, which holds the executor that holds it.
        executor.shutdown();
    }

    #[test]
    fn shutdown_drops_a_task_that_holds_the_executor() {
        struct Flag(Arc<AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let executor = HostExecutor::new(Arc::new(ManualClock::new()));
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = Flag(Arc::clone(&dropped));
        let delay = executor.sleep(Duration::from_secs(3600));
        executor.spawn(Box::pin(async move {
            delay.await;
            drop(flag);
        }));
        executor.run_ready();
        assert!(!dropped.load(Ordering::SeqCst));
        executor.shutdown();
        assert!(dropped.load(Ordering::SeqCst));
        assert_eq!(executor.pending_task_count(), 0);
        assert_eq!(executor.next_deadline(), None);
    }

    #[test]
    fn an_aborted_task_never_runs() {
        let executor = HostExecutor::new(Arc::new(ManualClock::new()));
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        let handle = executor.spawn(Box::pin(async move { flag.store(true, Ordering::SeqCst) }));
        handle.abort();
        executor.run_ready();
        assert!(!ran.load(Ordering::SeqCst));
        assert!(handle.is_finished());
    }

    // L4 (U35 review): `shutdown` restarted key allocation, so a delay
    // armed after it could get the key of one that outlived it, and
    // dropping the old delay disarmed the new one. A shut-down executor
    // now arms nothing, so both delays stay pending with nothing stored,
    // and dropping the old one disturbs nothing.
    #[test]
    fn a_delay_that_outlives_a_shutdown_does_not_disarm_a_new_one() {
        let clock = ManualClock::new();
        let executor = HostExecutor::new(Arc::new(clock.clone()));
        let mut old = executor.sleep(Duration::from_secs(10));
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(old.as_mut().poll(&mut cx).is_pending());
        executor.shutdown();
        let mut new = executor.sleep(Duration::from_secs(10));
        assert!(new.as_mut().poll(&mut cx).is_pending());
        assert_eq!(executor.armed_timer_count(), 0, "a closed executor arms nothing");
        drop(old);
        assert!(new.as_mut().poll(&mut cx).is_pending(), "the new delay is still pending");
        clock.advance(Duration::from_secs(10));
        assert!(new.as_mut().poll(&mut cx).is_ready());
    }

    // L3-RP6, indicator L3.4.14.
    #[test]
    fn dropped_delays_disarm() {
        let clock = ManualClock::new();
        let executor = HostExecutor::new(Arc::new(clock.clone()));
        let mut handles = Vec::new();
        let delays = if cfg!(miri) { 50 } else { 100_000 };
        for _ in 0..delays {
            let mut delay = executor.sleep(Duration::from_secs(3600));
            let mut polls = 0;
            handles.push(executor.spawn(Box::pin(std::future::poll_fn(move |cx| {
                polls += 1;
                if polls < 2 {
                    cx.waker().wake_by_ref();
                }
                delay.as_mut().poll(cx)
            }))));
        }
        executor.run_ready();
        executor.run_ready();
        assert_eq!(executor.armed_timer_count(), delays, "one entry per delay, polled twice");
        for handle in &handles {
            handle.abort();
        }
        executor.run_ready();
        assert_eq!(executor.pending_task_count(), 0);
        assert_eq!(executor.armed_timer_count(), 0);
        assert_eq!(executor.next_deadline(), None);
    }

    // L3-F22, L3-RP2, indicators L3.4.6 and L3.4.13.
    #[test]
    fn a_task_that_wakes_itself_forever_leaves_room_for_a_timer_and_the_host() {
        let clock = ManualClock::new();
        let executor = HostExecutor::new(Arc::new(clock.clone()));
        let spins = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&spins);
        executor.spawn(Box::pin(std::future::poll_fn(move |cx| {
            counter.fetch_add(1, Ordering::SeqCst);
            cx.waker().wake_by_ref();
            Poll::<()>::Pending
        })));
        let fired = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fired);
        let delay = executor.sleep(Duration::from_millis(10));
        executor.spawn(Box::pin(async move {
            delay.await;
            flag.store(true, Ordering::SeqCst);
        }));
        executor.run_ready();
        assert_eq!(spins.load(Ordering::SeqCst), 1, "one poll per pass");
        clock.advance(Duration::from_millis(10));
        executor.run_ready();
        assert!(fired.load(Ordering::SeqCst), "the timer fired beside it");
        assert_eq!(spins.load(Ordering::SeqCst), 2);
        assert!(executor.has_ready_work(), "it is still asking for passes");
    }
}
