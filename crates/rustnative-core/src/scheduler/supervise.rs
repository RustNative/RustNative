//! Supervision, streams, and message-less background work (`PLAN.md`
//! Milestone 47: `C09-2`, `C12`, `C17`).
//!
//! # Supervision (`C17`)
//!
//! A [`SupervisionPolicy`] says what happens when supervised work fails by
//! panicking: [isolate](SupervisionPolicy::Isolate) it, [restart it with
//! backoff](SupervisionPolicy::RestartWithBackoff), or
//! [escalate](SupervisionPolicy::Escalate) to whoever supervises the
//! supervisor. The same policies apply to a subtree
//! ([`ComponentContext::boundary`](crate::ComponentContext::boundary)) and to
//! a task ([`TaskScope::spawn_supervised`]). A failure never cancels a
//! sibling: tasks in one scope, and components under one parent, fail
//! alone.
//!
//! # Streams (`C12`)
//!
//! [`TaskScope::collect`] delivers every item of a stream to the component
//! as a message, for as long as the component is mounted.
//!
//! - **Hot or cold** is the stream's own nature, not the framework's. The
//!   framework's streams are hot: a `tokio` channel receiver, a store's
//!   changes, an operation's progress. None replays what was sent before
//!   collection began.
//! - **Backpressure:** at most [`COLLECT_WINDOW`] items of one collection
//!   wait undelivered; then the stream is not pulled until the UI thread
//!   has taken some (L3-F24). A hot producer that sends through a bounded
//!   channel is then backpressured by it; one that sends through an
//!   unbounded channel buffers there, which is the producer's choice, not
//!   the framework's.
//! - **Lifetime:** collection is a task of the component's scope, so it
//!   ends when the component unmounts, and pauses while the component is
//!   hidden ([`crate::scheduler::suspend`]): a hot stream's producer is
//!   then backpressured by its channel, not drained into a hidden screen.
//!
//! # Prepare, then apply (`C09-2`)
//!
//! [`TaskScope::prepare`] runs a computation off the UI thread and delivers
//! its result, moved, as one message: the component applies it in one
//! update, so the UI never shows a half-applied state and never copies the
//! prepared value. The computation runs where synchronous work belongs
//! ([`crate::Executor::spawn_blocking`]), not on an async worker, where it
//! would stall every timer and request sharing that worker (L3-F23).

use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use super::{
    AtomicBool, ExecutorHandle, LocalExecutor, Scheduler, TaskHandle, TaskId, TaskScope,
    settling_once,
};
use crate::lock::{Lock, call_out};
use crate::panic::{Caught, Kept, WorkDropped, resume, spend};

/// How many items of one [`TaskScope::collect`] may wait undelivered before
/// the stream is no longer pulled (L3-F24).
pub const COLLECT_WINDOW: usize = 64;

/// A collection's window: how many more items may wait undelivered, and the
/// collection waiting for one to be delivered.
pub(crate) struct Credit {
    state: Lock<(usize, Option<Waker>)>,
}

impl Credit {
    pub(super) fn new(window: usize) -> Self {
        Self { state: Lock::new((window, None)) }
    }
}

/// One undelivered item's place in its collection's window, given back when
/// the item is delivered or dropped.
pub(crate) struct CreditToken(Arc<Credit>);

impl Drop for CreditToken {
    fn drop(&mut self) {
        let waiting = {
            let mut state = self.0.state.lock();
            state.0 += 1;
            state.1.take()
        };
        if let Some(waiting) = waiting {
            call_out("a collection's waker");
            waiting.wake();
        }
    }
}

/// Waits for a place in the window.
pub(super) struct Acquire<'a>(pub(super) &'a Arc<Credit>);

impl Future for Acquire<'_> {
    type Output = CreditToken;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<CreditToken> {
        // Cloned, and the replaced waker dropped, with no lock held.
        let waker = cx.waker().clone();
        let mut state = self.0.state.lock();
        if state.0 > 0 {
            state.0 -= 1;
            drop(state);
            return Poll::Ready(CreditToken(Arc::clone(self.0)));
        }
        let replaced = state.1.replace(waker);
        drop(state);
        drop(replaced);
        Poll::Pending
    }
}

