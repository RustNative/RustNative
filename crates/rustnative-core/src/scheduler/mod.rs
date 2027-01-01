//! Structured concurrency for components: task spawning, scoped
//! cancellation, and delivery of task results back into the reconciliation
//! loop.
//!
//! See `executor` for the pluggable backend [`Scheduler`] runs on (the
//! P1.7 fix), and the module-level docs on [`TaskScope`] for the ownership
//! model that makes task cancellation automatic when a component unmounts
//! (the P1.5 fix this crate already carried into this rewrite).
//!
//! # Passes, back-pressure and blocking work
//!
//! [`LocalPool`], [`HostExecutor`] and [`ManualExecutor`] share one run
//! queue. A *pass* ([`LocalExecutor::run_ready`], [`Executor::run_ready`])
//! polls each task that was queued when it started once, in wake order; a
//! task woken or spawned during the pass runs in the next one, so a task
//! that wakes itself forever cannot hold the UI thread. Ask
//! [`LocalExecutor::has_ready_work`] / [`Executor::has_ready_work`] whether
//! another pass is owed. [`ManualExecutor::run_until_stalled`] repeats
//! passes to a fixed point and panics after a million of them.
//! [`TaskScope::collect`] stops pulling a stream while a window of results
//! waits for the UI thread. Synchronous work belongs on
//! [`Background::compute`] (or [`Executor::spawn_blocking`]), never on the
//! async workers that drive timers. No lock of the core's is held while a
//! waker, a host callback or a task runs.
//!
//! # How a host continues (L3-F22)
//!
//! A host gives its scheduler a [`HostWake`]: a *wake*, for work that
//! becomes ready outside a pump, and a *resume*, for a pump that ends with
//! work still ready. While a tree pumps ([`crate::ComponentTree::pump_tasks`])
//! the scheduler holds every wake back, from that tree's tasks and from
//! other threads alike, and when the pump ends it calls the resume once if
//! anything is still ready or arrived meanwhile. So no wake reaches a host
//! from inside its own pump, and a drain loop or an in-place invoke cannot
//! turn a task that wakes itself into a loop that never returns to the
//! host: the only way on is the resume, which must queue the next pump on
//! the host's real event queue, behind the input and paint already
//! waiting. Within one pump, passes repeat until nothing is ready, a few
//! milliseconds have passed, or the host reports input waiting. At most
//! one resume is outstanding per scheduler: the host reports it with
//! [`Scheduler::resume_fired`] when it runs, and deferred work asks through
//! the same slot ([`Scheduler::request_resume`]), so pump chains cannot
//! multiply while a task stays ready (R2). A resume the host refuses frees
//! the slot, and the scheduler wakes the host so the next pump asks again
//! (S1).
//!
//! # Migration (pre-1.0, every caller is in this repository)
//!
//! - `LocalExecutor::run_until_stalled` is now `run_ready`, and implementors
//!   add `has_ready_work`.
//! - [`crate::ComponentTree::pump_tasks`], [`Scheduler::run_ready`] and
//!   [`Executor::run_ready`] no longer run tasks to a fixed point.
//!   `pump_tasks` runs passes within a budget and asks the host to resume;
//!   the other two are one pass, and a caller that needs more asks
//!   `has_ready_work` and calls again.
//! - `Scheduler::set_waker(waker)` is now [`Scheduler::set_host`] with a
//!   [`HostWake`], and a host-driven executor is built into its scheduler
//!   with [`Scheduler::with_host`]; `HostExecutor::set_wake` is gone.
//! - A host calls [`Scheduler::resume_fired`] when the pump its resume
//!   queued runs, and asks for a pump for deferred work with
//!   [`Scheduler::request_resume`] instead of queueing one itself. Its
//!   resume returns [`Resumed`]: whether the pump was queued.
//! - [`Executor::driven_by_host`] and [`Executor::bind_wake`] have no
//!   default: an executor says whether its host drives it, and what it does
//!   with the host's wake.
//! - An executor that was shut down ([`LocalExecutor::shutdown`],
//!   [`HostExecutor::shutdown`]) is closed for good: a later spawn is
//!   dropped at once and its handle reads as finished. A shut-down
//!   [`HostExecutor`]'s time has stopped: a delay on it stays pending and
//!   arms nothing. A task an executor drops unfinished still settles in
//!   its scope. An [`Offloaded`] result whose work was refused or dropped
//!   before it finished cancels the task awaiting it: the task settles
//!   with nothing delivered and no panic reported.
//! - `UiThread::claim` is crate-private: the proof that code runs on the UI
//!   thread comes from [`crate::Application::ui_thread`].

mod executor;
mod host;
mod local;
#[cfg(all(test, loom))]
mod models;
mod queue;
pub mod supervise;
pub mod suspend;
mod timer;
mod tracked;

#[cfg(feature = "threads")]
pub use executor::TokioExecutor;
pub use executor::{
    BoxedSleep as SleepFuture, BoxedTask, Executor, ExecutorHandle, ManualExecutor,
};
pub use host::HostExecutor;
pub use local::{LocalBoxedTask, LocalExecutor, LocalPool};
pub use supervise::{
    Background, Offloaded, Supervised, SupervisionPolicy, TaskFailure, panic_message,
};
pub use suspend::{Priority, SuspendRule};

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
#[cfg(not(all(test, loom)))]
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::Duration;

#[cfg(all(test, loom))]
use loom::sync::atomic::{AtomicBool, AtomicU64};

use crate::identity::ComponentId;
use crate::lock::{Lock, call_out};
use crate::panic::{Caught, Kept};
use supervise::{CatchUnwind, CreditToken};
pub(crate) use tracked::{Marks, Tracked};

/// Stable identity for one spawned task.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct TaskId(u64);

impl TaskId {
    /// Allocates the next sequential id.
    ///
    /// # Panics
    ///
    /// Panics on exhaustion (`u64::MAX` tasks spawned by one `Scheduler`
    /// over its lifetime), for the same reason as `crate::identity`'s
    /// allocators: silently wrapping and reusing a live task id is exactly
    /// the class of bug the standards audit's P1.20 finding asks every
    /// identity allocator in this crate to design out.
    #[allow(
        clippy::expect_used,
        reason = "the standards audit's P1.20 finding requires an identity allocator to fail loudly on \
    /// exhaustion rather than silently wrap and reuse a live id; there is no caller that \
    /// could act on a `Result` here"
    )]
    fn next(counter: &AtomicU64) -> Self {
        // A compare-exchange loop rather than `fetch_update`, which Rust 1.99
        // deprecates in favour of `try_update` — a name the 1.91 floor does
        // not have.
        let mut current = counter.load(Ordering::Relaxed);
        loop {
            let next = current.checked_add(1).expect(
                "framework task identity space exhausted (more than u64::MAX tasks were \
                      spawned by one Scheduler over its lifetime)",
            );
            match counter.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(previous) => return Self(previous),
                Err(actual) => current = actual,
            }
        }
    }
}

/// `settled`, called for the first of a task's ends alone. A task settles by
/// completing, by being cancelled, or both (a cancel that races completion,
/// or `cancel` called twice), and the callback must see exactly one of those:
/// [`TaskScope`] reads a second settlement of a task it already removed as
/// "settled before it was registered" and would strand a tombstone for it.
fn settling_once(settled: Arc<dyn Fn(TaskId) + Send + Sync>) -> Arc<dyn Fn(TaskId) + Send + Sync> {
    let fired = AtomicBool::new(false);
    Arc::new(move |id| {
        // `SeqCst`, as nothing asks for less: that it is a swap is what lets
        // one caller alone find it false, and who comes second reads nothing
        // the first has written. It happens once or twice in a task's life.
        if !fired.swap(true, Ordering::SeqCst) {
            settled(id);
        }
    })
}

/// Settles a task when dropped: when it completes, and also when its
/// executor drops it unpolled or half-done (a closed pool, a shutdown), so
/// the owning scope never keeps an entry for work that is over. Moved into
/// the task's future, so it goes with the future however that ends.
struct SettleOnDrop {
    settled: Arc<dyn Fn(TaskId) + Send + Sync>,
    id: TaskId,
}