/// What happens when supervised work fails; see the [module
/// documentation](crate::scheduler::supervise).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum SupervisionPolicy {
    /// Contain the failure and stop. A boundary shows its fallback until it
    /// is retried by hand; a task reports its failure as its result.
    #[default]
    Isolate,
    /// Contain the failure and start again after a delay that doubles from
    /// `initial` up to `max`, at most `attempts` times; then behave as
    /// [`Self::Isolate`]. Work that ran for longer than
    /// [`Self::steady_after`] before it failed has all its attempts again.
    RestartWithBackoff {
        /// The first delay.
        initial: Duration,
        /// The longest delay.
        max: Duration,
        /// How many restarts are allowed.
        attempts: u32,
    },
    /// Do not contain the failure: pass it to the enclosing supervisor (the
    /// nearest enclosing boundary; for a task, the executor).
    Escalate,
}

impl SupervisionPolicy {
    /// The delay before restart `attempt` (counting from 1), or `None` when
    /// this policy does not restart then.
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use rustnative_core::SupervisionPolicy;
    ///
    /// let policy = SupervisionPolicy::RestartWithBackoff {
    ///     initial: Duration::from_millis(10),
    ///     max: Duration::from_millis(40),
    ///     attempts: 3,
    /// };
    /// assert_eq!(policy.restart_delay(1), Some(Duration::from_millis(10)));
    /// assert_eq!(policy.restart_delay(2), Some(Duration::from_millis(20)));
    /// assert_eq!(policy.restart_delay(3), Some(Duration::from_millis(40)));
    /// assert_eq!(policy.restart_delay(4), None);
    /// ```
    #[must_use]
    pub fn restart_delay(self, attempt: u32) -> Option<Duration> {
        match self {
            Self::RestartWithBackoff { initial, max, attempts } if attempt <= attempts => {
                let factor = 1_u32.checked_shl(attempt.saturating_sub(1)).unwrap_or(u32::MAX);
                Some(initial.saturating_mul(factor).min(max))
            }
            _ => None,
        }
    }

    /// How long restarted work has to run for its earlier failures to be
    /// forgotten: longer than the longest delay, and than a minute, so that
    /// work which only takes a while to fail is given up all the same.
    /// [`Duration::MAX`] for a policy that does not restart.
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use rustnative_core::SupervisionPolicy;
    ///
    /// let policy = |max| SupervisionPolicy::RestartWithBackoff {
    ///     initial: Duration::from_millis(10),
    ///     max,
    ///     attempts: 3,
    /// };
    /// assert_eq!(policy(Duration::from_secs(5)).steady_after(), Duration::from_secs(60));
    /// assert_eq!(policy(Duration::from_secs(300)).steady_after(), Duration::from_secs(300));
    /// ```
    #[must_use]
    pub fn steady_after(self) -> Duration {
        match self {
            Self::RestartWithBackoff { max, .. } => max.max(Duration::from_secs(60)),
            Self::Isolate | Self::Escalate => Duration::MAX,
        }
    }
}

/// Supervised work that failed and was not restarted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFailure {
    /// The panic's message.
    pub message: String,
    /// How many times the work ran.
    pub attempts: u32,
}

/// The message a [`TaskScope::spawn_supervised`] task delivers.
pub type Supervised<M> = Result<M, TaskFailure>;

/// The text of a panic payload ([`crate::panic::panic_message`], kept here
/// too, where it was first named).
pub use crate::panic::panic_message;

/// A future that turns a panic while polling into an `Err`. `contained`:
/// the panic is handled where it is caught (a supervised restart);
/// otherwise it is delivered on, and its fate — and its crash report — is
/// decided where it arrives ([`crate::panic::catch_deferred`]).
///
/// The future is dropped with its last poll, as a part of it: a panic of
/// that drop fails the work, whatever it had returned. Made before the
/// `async` block it is awaited in, so that a future never polled is its too.
pub(crate) struct CatchUnwind<F> {
    future: Kept<Pin<Box<F>>>,
    contained: bool,
}

impl<F> CatchUnwind<F> {
    /// A task's own catch: its panic is delivered to its component, which
    /// contains it or not.
    pub(crate) fn delivered(future: F) -> Self {
        Self::new(future, false)
    }

    fn new(future: F, contained: bool) -> Self {
        Self { future: Kept::new("a task", Box::pin(future)), contained }
    }

    fn catch<R>(contained: bool, f: impl FnOnce() -> R) -> Result<R, Caught> {
        if contained { crate::panic::catch(true, f) } else { crate::panic::catch_deferred(f) }
    }
}

impl<F: Future> Future for CatchUnwind<F> {
    type Output = Result<F::Output, Caught>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let contained = self.contained;
        let future = self.future.as_mut();
        let value = match Self::catch(contained, move || future.poll(cx)) {
            Ok(Poll::Pending) => return Poll::Pending,
            Ok(Poll::Ready(value)) => Kept::new("a task's result", value),
            Err(payload) => return Poll::Ready(Err(payload)),
        };
        let done = self.future.take();
        let dropped = Self::catch(contained, move || drop(done));
        Poll::Ready(dropped.map(|()| value.into_inner()))
    }
}

/// Polls a stream to its next item without an extension trait.
struct Next<'a, S> {
    stream: &'a mut Pin<Box<S>>,
}

impl<S: futures_core::Stream> Future for Next<'_, S> {
    type Output = Option<S::Item>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.stream.as_mut().poll_next(cx)
    }
}

impl TaskScope {
    /// Spawns work made by `make`, supervised by `policy`: when it panics it
    /// is restarted or isolated as the policy says, and the component
    /// receives `deliver(Ok(output))` or, once it gives up,
    /// `deliver(Err(TaskFailure))`. A failure it is restarted after reaches no
    /// one else, so that is written to the framework's error log ([`crate::log`]).
    /// Under [`SupervisionPolicy::Escalate`] a panic is not contained.
    pub fn spawn_supervised<T, M, F, Make>(
        &self,
        policy: SupervisionPolicy,
        make: Make,
        deliver: impl FnOnce(Supervised<T>) -> M + Send + 'static,
    ) -> TaskHandle
    where
        T: Send + 'static,
        M: Send + 'static,
        F: Future<Output = T> + Send + 'static,
        Make: Fn() -> F + Send + 'static,
    {
        let scheduler = self.scheduler().clone();
        let make = Kept::new("a task's maker", make);
        let deliver = Kept::new("a task's delivery", deliver);
        let work = async move {
            // The failures close together, which the policy counts, and all runs.
            let (mut attempt, mut runs) = (0_u32, 0_u32);
            loop {
                runs = runs.saturating_add(1);
                let began = scheduler.now();
                // An escalated panic goes on to the component, like an
                // unsupervised task's.
                let attempt_run = CatchUnwind::new(make(), policy != SupervisionPolicy::Escalate);
                match attempt_run.await {
                    Ok(value) => return Ok(value),
                    Err(payload) => {
                        // Offloaded work dropped before it ran is a
                        // cancellation, never restarted: it goes on to the
                        // task's own catch, which settles it quietly.
                        if policy == SupervisionPolicy::Escalate || payload.is::<WorkDropped>() {
                            resume(payload);
                        }
                        let message = spend(payload);
                        if scheduler.now().saturating_sub(began) > policy.steady_after() {
                            attempt = 0;
                        }
                        attempt = attempt.saturating_add(1);
                        match policy.restart_delay(attempt) {
                            Some(delay) => {
                                // It may be restarted for ever.
                                crate::log::error(&format!(
                                    "rustnative-core: a supervised task failed in run {runs}: \
                                     {message}; it starts again in {delay:?}"
                                ));
                                scheduler.sleep(delay).await;
                            }
                            None => {
                                return Err(TaskFailure { message, attempts: runs });
                            }
                        }
                    }
                }
            }
        };
        self.spawn(async move {
            let outcome = work.await;
            deliver.into_inner()(outcome)
        })
    }