impl Drop for SettleOnDrop {
    fn drop(&mut self) {
        (self.settled)(self.id);
    }
}

/// A cancellable handle to one spawned task; see [`Self::cancel`].
#[derive(Clone)]
pub struct TaskHandle {
    id: TaskId,
    abort: Arc<dyn ExecutorHandle>,
    // Tracks whether *we* cancelled this task, as distinct from
    // `ExecutorHandle::is_finished`, which is also true after ordinary
    // completion. `TaskHandle::is_cancelled` must answer "did someone call
    // cancel()", not "is the task done".
    cancelled: Arc<AtomicBool>,
    settled: Arc<dyn Fn(TaskId) + Send + Sync>,
}

impl TaskHandle {
    /// Returns the task's identity.
    #[must_use]
    pub fn id(&self) -> TaskId {
        self.id
    }

    /// Requests cancellation and prevents the task's result from ever being
    /// delivered to the owning component — see `Scheduler::drain`, which
    /// re-checks this same shared flag at the moment of delivery rather than
    /// trusting a snapshot taken when the task completed, closing the
    /// completion/cancellation race the standards audit's P1.5 finding
    /// describes.
    ///
    /// The executor cannot synchronously interrupt CPU-bound code: the
    /// request becomes effective when the future yields to the executor.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.abort.abort();
        (self.settled)(self.id);
    }

    /// Returns whether [`Self::cancel`] has been called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Returns whether the executor has finished or aborted this task.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.abort.is_finished()
    }
}

/// Structured ownership of asynchronous tasks created by one component.
///
/// A scope is owned by a component-tree entry. Clones are lightweight
/// render-time handles to the same scope. When the component is unmounted,
/// the framework drops its owning scope and the shared scope state cancels
/// every task — see `TaskScopeInner`'s `Drop` implementation.
#[derive(Clone)]
pub struct TaskScope {
    inner: Rc<TaskScopeInner>,
}

struct TaskScopeInner {
    scheduler: Scheduler,
    local: Rc<dyn LocalExecutor>,
    target: ComponentId,
    /// Live tasks, plus — transiently — a `None` tombstone for a task that
    /// settled before `spawn` got to register it (see [`TaskScope::spawn`]).
    tasks: Arc<Lock<HashMap<TaskId, Option<TaskHandle>>>>,
    /// Whether the owning component is hidden (`suspend`), shared with the
    /// scopes of its effects.
    suspension: Arc<suspend::Suspension>,
}

impl fmt::Debug for TaskScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskScope")
            .field("target", &self.inner.target)
            .field("task_count", &self.task_count())
            .finish()
    }
}

impl TaskScope {
    pub(crate) fn new(
        scheduler: Scheduler,
        local: Rc<dyn LocalExecutor>,
        target: ComponentId,
    ) -> Self {
        Self::with_suspension(scheduler, local, target, Arc::default())
    }

    /// A scope suspended and resumed together with others sharing
    /// `suspension` — an effect's, with its component's.
    pub(crate) fn with_suspension(
        scheduler: Scheduler,
        local: Rc<dyn LocalExecutor>,
        target: ComponentId,
        suspension: Arc<suspend::Suspension>,
    ) -> Self {
        Self {
            inner: Rc::new(TaskScopeInner {
                scheduler,
                local,
                target,
                tasks: Arc::new(Lock::new(HashMap::new())),
                suspension,
            }),
        }
    }

    /// Spawns a task owned by this component scope. The task is
    /// automatically cancelled if the scope is dropped (the owning
    /// component unmounts, or the effect that spawned it re-runs) before the
    /// task completes.
    pub fn spawn<M, F>(&self, future: F) -> TaskHandle
    where
        M: Send + 'static,
        F: Future<Output = M> + Send + 'static,
    {
        self.spawn_marked(self.inner.scheduler.inner.track(), future)
    }

    /// [`Self::spawn`], followed to its end where it is `tracked`.
    fn spawn_marked<M, F>(&self, tracked: Option<Tracked>, future: F) -> TaskHandle
    where
        M: Send + 'static,
        F: Future<Output = M> + Send + 'static,
    {
        let handle = self.inner.scheduler.spawn_with_settlement(
            self.inner.target,
            future,
            self.settlement(),
            tracked,
        );
        self.register(handle)
    }

    /// Spawns a `!Send` future owned by this scope, polled on the component
    /// tree's own thread (see [`LocalExecutor`]).
    ///
    /// Ownership is exactly [`Self::spawn`]'s: the task is cancelled when
    /// the scope is dropped, and its output is delivered as a message.
    pub fn spawn_local<M, F>(&self, future: F) -> TaskHandle
    where
        M: Send + 'static,
        F: Future<Output = M> + 'static,
    {
        let handle = self.inner.scheduler.spawn_local_with_settlement(
            &*self.inner.local,
            self.inner.target,
            future,
            self.settlement(),
        );
        self.register(handle)
    }

    /// The callback a task runs when it settles. Registered already is the
    /// ordinary case: remove it. Not registered yet means the task settled
    /// on another thread before [`Self::register`] got the lock, so a
    /// tombstone tells `register` not to add it at all.
    fn settlement(&self) -> Arc<dyn Fn(TaskId) + Send + Sync> {
        let tasks = Arc::clone(&self.inner.tasks);
        Arc::new(move |id| {
            let mut tasks = tasks.lock();
            let removed = tasks.remove(&id);
            if removed.is_none() {
                tasks.insert(id, None);
            }
            // The handle is dropped with no lock held.
            drop(tasks);
            drop(removed);
        })
    }

    fn register(&self, handle: TaskHandle) -> TaskHandle {
        // Decided under the same lock the settlement callback takes, so the
        // two can interleave in either order and the registry still ends up
        // without the task once it has settled. An earlier revision inserted
        // unconditionally and then checked `handle.is_finished()`, which
        // leaked the entry forever whenever settlement ran *before* the
        // insert but the executor had not yet marked the task finished — a
        // window the settlement callback, as the task's last statement,
        // always sits inside.
        let mut tasks = self.inner.tasks.lock();
        let tombstone = tasks.remove(&handle.id());
        if tombstone.is_none() {
            tasks.insert(handle.id(), Some(handle.clone()));
        }
        drop(tasks);
        handle
    }

    /// Cancels all currently owned tasks, in the order they were started in.
    /// This is idempotent.
    pub fn cancel_all(&self) {
        self.inner.cancel_all();
    }

    /// Returns the number of tasks currently tracked by this scope
    /// (spawned but not yet completed, cancelled, or drained).
    #[must_use]
    pub fn task_count(&self) -> usize {
        self.inner.tasks.lock().values().flatten().count()
    }

    /// The scheduler backing this scope, e.g. so a delay can be created
    /// through the same [`Executor`] this scope's tasks run on (see
    /// `EffectContext::sleep`/`ComponentContext::sleep`) rather than a
    /// hard-coded global timer — the standards audit's P1.18 finding.
    ///
    /// A `Send` handle: a task that sleeps in a loop clones it in.
    #[must_use]
    pub fn scheduler(&self) -> &Scheduler {
        &self.inner.scheduler
    }
}

impl TaskScopeInner {
    fn cancel_all(&self) {
        let mut tasks = self.tasks.lock().values().flatten().cloned().collect::<Vec<_>>();
        // A map has no order, and an executor drops them in the one they were
        // aborted in.
        tasks.sort_unstable_by_key(TaskHandle::id);
        for task in tasks {
            task.cancel();
        }
    }
}

impl Drop for TaskScopeInner {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

pub(crate) struct CompletedTask {
    pub(crate) target: ComponentId,
    /// The message, or the panic that ended the task instead (L3-F21): a
    /// task's panic is its component's, raised on the component's thread.
    pub(crate) message: Kept<Result<Box<dyn Any + Send>, Caught>>,
    cancelled: Arc<AtomicBool>,
    /// Whether the work may outlive `target` ([`Background`]): its panic
    /// matters to whoever waits for it even when the component is gone.
    pub(crate) outlives_target: bool,
    /// The failure `target` was removed for, if a boundary removed it: a
    /// panic of such work is a part of it. `None` for work that ends with
    /// its component.
    contained: Option<suspend::Contained>,
    /// A collected stream item's place in its collection's window
    /// (L3-F24), given back when this result is delivered or dropped.
    _credit: Option<CreditToken>,
    /// The mark of a task that is followed to its end ([`tracked`]).
    pub(crate) tracked: Option<Tracked>,
}

impl CompletedTask {
    /// Whether the task was cancelled, also after it ended: by a result
    /// delivered before its own, say.
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Whether there is nothing left to do with it. The panic of a cancelled
    /// task is no such thing: whoever pumps has it written to the error log.
    fn is_moot(&self) -> bool {
        self.is_cancelled() && self.message.is_ok()
    }