    /// Delivers every item of `stream`, mapped by `map`, as a message; see
    /// the [module documentation](crate::scheduler::supervise) for its semantics.
    pub fn collect<S, M>(
        &self,
        stream: S,
        map: impl Fn(S::Item) -> M + Send + 'static,
    ) -> TaskHandle
    where
        S: futures_core::Stream + Send + 'static,
        M: Send + 'static,
    {
        let settled = self.settlement();
        let suspension = std::sync::Arc::clone(&self.inner.suspension);
        let credit = Arc::new(Credit::new(COLLECT_WINDOW));
        let mut stream = Kept::new("a stream", Box::pin(stream));
        let map = Kept::new("a stream's mapping", map);
        let handle = self.scheduler().spawn_posting(
            self.inner.target,
            move |post| super::suspend::Gated {
                // Paused while the component is hidden: a stream is pulled
                // only while its items can be shown.
                future: Box::pin(async move {
                    loop {
                        // A place in the window before the stream is pulled:
                        // a full window leaves the producer waiting, not the
                        // queue growing.
                        let place = Acquire(&credit).await;
                        let Some(item) = (Next { stream: &mut stream }).await else { break };
                        post.post(map(item), place);
                    }
                }),
                suspension,
                key: None,
            },
            settled,
        );
        self.register(handle)
    }

    /// Runs `prepare` off the UI thread and delivers its result as one
    /// message, for the component to apply atomically (`C09-2`).
    ///
    /// Blocking work ([`Background::compute`]): `prepare` must not wait for
    /// other work given to the same executor (R7).
    pub fn prepare<M>(&self, prepare: impl FnOnce() -> M + Send + 'static) -> TaskHandle
    where
        M: Send + 'static,
    {
        self.spawn(self.scheduler().compute(prepare))
    }

    /// A handle for message-less work bound to nothing but itself — what a
    /// data layer uses to fetch and cache on behalf of many components.
    #[must_use]
    pub fn background(&self) -> Background {
        Background {
            scheduler: self.scheduler().clone(),
            local: Rc::clone(&self.inner.local),
            owner: self.inner.target,
            contained: Arc::clone(&self.inner.suspension.contained),
        }
    }
}

/// Delivers messages from one running task (see [`TaskScope::collect`]).
pub(crate) struct Poster {
    scheduler: Scheduler,
    target: crate::identity::ComponentId,
    cancelled: Arc<AtomicBool>,
}

impl Poster {
    fn post<M: Send + 'static>(&self, message: M, place: CreditToken) {
        self.scheduler.inner.complete(
            self.target,
            Ok(Box::new(message)),
            &self.cancelled,
            Some(place),
            None,
        );
    }
}

impl Scheduler {
    /// [`Background::compute`], for any holder of the scheduler.
    pub(crate) fn compute<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Offloaded<T> {
        let slot = Arc::new(Lock::new((None, None::<Waker>)));
        // Filled whatever becomes of the work: with its outcome, or with
        // `WorkDropped` if it is refused or dropped first (T7).
        let mut unfilled = Unfilled(Some(Arc::clone(&slot)));
        let work = Kept::new("offloaded work", work);
        let handle = self.inner.executor.spawn_blocking(Box::new(move || {
            // A panic is the awaiting task's, raised where it awaits.
            let outcome = crate::panic::catch_deferred(work.into_inner());
            if let Some(slot) = unfilled.0.take() {
                fill(&slot, outcome);
            }
        }));
        Offloaded { slot, handle }
    }

    pub(crate) fn spawn_posting<F>(
        &self,
        target: crate::identity::ComponentId,
        body: impl FnOnce(Poster) -> F,
        settled: Arc<dyn Fn(TaskId) + Send + Sync>,
    ) -> TaskHandle
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let id = TaskId::next(&self.inner.next_id);
        let settled = settling_once(settled);
        let cancelled = Arc::new(AtomicBool::new(false));
        let poster = Poster { scheduler: self.clone(), target, cancelled: Arc::clone(&cancelled) };
        let work = CatchUnwind::delivered(body(poster));
        let settle = super::SettleOnDrop { settled: Arc::clone(&settled), id };
        let scheduler = self.clone();
        let task_cancelled = Arc::clone(&cancelled);
        let handle = self.inner.executor.spawn(Box::pin(async move {
            let _settle = settle;
            if let Err(payload) = work.await {
                // Offloaded work dropped before it ran: cancelled, settled
                // with nothing delivered.
                if !payload.is::<WorkDropped>() {
                    scheduler.inner.complete(target, Err(payload), &task_cancelled, None, None);
                }
            }
        }));
        TaskHandle { id, abort: Arc::from(handle), cancelled, settled }
    }
}