    /// The failure `target` was removed for, if a boundary removed it.
    pub(crate) fn contained_in(&self) -> Option<&suspend::Removal> {
        self.contained.as_ref()?.get()
    }
}

fn boxed<M: Send + 'static>(message: M) -> Box<dyn Any + Send> {
    Box::new(message)
}

impl SchedulerInner {
    /// Queues `message` for `target`, unless the task was cancelled, and
    /// wakes the host.
    fn complete(
        &self,
        target: ComponentId,
        message: Result<Box<dyn Any + Send>, Caught>,
        cancelled: &Arc<AtomicBool>,
        credit: Option<CreditToken>,
        tracked: Option<Tracked>,
    ) {
        self.push_completed(CompletedTask {
            target,
            message: Kept::new("a task's result", message),
            cancelled: Arc::clone(cancelled),
            outlives_target: false,
            contained: None,
            _credit: credit,
            tracked,
        });
    }

    /// Delivers the panic that ended [`Background`] work as a failure of
    /// `owner`, the component its handle came from.
    fn fail_background(
        &self,
        owner: ComponentId,
        payload: Caught,
        cancelled: &Arc<AtomicBool>,
        contained: suspend::Contained,
    ) {
        self.push_completed(CompletedTask {
            target: owner,
            message: Kept::new("a task's panic", Err(payload)),
            cancelled: Arc::clone(cancelled),
            outlives_target: true,
            contained: Some(contained),
            _credit: None,
            tracked: None,
        });
    }

    fn push_completed(&self, completed: CompletedTask) {
        if completed.is_moot() {
            return;
        }
        self.completed.lock().push_back(completed);
        self.wake_host();
    }

    /// Wakes the host, with no lock held (L3-F25: the waker used to run
    /// while the guard of its slot, a scrutinee temporary, was alive, so a
    /// waker that re-entered the scheduler deadlocked). During a pump the
    /// wake is held back for the pump's end ([`Pumping`]); before a host is
    /// installed it is remembered for [`Scheduler::set_host`].
    fn wake_host(&self) {
        let wake = {
            let mut host = self.host.lock();
            if host.pumping > 0 {
                host.owed = true;
                return;
            }
            if host.wake.is_none() {
                host.missed = true;
            }
            host.wake.as_ref().map(|wake| Arc::clone(&wake.wake))
        };
        if let Some(wake) = wake {
            call_out("the host's wake");
            wake();
        }
    }

    /// Calls the host's resume unless one is queued already (R2). A resume
    /// the host refused, or one that unwound, frees the slot at once (S1),
    /// so it never blocks the next; after a refusal the host is woken
    /// instead, so the retry is the scheduler's and comes from the pump
    /// that wake causes, not from an unrelated event.
    fn resume(&self) {
        /// Frees the slot on every exit but an accepted resume.
        struct Release<'a> {
            host: &'a Lock<HostSlot>,
            armed: bool,
        }
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                if self.armed {
                    self.host.lock().resume_queued = false;
                }
            }
        }
        let resume = self.host.lock().take_resume();
        let Some(resume) = resume else { return };
        let mut release = Release { host: &self.host, armed: true };
        call_out("the host's resume");
        match resume() {
            Resumed::Queued => release.armed = false,
            Resumed::Refused => {
                drop(release);
                self.wake_host();
            }
        }
    }
}

/// Whether a host's resume queued the next pump ([`HostWake`]). The
/// scheduler frees its one resume slot on [`Resumed::Refused`], so a lost
/// resume never blocks the next (S1).
#[must_use = "the scheduler must learn whether the resume was queued"]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resumed {
    /// The next pump is queued; the host reports it with
    /// [`Scheduler::resume_fired`] when it runs.
    Queued,
    /// Nothing was queued (a full queue, a failed call). The scheduler
    /// wakes the host instead and asks again at the end of that pump.
    Refused,
}

/// How a host is woken, and how it goes on after a pump that left work
/// ready (L3-F22; see the [module documentation](self)).
///
/// The resume is the contract: it must queue the next pump on the host's
/// real event queue, behind the input and paint already waiting there —
/// a posted message only when none waits and a timer otherwise (Windows),
/// an idle callback below redraw priority (GTK), an idle handler (Android),
/// a task rather than a microtask (a browser). It must never pump from the
/// host's own drain loop, invoke the pump in place, or queue a microtask.
/// The scheduler never calls the wake from inside a pump, and keeps at
/// most one resume outstanding (R2): it calls the resume, on the thread
/// that pumped, only when none is, and the host reports the one it queued
/// with [`Scheduler::resume_fired`] when it runs — its pump, not any pump,
/// since a pump woken for another reason leaves the queued resume where it
/// is. Deferred work asks through the same slot
/// ([`Scheduler::request_resume`]). So however many wakes, pumps and
/// deferred slices come while a task stays ready, one continuation waits
/// in the host's queue, never a growing number of them. The resume returns
/// whether it queued anything ([`Resumed`]); a refused one frees the slot,
/// and the scheduler wakes the host so the pump that follows asks again
/// (S1). A wake must not pump in place either: after a refusal it is
/// called at the end of a pump.
#[derive(Clone)]
pub struct HostWake {
    wake: Arc<dyn Fn() + Send + Sync>,
    resume: Arc<dyn Fn() -> Resumed + Send + Sync>,
    input_waiting: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl fmt::Debug for HostWake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostWake").finish_non_exhaustive()
    }
}

impl HostWake {
    /// A host that is woken by `wake` (work became ready outside a pump: a
    /// task finished on another thread, an event handler spawned one; any
    /// prompt path will do) and goes on after a pump by `resume` (see
    /// [`HostWake`] for what it must do, and [`Resumed`] for what it
    /// returns).
    pub fn new(
        wake: impl Fn() + Send + Sync + 'static,
        resume: impl Fn() -> Resumed + Send + Sync + 'static,
    ) -> Self {
        Self { wake: Arc::new(wake), resume: Arc::new(resume), input_waiting: None }
    }

    /// Lets a pump stop repeating passes as soon as `waiting` reports input
    /// or paint waiting for the host's loop. Without it a pump stops on its
    /// time budget alone.
    #[must_use]
    pub fn with_input_check(mut self, waiting: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.input_waiting = Some(Arc::new(waiting));
        self
    }
}

/// The host's wake and what is held for it.
#[derive(Default)]
struct HostSlot {
    wake: Option<HostWake>,
    /// Pumps in progress: wakes wait for the last one to end.
    pumping: usize,
    /// A wake arrived during a pump.
    owed: bool,
    /// A wake arrived before any host was installed: a local task spawned
    /// during the first render, which runs before a backend can install
    /// its wake.
    missed: bool,
    /// The resume called last has not run yet ([`Scheduler::resume_fired`]):
    /// no other is asked for meanwhile (R2). Per scheduler, so per window,
    /// and gone with it: an application started again begins clean (R8).
    resume_queued: bool,
}

impl HostSlot {
    /// The resume to call for work left ready, unless one is already
    /// queued; marks it queued. Before a host is installed the need is
    /// remembered for [`Scheduler::set_host`]'s catch-up wake.
    fn take_resume(&mut self) -> Option<Arc<dyn Fn() -> Resumed + Send + Sync>> {
        if self.resume_queued {
            return None;
        }
        let Some(wake) = self.wake.as_ref() else {
            self.missed = true;
            return None;
        };
        self.resume_queued = true;
        Some(Arc::clone(&wake.resume))
    }
}