/// Message-less background work: futures on the UI thread that deliver
/// nothing to a component, and work offloaded to the executor whose result
/// is awaited. Obtained from [`TaskScope::background`] or
/// [`ComponentContext::background`](crate::ComponentContext::background).
///
/// Work spawned here is owned by its [`TaskHandle`], not by a component:
/// whoever spawns it decides when to cancel it. Its panic is a failure of
/// the component the handle was obtained from, contained where that
/// component's own would be. The work may outlive that component; a panic
/// after it is gone goes to the application's panic policy, as whoever
/// waits for the work is still there and would not learn of it. Where the
/// component went in a pass in which a boundary above it contained a
/// failure, the panic is a part of that failure, whichever of the two came
/// first: contained, and reported as that boundary's.
#[derive(Clone)]
pub struct Background {
    scheduler: Scheduler,
    local: Rc<dyn LocalExecutor>,
    /// The component a panic of the work is a failure of.
    owner: crate::identity::ComponentId,
    /// Whether a boundary has removed `owner`.
    contained: super::suspend::Contained,
}

/// Equal when both run their UI-thread work on the same live component tree:
/// what tells two trees apart, as component ids repeat from one to the next.
impl PartialEq for Background {
    fn eq(&self, other: &Self) -> bool {
        // The data's address alone: one executor can have several vtables.
        std::ptr::addr_eq(Rc::as_ptr(&self.local), Rc::as_ptr(&other.local))
    }
}

impl Eq for Background {}

impl std::fmt::Debug for Background {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Background").finish_non_exhaustive()
    }
}

/// Where offloaded work leaves its outcome, and who to wake for it.
type Slot<T> = Arc<Lock<(Option<Kept<Result<T, Caught>>>, Option<Waker>)>>;

/// Fills `slot` with `value` and wakes whoever awaits it, with no lock held.
fn fill<T>(slot: &Slot<T>, value: Result<T, Caught>) {
    let value = Kept::new("offloaded work's result", value);
    let waiting = {
        let mut slot = slot.lock();
        slot.0 = Some(value);
        slot.1.take()
    };
    if let Some(waiting) = waiting {
        call_out("an offloaded result's waker");
        waiting.wake();
    }
}

/// Whether a task ended by unwinding with [`WorkDropped`]: cancelled, with
/// nothing to deliver.
pub(crate) fn dropped_work<T>(outcome: &Result<T, Caught>) -> bool {
    matches!(outcome, Err(payload) if payload.is::<WorkDropped>())
}

/// Fills its slot with [`WorkDropped`] when dropped still holding it: the
/// work it moved with was dropped first, and its awaiter must not wait for
/// good (T7).
struct Unfilled<T>(Option<Slot<T>>);

impl<T> Drop for Unfilled<T> {
    fn drop(&mut self) {
        if let Some(slot) = self.0.take() {
            let dropped: Box<dyn std::any::Any + Send> = Box::new(WorkDropped);
            fill(&slot, Err(dropped.into()));
        }
    }
}

/// A result being computed on the executor; see [`Background::offload`] and
/// [`Background::compute`].
///
/// If its work is refused (the executor has ended) or dropped before it
/// finishes, awaiting it cancels the awaiting task: a component's task
/// settles with nothing delivered and no panic reported; anywhere else
/// the await unwinds, saying the work was dropped before it ran to
/// completion.
pub struct Offloaded<T> {
    slot: Slot<T>,
    handle: Box<dyn ExecutorHandle>,
}

impl<T> Future for Offloaded<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        // Cloned, and the replaced waker dropped, with no lock held.
        let waker = cx.waker().clone();
        let mut slot = self.slot.lock();
        match slot.0.take().map(Kept::into_inner) {
            Some(Ok(value)) => return Poll::Ready(value),
            Some(Err(payload)) => {
                drop(slot);
                resume(payload);
            }
            None => {}
        }
        let replaced = slot.1.replace(waker);
        drop(slot);
        drop(replaced);
        Poll::Pending
    }
}

impl<T> Drop for Offloaded<T> {
    fn drop(&mut self) {
        // The waker out first, and dropped with no lock held: the guard
        // that fills the slot when the aborted work is dropped must not
        // wake the task that dropped this (V5).
        let waiting = self.slot.lock().1.take();
        drop(waiting);
        self.handle.abort();
    }
}

struct Detached;

impl ExecutorHandle for Detached {
    fn abort(&self) {}
    fn is_finished(&self) -> bool {
        true
    }
}