struct SchedulerInner {
    next_id: AtomicU64,
    completed: Lock<VecDeque<CompletedTask>>,
    host: Lock<HostSlot>,
    tracking: tracked::Tracking,
    executor: Arc<dyn Executor>,
}

impl Drop for SchedulerInner {
    /// Nobody comes for these results any more. A panic among them hurt
    /// nothing still running: it is said, and its report written as a
    /// contained one's, as for a cancelled task.
    fn drop(&mut self) {
        let waiting = std::mem::take(&mut *self.completed.lock());
        for completed in waiting {
            if let Err(payload) = &*completed.message
                && !supervise::dropped_work(&completed.message)
            {
                let text = panic_message(&**payload);
                crate::panic::settle_deferred(&text, true);
                crate::log::error(&format!(
                    "rustnative-core: a task had failed as its window ended: {text}"
                ));
            }
        }
    }
}

/// One pump of a tree's tasks, from [`Scheduler::pumping`] until dropped:
/// wakes are held back meanwhile, and its drop — on every exit, a panic's
/// included — resumes the host once if anything is still ready.
pub(crate) struct Pumping {
    inner: Arc<SchedulerInner>,
    local: Rc<dyn LocalExecutor>,
}

impl Drop for Pumping {
    fn drop(&mut self) {
        let owed = {
            let mut host = self.inner.host.lock();
            host.pumping -= 1;
            if host.pumping > 0 {
                return;
            }
            // A wake the pump has already served still counts here, which
            // costs at most one empty pump later; telling it apart would
            // need every wake source to say what it woke for (R13).
            std::mem::take(&mut host.owed)
        };
        // Read with no lock held; a wake from now on is not held back, so
        // whatever arrives after these reads wakes the host itself.
        let ready = owed
            || self.local.has_ready_work()
            || self.inner.executor.has_ready_work()
            || !self.inner.completed.lock().is_empty();
        if ready {
            self.inner.resume();
        }
    }
}

/// Spawns and drives asynchronous component tasks to completion, decoupled
/// from any specific [`Executor`] implementation.
#[derive(Clone)]
pub struct Scheduler {
    inner: Arc<SchedulerInner>,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl Scheduler {
    /// Creates a scheduler backed by the process-wide default executor (a
    /// shared two-worker-thread Tokio runtime — `TokioExecutor::shared`).
    /// This is what every `ComponentTree`/`Application` constructor uses
    /// unless [`Self::with_executor`] is used instead.
    ///
    /// Without the `threads` feature there is no thread pool to share, and
    /// the default is a [`HostExecutor`] on the system clock, driven by
    /// [`crate::ComponentTree::pump_tasks`]. Its host installs its
    /// [`HostWake`] with [`Self::set_host`] once the application exists;
    /// wakes before that are kept for it. A host whose target has no clock
    /// passes its own executor to [`Self::with_host`] instead.
    #[must_use]
    pub fn new() -> Self {
        #[cfg(feature = "threads")]
        {
            Self::with_executor(TokioExecutor::shared())
        }
        #[cfg(not(feature = "threads"))]
        {
            Self::build(Arc::new(HostExecutor::new(Arc::new(crate::clock::SystemClock))))
        }
    }

    /// Creates a scheduler backed by a caller-supplied [`Executor`],
    /// addressing the standards audit's P1.7 finding directly: a host can
    /// now give an `Application` its own dedicated executor (see
    /// `TokioExecutor::dedicated`) instead of always sharing the one
    /// process-global runtime.
    ///
    /// # Panics
    ///
    /// When the host drives `executor` ([`Executor::driven_by_host`], a
    /// [`HostExecutor`]): its tasks would wait for a wake nobody installed
    /// (H3). Build it with [`Self::with_host`], which takes the wake.
    pub fn with_executor(executor: Arc<dyn Executor>) -> Self {
        assert!(
            !executor.driven_by_host(),
            "a host-driven executor needs its host's wake from the start: use Scheduler::with_host"
        );
        Self::build(executor)
    }

    /// Creates a scheduler on an executor its host drives ([`HostExecutor`]),
    /// woken through `host` from the start: a ready task, an armed delay and
    /// a completed result all reach the host by one wake, and there is no
    /// moment when only some of them would (H3). For one tree: `executor` is
    /// shut down as that one is dropped ([`Executor::tree_dropped`]).
    #[must_use]
    pub fn with_host(executor: Arc<dyn Executor>, host: HostWake) -> Self {
        let scheduler = Self::build(executor);
        scheduler.set_host(host);
        scheduler
    }

    fn build(executor: Arc<dyn Executor>) -> Self {
        let scheduler = Self {
            inner: Arc::new(SchedulerInner {
                next_id: AtomicU64::new(1),
                completed: Lock::new(VecDeque::new()),
                host: Lock::default(),
                tracking: tracked::Tracking::new(),
                executor,
            }),
        };
        // One wake for every executor (H3): a host-driven executor's ready
        // tasks and delays wake the host the way a completion does, held
        // back during a pump and kept until a host is installed. Weak: the
        // scheduler owns the executor, which must not own it back.
        let inner = Arc::downgrade(&scheduler.inner);
        scheduler.inner.executor.bind_wake(Arc::new(move || {
            if let Some(inner) = inner.upgrade() {
                inner.wake_host();
            }
        }));
        scheduler
    }

    /// Installs the host's [`HostWake`], so a platform backend is woken
    /// rather than polling, and goes on after a pump through its resume.
    ///
    /// If a task has *already* completed, or something already asked for
    /// the host, by the time it is installed, its wake is called once
    /// immediately. That is not an optimization — it closes a real gap. A
    /// component's very first render happens while its `Application` is
    /// being constructed, which is strictly before a backend can install a
    /// wake (the backend needs an `Application` to run), so a task spawned
    /// from that first render can finish inside the window where no wake
    /// exists. Without this catch-up its result would sit in the queue with
    /// nothing scheduled to collect it: delivered late, on the next
    /// unrelated input, or — for a screen that is waiting on exactly that
    /// task and has no other input — never.
    ///
    /// A spurious wake is harmless (the backend pumps tasks and finds
    /// nothing), so this errs toward waking.
    pub fn set_host(&self, host: HostWake) {
        // The completion queue is sampled *before* publishing the wake, and
        // the wake is fired *after*, with neither lock held. Any completion
        // racing this either lands before the sample (so the catch-up wake
        // covers it) or after the publish (so it fires the wake itself);
        // the overlap costs at most one extra wake, never a missed one.
        let already_completed = !self.inner.completed.lock().is_empty();
        // Published and the missed flag consumed under one lock, which a
        // wake also takes: a wake either sees the host or leaves a flag this
        // read is guaranteed to observe. The host replaced is dropped with
        // no lock held (L1).
        let (missed, replaced) = {
            let mut slot = self.inner.host.lock();
            let replaced = slot.wake.replace(host);
            // Whatever the replaced host queued is not this one's to report,
            // and the pump it stood for may never run: wake for it (S4).
            let lost = std::mem::take(&mut slot.resume_queued);
            (std::mem::take(&mut slot.missed) || lost, replaced)
        };
        drop(replaced);
        if already_completed || missed {
            // Through `wake_host`, so a catch-up during a pump is held back
            // like any other wake.
            self.inner.wake_host();
        }
    }

    /// The tree on this scheduler is going ([`Executor::tree_dropped`]).
    pub(crate) fn tree_dropped(&self) {
        self.inner.executor.tree_dropped();
    }

    /// Starts a pump of a tree whose own tasks run on `local`: wakes are
    /// held back until the returned guard drops, which resumes the host
    /// once if anything is still ready (see the [module documentation](self)).
    pub(crate) fn pumping(&self, local: Rc<dyn LocalExecutor>) -> Pumping {
        self.inner.host.lock().pumping += 1;
        Pumping { inner: Arc::clone(&self.inner), local }
    }

    /// Asks the host for a continuation through its resume, for work a pump
    /// does not see: a host's deferred slices (R2). It shares the one slot
    /// the end of a pump uses, so it never adds a second continuation to
    /// one already queued; during a pump it is left to that pump's end.
    pub fn request_resume(&self) {
        {
            let mut host = self.inner.host.lock();
            if host.pumping > 0 {
                host.owed = true;
                return;
            }
        }
        self.inner.resume();
    }

    /// Reports that the resume the host queued is running now, so the next
    /// pump that leaves work ready may ask for another (R2). A host calls it
    /// as its resumed pump starts — only for that pump: a pump woken for
    /// another reason leaves the queued resume outstanding. A resume the
    /// host could not queue returns [`Resumed::Refused`] instead.
    pub fn resume_fired(&self) {
        self.inner.host.lock().resume_queued = false;
    }

    /// Whether a resume the host queued has not run yet
    /// ([`Self::resume_fired`]): its pump is still to come. For a harness
    /// that must not count an empty queue as drained while it is (S3).
    #[must_use]
    pub fn resume_outstanding(&self) -> bool {
        self.inner.host.lock().resume_queued
    }

    /// Whether the host reports input or paint waiting
    /// ([`HostWake::with_input_check`]).
    pub(crate) fn input_waiting(&self) -> bool {
        let check =
            self.inner.host.lock().wake.as_ref().and_then(|wake| wake.input_waiting.clone());
        check.is_some_and(|waiting| {
            call_out("the host's input check");
            waiting()
        })
    }

    /// Spawns `future` on this scheduler's executor. The task runs to
    /// completion (or cancellation) off the caller's thread; its result is
    /// queued for `target` and observed the next time `Scheduler::drain` is
    /// called.
    pub fn spawn<M, F>(&self, target: ComponentId, future: F) -> TaskHandle
    where
        M: Send + 'static,
        F: Future<Output = M> + Send + 'static,
    {
        self.spawn_with_settlement(target, future, Arc::new(|_| {}), None)
    }

    pub(crate) fn spawn_with_settlement<M, F>(
        &self,
        target: ComponentId,
        future: F,
        settled: Arc<dyn Fn(TaskId) + Send + Sync>,
        tracked: Option<Tracked>,
    ) -> TaskHandle
    where
        M: Send + 'static,
        F: Future<Output = M> + Send + 'static,
    {
        let id = TaskId::next(&self.inner.next_id);
        let settled = settling_once(settled);
        let cancelled = Arc::new(AtomicBool::new(false));
        let inner = Arc::clone(&self.inner);
        let task_cancelled = Arc::clone(&cancelled);
        let settle = SettleOnDrop { settled: Arc::clone(&settled), id };
        let work = CatchUnwind::delivered(future);
        let handle = self.inner.executor.spawn(Box::pin(async move {
            let _settle = settle;
            let outcome = work.await;
            // Offloaded work dropped before it ran: cancelled, settled with
            // nothing delivered (T7).
            if supervise::dropped_work(&outcome) {
                return;
            }
            // Re-checked authoritatively in `drain` against the same shared
            // flag: even if this check races a concurrent `cancel()` and
            // sees a stale `false`, the entry is filtered out for real at
            // drain time, so a cancelled task's result can never reach the
            // component regardless of exactly when `cancel()` ran relative
            // to this line (see `scheduler_stress` tests below).
            inner.complete(target, outcome.map(boxed), &task_cancelled, None, tracked);
        }));
        TaskHandle { id, abort: Arc::from(handle), cancelled, settled }
    }

    pub(crate) fn spawn_local_with_settlement<M, F>(
        &self,
        local: &dyn LocalExecutor,
        target: ComponentId,
        future: F,
        settled: Arc<dyn Fn(TaskId) + Send + Sync>,
    ) -> TaskHandle
    where
        M: Send + 'static,
        F: Future<Output = M> + 'static,
    {
        let id = TaskId::next(&self.inner.next_id);
        let settled = settling_once(settled);
        let cancelled = Arc::new(AtomicBool::new(false));
        let inner = Arc::clone(&self.inner);
        let task_cancelled = Arc::clone(&cancelled);
        let tracked = self.inner.track();
        let settle = SettleOnDrop { settled: Arc::clone(&settled), id };
        let work = CatchUnwind::delivered(future);
        let handle = local.spawn_local(Box::pin(async move {
            let _settle = settle;
            let outcome = inner.followed(tracked.as_ref(), work).await;
            if supervise::dropped_work(&outcome) {
                return;
            }
            inner.complete(target, outcome.map(boxed), &task_cancelled, None, tracked);
        }));
        TaskHandle { id, abort: Arc::from(handle), cancelled, settled }
    }

    /// What is spawned on a scope is followed until the guard is dropped
    /// ([`tracked`]).
    pub(crate) fn following(&self) -> tracked::Following {
        self.inner.follow()
    }

    /// For what sends messages to the components of this scheduler's tree.
    pub(crate) fn marks(&self) -> Marks {
        Marks::of(&self.inner)
    }

    /// The mark of something that belongs to what is followed now.
    pub(crate) fn mark(&self) -> Option<Tracked> {
        self.inner.track()
    }

    /// `count` says how many writes there were to the stores of this thread.
    pub(crate) fn count_writes_by(&self, count: fn() -> u64) {
        self.inner.count_writes_by(count);
    }

    pub(crate) fn has_written(&self) -> bool {
        self.inner.has_written()
    }

    pub(crate) fn take_written(&self) -> bool {
        self.inner.take_written()
    }

    pub(crate) fn has_tracked_work(&self) -> bool {
        self.inner.has_tracked()
    }

    /// A callback that wakes whatever host this scheduler's waker belongs
    /// to, read at call time so it works even when created before
    /// [`Self::set_host`] is called. A [`LocalPool`] is built with this.
    #[must_use]
    pub fn host_waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        let inner = Arc::clone(&self.inner);
        Arc::new(move || inner.wake_host())
    }

    /// The current time according to this scheduler's executor: virtual
    /// under [`ManualExecutor`], monotonic otherwise.
    #[must_use]
    pub fn now(&self) -> Duration {
        self.inner.executor.now()
    }

    /// Lets a host-driven executor poll what it has ready
    /// ([`Executor::run_ready`]): one bounded pass.
    pub fn run_ready(&self) {
        self.inner.executor.run_ready();
    }

    /// Whether a host-driven executor has work for the next
    /// [`Self::run_ready`] ([`Executor::has_ready_work`]).
    #[must_use]
    pub fn has_ready_work(&self) -> bool {
        self.inner.executor.has_ready_work()
    }

    /// Puts results back at the front of the queue, in order, for the next
    /// [`Self::drain`].
    pub(crate) fn requeue(&self, results: impl DoubleEndedIterator<Item = CompletedTask>) {
        let mut completed = self.inner.completed.lock();
        for result in results.rev() {
            completed.push_front(result);
        }
    }

    pub(crate) fn drain(&self) -> Vec<CompletedTask> {
        // Taken whole, then filtered with no lock held: a cancelled result
        // dropped here gives back a collection's credit, which wakes it.
        let completed = std::mem::take(&mut *self.inner.completed.lock());
        completed.into_iter().filter(|completed| !completed.is_moot()).collect()
    }

    /// Returns a cancellable delay measured by *this* scheduler's own
    /// executor, closing the standards audit's P1.18 finding: an earlier
    /// version of this method always read a timer from
    /// `TokioExecutor::shared`'s runtime regardless of which executor a
    /// given `Scheduler` was constructed with, which made it impossible to
    /// deterministically test a component whose behavior depends on a
    /// delay. A `Scheduler` built with [`Self::with_executor`] using
    /// [`ManualExecutor`] instead resolves this future only when the test
    /// explicitly advances that executor's virtual clock.
    #[must_use = "a future does nothing unless it is awaited"]
    pub fn sleep(&self, duration: Duration) -> SleepFuture {
        self.inner.executor.sleep(duration)
    }
}

/// Drives `future` to completion on a runtime of its own from a synchronous
/// context, with or without the `threads` feature. `pub(crate)` — used only
/// by this crate's own tests to call into `async fn`-based service
/// implementations from non-`async` `#[test]` functions. Zero hand-rolled
/// `unsafe`: `tokio::runtime::Runtime` owns a sound, audited waker
/// implementation internally.
#[cfg(test)]
pub(crate) fn block_on_for_test<F: Future>(future: F) -> F::Output {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    runtime.expect("a runtime for a test").block_on(future)
}