impl Background {
    /// Runs `future` on the UI thread, delivering nothing unless it
    /// panics: that is delivered as any task's panic is.
    pub fn spawn_local(&self, future: impl Future<Output = ()> + 'static) -> TaskHandle {
        self.spawn_marked(self.scheduler.inner.track(), future)
    }

    /// [`Self::spawn_local`] for work that nobody waits for to end: a loop
    /// that asks again every minute, a cache's timer, a listener. A host that
    /// lets what a person began come to its end before it lets the tree go
    /// ([`crate::ComponentTree::has_tracked_work`]) does not wait for it.
    pub fn spawn_upkeep(&self, future: impl Future<Output = ()> + 'static) -> TaskHandle {
        self.spawn_marked(None, future)
    }

    fn spawn_marked(
        &self,
        tracked: Option<super::Tracked>,
        future: impl Future<Output = ()> + 'static,
    ) -> TaskHandle {
        let id = TaskId::next(&self.scheduler.inner.next_id);
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancelled);
        let inner = Arc::clone(&self.scheduler.inner);
        let owner = self.owner;
        let contained = Arc::clone(&self.contained);
        let work = CatchUnwind::delivered(future);
        let handle = self.local.spawn_local(Box::pin(async move {
            if flag.load(Ordering::Acquire) {
                return;
            }
            let outcome = inner.followed(tracked.as_ref(), work).await;
            // Offloaded work it awaited was dropped: cancelled (V1).
            if dropped_work(&outcome) {
                return;
            }
            if let Err(payload) = outcome {
                inner.fail_background(owner, payload, &flag, contained);
            }
        }));
        TaskHandle { id, abort: Arc::from(handle), cancelled, settled: Arc::new(|_| {}) }
    }

    /// Runs `future` on the executor; awaiting the result (from a
    /// [`Self::spawn_local`] future) yields its output. Dropping the result
    /// cancels the work.
    pub fn offload<T: Send + 'static>(
        &self,
        future: impl Future<Output = T> + Send + 'static,
    ) -> Offloaded<T> {
        let slot = Arc::new(Lock::new((None, None::<Waker>)));
        // Filled whatever becomes of the work: with its outcome, or with
        // `WorkDropped` if it is refused or dropped first (T7).
        let mut unfilled = Unfilled(Some(Arc::clone(&slot)));
        let work = CatchUnwind::delivered(future);
        let handle = self.scheduler.inner.executor.spawn(Box::pin(async move {
            // A panic is the awaiting task's, raised where it awaits.
            let outcome = work.await;
            if let Some(slot) = unfilled.0.take() {
                fill(&slot, outcome);
            }
        }));
        Offloaded { slot, handle }
    }

    /// Runs `work` — synchronous and possibly long: filtering a large list,
    /// parsing a file — where it cannot hold up async work
    /// ([`crate::Executor::spawn_blocking`]); awaiting the result yields its
    /// output. Use it instead of [`Self::offload`] for CPU-bound work: an
    /// async worker running it would stall every timer and request on that
    /// worker (L3-F23). Dropping the result before the work starts cancels
    /// it; once started, it runs to the end and its output is dropped.
    ///
    /// `work` must not wait for other work given to the same executor
    /// (`compute`, `prepare`, a `deferred` value): the executor runs only a
    /// few pieces at once, and pieces waiting for each other can take every
    /// place and wait forever (R7).
    pub fn compute<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Offloaded<T> {
        self.scheduler.compute(work)
    }

    /// A delay on the scheduler's clock (virtual under
    /// [`crate::ManualExecutor`]).
    #[must_use = "a future does nothing unless it is awaited"]
    pub fn sleep(&self, duration: Duration) -> super::SleepFuture {
        self.scheduler.sleep(duration)
    }

    /// The scheduler's current time.
    #[must_use]
    pub fn now(&self) -> Duration {
        self.scheduler.now()
    }

    /// A handle that does nothing, for a slot with no work in it.
    #[must_use]
    pub fn idle(&self) -> TaskHandle {
        TaskHandle {
            id: TaskId::next(&self.scheduler.inner.next_id),
            abort: Arc::new(Detached),
            cancelled: Arc::new(AtomicBool::new(false)),
            settled: Arc::new(|_| {}),
        }
    }
}