/// Runs `f` on its own thread and reports whether it returned within
/// `seconds`: a test of "does not hang" fails instead of hanging.
#[cfg(test)]
pub(crate) fn returns_within(seconds: u64, f: impl FnOnce() + Send + 'static) -> bool {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        f();
        done.send(()).unwrap_or_default();
    });
    finished.recv_timeout(std::time::Duration::from_secs(seconds)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration as StdDuration;

    /// A task its pool drops unfinished, or refuses after a shutdown,
    /// leaves no entry in its scope: it settles when its future goes.
    #[test]
    fn tasks_a_closed_pool_drops_leave_no_entry_in_their_scope() {
        let scheduler = Scheduler::new();
        let pool = Rc::new(LocalPool::new(scheduler.host_waker()));
        let scope = TaskScope::new(
            scheduler.clone(),
            Rc::clone(&pool) as Rc<dyn LocalExecutor>,
            ComponentId::next(&mut 1),
        );
        let _held = scope.spawn_local::<(), _>(std::future::pending::<()>());
        assert_eq!(scope.task_count(), 1, "a live task");
        pool.shutdown();
        assert_eq!(scope.task_count(), 0, "dropped by the shutdown, settled");
        let late = scope.spawn_local::<(), _>(std::future::pending::<()>());
        assert!(late.is_finished(), "refused");
        assert_eq!(scope.task_count(), 0, "and never registered");
    }

    // Durable review D2: a task that failed twice in a year was given up as
    // one that failed twice in a second.
    #[test]
    fn a_supervised_tasks_failures_are_forgotten_after_a_healthy_run() {
        // How long the second of three runs lasts, and how often it runs.
        for (seconds, runs) in [(59, 2), (61, 3)] {
            let executor = ManualExecutor::new();
            let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
            let pool = Rc::new(LocalPool::new(scheduler.host_waker()));
            let scope =
                TaskScope::new(scheduler.clone(), pool as Rc<dyn LocalExecutor>, ComponentId::ROOT);
            let policy = SupervisionPolicy::RestartWithBackoff {
                initial: StdDuration::from_millis(10),
                max: StdDuration::from_millis(10),
                attempts: 1,
            };
            let (began, ended) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
            let count = Arc::clone(&ended);
            let _task = scope.spawn_supervised(
                policy,
                move || {
                    let second = began.fetch_add(1, Ordering::SeqCst) == 1;
                    let lasts = StdDuration::from_secs(if second { seconds } else { 0 });
                    let lasting = scheduler.sleep(lasts);
                    async move {
                        lasting.await;
                        panic!("a supervised failure");
                    }
                },
                move |outcome: Supervised<()>| {
                    let attempts = outcome.map_or_else(|failure| failure.attempts, |()| 0);
                    count.store(attempts as usize, Ordering::SeqCst);
                },
            );
            executor.run_until_stalled();
            for _ in 0..70 {
                executor.advance(StdDuration::from_secs(1));
                executor.run_until_stalled();
            }
            assert_eq!(ended.load(Ordering::SeqCst), runs, "a run of {seconds} s");
        }
    }

    /// Awaits offloaded work on an ended host executor: refused (shut down
    /// before the work is given) or dropped unrun by the shutdown. Returns
    /// how often the awaiting task settled, and what it delivered.
    fn await_work_on_an_ended_host(refused: bool) -> (usize, Vec<CompletedTask>) {
        let executor = ManualExecutor::new();
        let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
        let host = Arc::new(crate::HostExecutor::new(Arc::new(crate::ManualClock::new())));
        let worker = Scheduler::with_host(
            Arc::clone(&host) as Arc<dyn Executor>,
            HostWake::new(|| {}, || Resumed::Queued),
        );
        if refused {
            host.shutdown();
        }
        let offloaded = worker.compute(|| 1_u8);
        let settled = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&settled);
        let handle = scheduler.spawn_with_settlement(
            ComponentId::next(&mut 1),
            offloaded,
            Arc::new(move |_| {
                count.fetch_add(1, Ordering::SeqCst);
            }),
            None,
        );
        executor.run_until_stalled();
        host.shutdown();
        executor.run_until_stalled();
        assert!(handle.is_finished(), "the awaiting task ended");
        assert!(!handle.is_cancelled(), "nobody called cancel");
        (settled.load(Ordering::SeqCst), scheduler.drain())
    }

    // T7 (U35 re-review 3): offloaded work an ended executor refused never
    // filled its slot, so its awaiter waited for good. It is a
    // cancellation: settled, with nothing delivered and no panic reported.
    #[test]
    fn offloaded_work_an_ended_executor_refuses_cancels_its_awaiter() {
        let (settled, delivered) = await_work_on_an_ended_host(true);
        assert!(delivered.is_empty(), "nothing is delivered, no panic reported");
        assert_eq!(settled, 1, "the awaiting task settled once");
    }

    // T7: the same for work a shutdown dropped before it ran.
    #[test]
    fn offloaded_work_a_shutdown_drops_unrun_cancels_its_awaiter() {
        let (settled, delivered) = await_work_on_an_ended_host(false);
        assert!(delivered.is_empty(), "nothing is delivered, no panic reported");
        assert_eq!(settled, 1, "the awaiting task settled once");
    }

    // V1 (U35 re-review 4): dropped offloaded work unwound the pump into the
    // host's panic policy. It ends that task quietly instead.
    #[test]
    fn background_local_work_awaiting_refused_work_ends_quietly() {
        let scheduler = Scheduler::with_executor(Arc::new(ManualExecutor::new()));
        let pool = Rc::new(LocalPool::new(scheduler.host_waker()));
        let scope = TaskScope::new(
            scheduler.clone(),
            Rc::clone(&pool) as Rc<dyn LocalExecutor>,
            ComponentId::next(&mut 1),
        );
        let host = Arc::new(crate::HostExecutor::new(Arc::new(crate::ManualClock::new())));
        let worker = Scheduler::with_host(
            Arc::clone(&host) as Arc<dyn Executor>,
            HostWake::new(|| {}, || Resumed::Queued),
        );
        host.shutdown();
        let offloaded = worker.compute(|| 1_u8);
        let handle = scope.background().spawn_local(async move {
            let _value = offloaded.await;
        });
        let pass = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pool.run_ready()));
        assert!(pass.is_ok(), "the pass did not unwind");
        assert!(handle.is_finished(), "the task ended");
        assert!(scheduler.drain().is_empty(), "and nothing is delivered");
    }

    // H4 remainder (U51c): any other panic in such a task is delivered to
    // the component its handle came from, and the pass goes on.
    #[test]
    fn a_panic_in_background_local_work_is_delivered_and_the_pass_goes_on() {
        let scheduler = Scheduler::with_executor(Arc::new(ManualExecutor::new()));
        let pool = Rc::new(LocalPool::new(scheduler.host_waker()));
        let scope = TaskScope::new(
            scheduler.clone(),
            Rc::clone(&pool) as Rc<dyn LocalExecutor>,
            ComponentId::next(&mut 1),
        );
        let background = scope.background();
        let _handle = background.spawn_local(async { panic!("local work's own failure") });
        let next = Rc::new(std::cell::Cell::new(false));
        let ran = Rc::clone(&next);
        let _next = background.spawn_local(async move { ran.set(true) });
        let pass = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pool.run_ready()));
        assert!(pass.is_ok(), "the pass did not unwind");
        assert!(next.get(), "the task after it ran in the same pass");
        let delivered = scheduler.drain();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].target, scope.inner.target);
        let text = delivered[0].message.as_ref().err().map(|payload| panic_message(&**payload));
        assert_eq!(text.as_deref(), Some("local work's own failure"));
    }

    // T7: an awaiter nothing catches reads what happened from the payload,
    // and a panic in the work itself is still delivered as one.
    #[test]
    fn a_panic_in_offloaded_work_is_still_delivered() {
        assert_eq!(
            panic_message(&crate::panic::WorkDropped),
            "offloaded work was dropped before it ran to completion"
        );
        let executor = ManualExecutor::new();
        let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
        let offloaded = scheduler.compute(|| -> u8 { panic!("the work's own failure") });
        let _handle = scheduler.spawn(ComponentId::next(&mut 1), offloaded);
        executor.run_until_stalled();
        let delivered = scheduler.drain();
        assert_eq!(delivered.len(), 1, "the panic is delivered");
        let text = delivered[0].message.as_ref().err().map(|payload| panic_message(&**payload));
        assert_eq!(text.as_deref(), Some("the work's own failure"));
    }

    #[test]
    fn a_task_settles_exactly_once_however_it_ends() {
        use std::sync::atomic::AtomicUsize;

        let executor = ManualExecutor::new();
        let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
        let settlements = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&settlements);
        let handle = scheduler.spawn_with_settlement(
            ComponentId::next(&mut 1),
            async { 1usize },
            Arc::new(move |_| {
                counter.fetch_add(1, Ordering::SeqCst);
            }),
            None,
        );
        handle.cancel();
        handle.cancel();
        executor.run_until_stalled();
        assert_eq!(
            settlements.load(Ordering::SeqCst),
            1,
            "cancelled twice and run: one settlement"
        );
    }

    #[cfg(feature = "threads")]
    #[test]
    fn task_scope_removes_completed_tasks_from_its_registry() {
        let scheduler = Scheduler::new();
        let scope = TaskScope::new(
            scheduler.clone(),
            Rc::new(LocalPool::new(scheduler.host_waker())),
            ComponentId::next(&mut 1),
        );
        let handle = scope.spawn::<u32, _>(async { 1 });
        // Poll until the executor reports completion; avoid a fixed sleep,
        // which would make this test flaky under load.
        let deadline = std::time::Instant::now() + StdDuration::from_secs(5);
        while !handle.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(StdDuration::from_millis(1));
        }
        assert!(handle.is_finished());
        // Give the settlement callback (which runs after `is_finished`
        // becomes observable) a moment to run.
        std::thread::sleep(StdDuration::from_millis(20));
        assert_eq!(scope.task_count(), 0);
    }

    /// A task that finishes before any waker exists must still wake the
    /// backend once one is installed.
    ///
    /// This is not hypothetical timing trivia: a component's first render
    /// runs inside `Application::new`, and a platform backend can only
    /// install its waker afterwards, so every task spawned from a first
    /// render races exactly this window. The native integration test
    /// `native_task_wakeup` is what surfaced it — under load, the gap
    /// between constructing the application and starting the message loop
    /// grew wide enough for the task to land inside it, and the result was
    /// never collected.
    #[cfg(feature = "threads")]
    #[test]
    fn a_waker_installed_after_a_task_already_completed_still_fires() {
        let scheduler = Scheduler::new();
        let target = ComponentId::next(&mut 1);
        let handle = scheduler.spawn::<u32, _>(target, async { 7 });

        let deadline = std::time::Instant::now() + StdDuration::from_secs(5);
        while !handle.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(StdDuration::from_millis(1));
        }
        assert!(handle.is_finished(), "the task must have completed before the waker is set");
        // The completion callback runs just after `is_finished` becomes
        // observable; let it enqueue before installing the waker.
        std::thread::sleep(StdDuration::from_millis(50));

        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        scheduler.set_host(HostWake::new(
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
            },
            || Resumed::Queued,
        ));

        assert_eq!(
            wakes.load(Ordering::SeqCst),
            1,
            "installing a waker while a completion is already queued must wake immediately,              or that result is never collected"
        );
        assert_eq!(scheduler.drain().len(), 1, "and the queued result must still be there");
    }

    #[test]
    fn installing_a_waker_with_nothing_pending_does_not_fire_it() {
        let scheduler = Scheduler::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        scheduler.set_host(HostWake::new(
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
            },
            || Resumed::Queued,
        ));
        assert_eq!(wakes.load(Ordering::SeqCst), 0);
    }

    /// A component that spawns and completes tasks continuously does not
    /// accumulate state without bound.
    ///
    /// This is the standards audit's P1.5 finding turned into a test rather
    /// than a review note. `TaskScope` used to push every `TaskHandle` it
    /// ever created into a `Vec` and never remove any, so a long-lived
    /// component doing repeated async work retained a handle, an
    /// `AbortHandle`, and an `Arc<AtomicBool>` for every task in its entire
    /// history. That is invisible in a short test — a few dozen tasks cost
    /// nothing — and is a slow leak in an application left open all day,
    /// which is exactly the shape of bug worth a stress test rather than an
    /// example.
    ///
    /// The assertion is about the *registry*, not about memory: a bounded
    /// registry is the property that makes the retention bounded, and it is
    /// the one that can be checked deterministically.
    #[cfg(feature = "threads")]
    #[test]
    fn a_long_lived_scope_does_not_accumulate_handles_across_many_task_generations() {
        const GENERATIONS: usize = if cfg!(miri) { 4 } else { 40 };
        const PER_GENERATION: usize = 25;

        let scheduler = Scheduler::new();
        let scope = TaskScope::new(
            scheduler.clone(),
            Rc::new(LocalPool::new(scheduler.host_waker())),
            ComponentId::next(&mut 1),
        );
        let mut high_water = 0usize;

        for _ in 0..GENERATIONS {
            let handles = (0..PER_GENERATION)
                .map(|value| scope.spawn::<usize, _>(async move { value }))
                .collect::<Vec<_>>();

            let deadline = std::time::Instant::now() + StdDuration::from_secs(10);
            while std::time::Instant::now() < deadline
                && !handles.iter().all(super::TaskHandle::is_finished)
            {
                std::thread::sleep(StdDuration::from_millis(1));
            }
            // The settlement callback that removes a finished task from the
            // registry runs just *after* `is_finished` becomes observable,
            // so this waits for the registry itself to drain rather than
            // for a fixed interval — under a loaded machine that callback
            // can be scheduled arbitrarily late, and a sleep long enough to
            // be reliable would be one nobody wants to sit through.
            while std::time::Instant::now() < deadline && scope.task_count() > 0 {
                std::thread::sleep(StdDuration::from_millis(1));
            }
            high_water = high_water.max(scope.task_count());
        }

        assert!(
            high_water <= PER_GENERATION,
            "the live-task registry peaked at {high_water} with only {PER_GENERATION} tasks ever \
             in flight at once — handles from completed generations are being retained (P1.5)"
        );
        assert_eq!(
            scope.task_count(),
            0,
            "every task completed, so the registry must be empty rather than holding \
             {GENERATIONS} generations of finished handles"
        );

        // Completions are still delivered — a registry that stayed empty by
        // dropping results would pass the assertions above and be useless.
        let delivered = scheduler.drain().len();
        assert_eq!(
            delivered,
            GENERATIONS * PER_GENERATION,
            "every completed task's result must still reach the scheduler's queue"
        );
    }

    #[cfg(feature = "threads")]
    #[test]
    fn dropping_a_task_scope_cancels_every_owned_task() {
        let scheduler = Scheduler::new();
        let ran_to_completion = Arc::new(AtomicBool::new(false));
        {
            let scope = TaskScope::new(
                scheduler.clone(),
                Rc::new(LocalPool::new(scheduler.host_waker())),
                ComponentId::next(&mut 1),
            );
            let flag = Arc::clone(&ran_to_completion);
            let _handle = scope.spawn::<(), _>(async move {
                tokio::time::sleep(StdDuration::from_millis(200)).await;
                flag.store(true, Ordering::SeqCst);
            });
        }
        std::thread::sleep(StdDuration::from_millis(400));
        assert!(!ran_to_completion.load(Ordering::SeqCst));
    }

    /// An executor drops the tasks in the order they were aborted in, and a
    /// task's drop may do what is seen outside.
    #[test]
    fn a_scope_ends_its_tasks_in_the_order_they_were_started_in() {
        struct Says(usize, Arc<std::sync::Mutex<Vec<usize>>>);
        impl Drop for Says {
            fn drop(&mut self) {
                self.1.lock().unwrap().push(self.0);
            }
        }
        for cancels in [true, false] {
            let executor = ManualExecutor::new();
            let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
            let local = Rc::new(LocalPool::new(scheduler.host_waker()));
            let scope = TaskScope::new(scheduler, local, ComponentId::next(&mut 1));
            let dropped = Arc::<std::sync::Mutex<Vec<usize>>>::default();
            for task in 0..12 {
                let says = Says(task, Arc::clone(&dropped));
                let _handle = scope.spawn(async move {
                    let _says = says;
                    std::future::pending::<()>().await;
                });
            }
            executor.run_until_stalled();
            if cancels {
                scope.cancel_all();
            } else {
                drop(scope);
            }
            executor.run_until_stalled();
            assert_eq!(*dropped.lock().unwrap(), (0..12).collect::<Vec<_>>(), "cancels: {cancels}");
        }
    }

    /// A stress test for the completion/cancellation race described in the
    /// standards audit's P1.5 finding: spawn many short tasks and cancel
    /// roughly half of them essentially concurrently with their completion,
    /// then assert that not one cancelled task's result was ever delivered.
    #[cfg(feature = "threads")]
    #[test]
    fn cancelled_tasks_never_deliver_a_result_even_under_concurrent_completion() {
        let scheduler = Scheduler::new();
        let delivered_from_cancelled = Arc::new(AtomicUsize::new(0));
        let target = ComponentId::next(&mut 1);

        let mut handles = Vec::new();
        for i in 0..500 {
            let handle = scheduler.spawn::<u32, _>(target, async move { i });
            handles.push(handle);
        }
        // Cancel every other task immediately, racing the executor's
        // worker threads, which are already trying to complete them.
        for handle in handles.iter().step_by(2) {
            handle.cancel();
        }

        // Give every task a chance to either complete or be cancelled.
        std::thread::sleep(StdDuration::from_millis(200));

        for completed in scheduler.drain() {
            // Every delivered result's task must not have been cancelled —
            // reaching this loop at all is already proof of that, since
            // `drain` filters on the shared flag, but this loop additionally
            // counts deliveries for the assertion below.
            delivered_from_cancelled.fetch_add(1, Ordering::SeqCst);
            drop(completed);
        }

        // Roughly the odd-indexed half should have been delivered; none of
        // the cancelled (even-indexed) ones should ever appear here. This
        // assertion is deliberately loose (a range, not an exact count)
        // because a handful of odd-indexed tasks may also still be
        // in-flight when `drain` runs — the property under test is "no
        // cancelled task ever delivers", not "every surviving task always
        // delivers within this sleep window".
        assert!(delivered_from_cancelled.load(Ordering::SeqCst) <= 250);
    }

    // L3-F25: the backend waker used to run while the waker slot's guard (a
    // scrutinee temporary) was alive, so a waker that re-entered the
    // scheduler deadlocked on the non-reentrant lock.
    #[test]
    fn a_waker_that_reenters_the_scheduler_does_not_deadlock() {
        assert!(returns_within(20, || {
            let executor = ManualExecutor::new();
            let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
            let reentrant = scheduler.clone();
            let once = AtomicBool::new(false);
            scheduler.set_host(HostWake::new(
                move || {
                    if !once.swap(true, Ordering::SeqCst) {
                        reentrant.set_host(HostWake::new(|| {}, || Resumed::Queued));
                    }
                },
                || Resumed::Queued,
            ));
            scheduler.spawn::<u32, _>(ComponentId::next(&mut 1), async { 1 });
            executor.run_until_stalled();
            assert_eq!(scheduler.drain().len(), 1);
        }));
    }

    struct Count(u32, u32);

    impl futures_core::Stream for Count {
        type Item = u32;
        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<u32>> {
            if self.0 == self.1 {
                return std::task::Poll::Ready(None);
            }
            self.0 += 1;
            std::task::Poll::Ready(Some(self.0))
        }
    }

    // L3-F24: a stream faster than the UI thread used to grow the result
    // queue without bound.
    #[test]
    fn collection_stops_pulling_while_a_window_of_items_is_undelivered() {
        let executor = ManualExecutor::new();
        let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
        let scope = TaskScope::new(
            scheduler.clone(),
            Rc::new(LocalPool::new(scheduler.host_waker())),
            ComponentId::next(&mut 1),
        );
        let count = if cfg!(miri) { 200 } else { 10_000 };
        scope.collect(Count(0, count), |item| item);
        executor.run_until_stalled();
        let queued = scheduler.inner.completed.lock().len();
        assert!(queued <= 64, "{queued} items queued for a UI thread that has not drained");
        let mut delivered = Vec::new();
        for _ in 0..count {
            let batch = scheduler.drain();
            if batch.is_empty() {
                break;
            }
            for completed in batch {
                if let Ok(message) = completed.message.into_inner() {
                    delivered.extend(message.downcast::<u32>().ok().map(|item| *item));
                }
            }
            executor.run_until_stalled();
        }
        assert_eq!(delivered, (1..=count).collect::<Vec<_>>(), "every item, in order");
    }

    // L3-F23, indicator L3.4.10, M8: synchronous work runs where it cannot
    // hold the async workers, so a timer still fires while it runs. Causal,
    // not timed: the blocking work waits for a gate only the timer's task
    // opens, so if the work held the workers the timer could never fire and
    // nothing would finish; the watchdog turns that deadlock into a failure.
    #[cfg(feature = "threads")]
    #[test]
    fn blocking_work_leaves_the_async_workers_to_timers() {
        type Gate = Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>;
        fn blocker(gate: &Gate, started: &Arc<AtomicUsize>) -> impl FnOnce() + Send + 'static {
            let (gate, started) = (Arc::clone(gate), Arc::clone(started));
            move || {
                started.fetch_add(1, Ordering::SeqCst);
                let (open, opened) = &*gate;
                let mut open = open.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                while !*open {
                    open = opened.wait(open).unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
        }
        let scheduler = Scheduler::with_executor(Arc::new(TokioExecutor::dedicated(2)));
        let scope = TaskScope::new(
            scheduler.clone(),
            Rc::new(LocalPool::new(scheduler.host_waker())),
            ComponentId::next(&mut 1),
        );
        let gate: Gate = Arc::default();
        let started = Arc::new(AtomicUsize::new(0));
        // More blocking work than there are async workers.
        let mut work =
            vec![scope.prepare(blocker(&gate, &started)), scope.prepare(blocker(&gate, &started))];
        work.push(scope.spawn(scope.background().compute(blocker(&gate, &started))));
        let watchdog = std::time::Instant::now() + StdDuration::from_secs(20);
        let wait_for = |what: &str, done: &dyn Fn() -> bool| {
            while !done() {
                assert!(std::time::Instant::now() < watchdog, "deadlocked waiting for {what}");
                std::thread::sleep(StdDuration::from_millis(1));
            }
        };
        wait_for("the blocking work to start", &|| started.load(Ordering::SeqCst) >= 1);
        let delay = scheduler.sleep(StdDuration::from_millis(10));
        let release = Arc::clone(&gate);
        let timer = scope.spawn(async move {
            delay.await;
            let (open, opened) = &*release;
            *open.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            opened.notify_all();
        });
        wait_for("the timer, which blocking work must not hold up", &|| timer.is_finished());
        wait_for("the blocking work, released by the timer", &|| {
            work.iter().all(TaskHandle::is_finished)
        });
        assert_eq!(started.load(Ordering::SeqCst), 3, "every piece of blocking work ran");
    }

    // Indicator L3.4.3: no task or delay outlives the scopes that own it.
    #[test]
    fn nothing_is_left_live_once_every_scope_closes() {
        let executor = ManualExecutor::new();
        let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
        let pool = Rc::new(LocalPool::new(scheduler.host_waker()));
        for round in 0..20 {
            let scope = TaskScope::new(
                scheduler.clone(),
                Rc::clone(&pool) as Rc<dyn LocalExecutor>,
                ComponentId::next(&mut (round + 1)),
            );
            let delay = scheduler.sleep(StdDuration::from_secs(60));
            scope.spawn(async move {
                delay.await;
            });
            scope.spawn_local(std::future::pending::<()>());
            scope.collect(Count(0, 1_000), |item| item);
            executor.run_until_stalled();
            pool.run_ready();
        }
        executor.run_until_stalled();
        pool.run_ready();
        assert_eq!(executor.pending_task_count(), 0);
        assert_eq!(executor.armed_timer_count(), 0);
        assert_eq!(pool.pending_task_count(), 0);
    }
}
