//! The run queue every executor this crate drives shares: [`super::LocalPool`],
//! [`super::HostExecutor`], and [`super::ManualExecutor`].
//!
//! The three used to carry their own copy of one loop, which swept every
//! task and repeated the sweep until one made no progress. A task that
//! wakes itself — the `yield_now` idiom, an always-ready stream — counted as
//! progress on every sweep, so one call never returned and the UI thread
//! never got back to its message loop (L3-F22, L3-RP2). The sweep also
//! visited every task, ready or not.
//!
//! Here a waker queues its task's id once, and [`RunQueue::run_pass`] polls
//! the ids queued when it began, each once, in the order they were woken.
//! A task woken during the pass — itself, by another, or newly spawned — is
//! queued for the next pass, and its waker has already told the host to
//! come back, so the host's loop runs in between: input, paint, and close
//! are handled whatever a task does, short of never returning from `poll`.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
#[cfg(not(all(test, loom)))]
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::task::{Context, Wake, Waker};

#[cfg(all(test, loom))]
use loom::sync::atomic::{AtomicBool, AtomicU64};

use super::ExecutorHandle;
use crate::lock::{Lock, call_out};
use crate::panic::Kept;

/// The callback that tells a host to call the executor again.
pub(super) type HostWake = Arc<dyn Fn() + Send + Sync>;

/// How many rounds one [`RunQueue::drop_aborted`] makes. A tree that goes
/// waits for them, so fewer than a run until stalled may make.
const DROP_ROUNDS: usize = 100_000;

/// One task's flags, shared by its slot, its wakers, and its handle.
#[derive(Default)]
struct TaskState {
    /// Its id is in the woken queue.
    queued: AtomicBool,
    finished: AtomicBool,
    aborted: AtomicBool,
}

impl TaskState {
    /// Ends a task its queue closed over: aborted, so its handle reads as
    /// finished, and marked queued, so a later waker or abort does not
    /// queue its id again. A wake racing the close, or a pass on another
    /// thread clearing the flag, may still queue a stale id: no pass finds
    /// a task for it, and a closed queue reports no ready work (T5).
    fn end(&self) {
        self.queued.store(true, Ordering::Release);
        self.aborted.store(true, Ordering::Release);
    }
}

/// What a waker reaches: the ids woken since the last pass, and the host.
#[derive(Default)]
struct Woken {
    ids: Lock<VecDeque<u64>>,
    wake_host: Lock<Option<HostWake>>,
}

impl Woken {
    /// Queues `id` for the next pass, once however often it is woken, and
    /// tells the host.
    fn schedule(&self, id: u64, state: &TaskState) {
        if !state.queued.swap(true, Ordering::AcqRel) {
            self.ids.lock().push_back(id);
            self.wake_host();
        }
    }

    fn wake_host(&self) {
        let wake = self.wake_host.lock().clone();
        if let Some(wake) = wake {
            call_out("the host's wake");
            wake();
        }
    }
}

struct TaskWaker {
    id: u64,
    state: Arc<TaskState>,
    woken: Arc<Woken>,
}

impl Wake for TaskWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.schedule(self.id, &self.state);
    }
}

struct Handle {
    id: u64,
    state: Arc<TaskState>,
    woken: Arc<Woken>,
}

impl ExecutorHandle for Handle {
    fn abort(&self) {
        self.state.aborted.store(true, Ordering::Release);
        // Queued so the next pass drops the future, and the host told so
        // that pass happens promptly rather than at the next unrelated input.
        self.woken.schedule(self.id, &self.state);
    }
    fn is_finished(&self) -> bool {
        self.state.finished.load(Ordering::Acquire) || self.state.aborted.load(Ordering::Acquire)
    }
}

struct Slot<F: ?Sized> {
    /// `None` while the task is being polled.
    future: Option<Kept<Pin<Box<F>>>>,
    state: Arc<TaskState>,
    /// A pass dequeued the task while another pass (nested, or on another
    /// thread) was polling it: whoever puts the future back queues it
    /// again, or that wake would be lost (M1).
    repoll: bool,
}

/// The tasks, and whether the queue was closed: under one lock, so a
/// spawn either lands before the close takes them all or sees it closed.
struct Tasks<F: ?Sized> {
    slots: HashMap<u64, Slot<F>>,
    closed: bool,
}

impl<F: ?Sized> Default for Tasks<F> {
    fn default() -> Self {
        Self { slots: HashMap::new(), closed: false }
    }
}

/// Tasks of future type `F` (`dyn Future + Send` for a thread-safe executor,
/// `dyn Future` for a thread's own pool), polled a bounded pass at a time.
pub(super) struct RunQueue<F: ?Sized> {
    tasks: Lock<Tasks<F>>,
    next_id: AtomicU64,
    woken: Arc<Woken>,
}

impl<F: ?Sized + Future<Output = ()>> RunQueue<F> {
    pub(super) fn new(wake_host: Option<HostWake>) -> Self {
        let woken = Woken { ids: Lock::default(), wake_host: Lock::new(wake_host) };
        Self { tasks: Lock::default(), next_id: AtomicU64::new(0), woken: Arc::new(woken) }
    }

    /// Replaces the host's wake. The wake it replaces is dropped with no
    /// lock held: its captures may reach the scheduler (L1).
    pub(super) fn set_wake(&self, wake: HostWake) {
        let replaced = self.woken.wake_host.lock().replace(wake);
        drop(replaced);
    }

    /// Tells the host to call again (a delay was armed).
    pub(super) fn wake_host(&self) {
        self.woken.wake_host();
    }

    /// Adds `future`, queued for the next pass, and tells the host. On a
    /// closed queue ([`Self::close`]) the future is dropped at once, with
    /// no lock held, and its handle reads as finished: work given after
    /// the end is over, never held where nothing polls it.
    pub(super) fn spawn(&self, future: Pin<Box<F>>) -> Box<dyn ExecutorHandle> {
        let future = Kept::new("a task", future);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let state = Arc::new(TaskState::default());
        let handle =
            Box::new(Handle { id, state: Arc::clone(&state), woken: Arc::clone(&self.woken) });
        let mut tasks = self.tasks.lock();
        if tasks.closed {
            drop(tasks);
            state.end();
            drop(future);
            return handle;
        }
        tasks
            .slots
            .insert(id, Slot { future: Some(future), state: Arc::clone(&state), repoll: false });
        drop(tasks);
        self.woken.schedule(id, &state);
        handle
    }

    /// Polls each task that was queued when the pass began, once, in the
    /// order they were woken, and drops the aborted ones. Returns whether
    /// it polled or dropped anything.
    ///
    /// A poll that panics ends its task as finished, puts the tasks after
    /// it back at the front of the queue and tells the host, all from
    /// [`Pass`]'s drop, so no exit from the pass strands a task (H4).
    pub(super) fn run_pass(&self) -> bool {
        let mut pass =
            Pass { queue: self, batch: std::mem::take(&mut *self.woken.ids.lock()), polling: None };
        let mut progressed = false;
        while let Some(id) = pass.batch.pop_front() {
            let taken = {
                let mut tasks = self.tasks.lock();
                let Some(slot) = tasks.slots.get_mut(&id) else { continue };
                if let Some(future) = slot.future.take() {
                    Some((future, Arc::clone(&slot.state)))
                } else {
                    // Being polled by another pass: it queues the task again
                    // when it puts the future back. A read-modify-write, not
                    // a store (R9): a store would overwrite a concurrent
                    // wake's `swap(true)` without acquiring it, and the
                    // repoll that follows would have no happens-before edge
                    // with what that wake published. AcqRel orders both
                    // ways, as the clear before a poll below does.
                    slot.state.queued.swap(false, Ordering::AcqRel);
                    slot.repoll = true;
                    None
                }
            };
            let Some((mut future, state)) = taken else { continue };
            // Cleared before the poll, so a wake during it queues the task
            // for the next pass; a read-modify-write, so this pass sees what
            // a wake that found the flag still set had published.
            state.queued.swap(false, Ordering::AcqRel);
            progressed = true;
            pass.polling = Some((id, Arc::clone(&state)));
            let done = state.aborted.load(Ordering::Acquire) || {
                let waker = Waker::from(Arc::new(TaskWaker {
                    id,
                    state: Arc::clone(&state),
                    woken: Arc::clone(&self.woken),
                }));
                call_out("a task's poll");
                future.as_mut().poll(&mut Context::from_waker(&waker)).is_ready()
            };
            let mut tasks = self.tasks.lock();
            let mut requeue = false;
            let dropped = if done {
                state.finished.store(true, Ordering::Release);
                tasks.slots.remove(&id);
                Some(future)
            } else if let Some(slot) = tasks.slots.get_mut(&id) {
                slot.future = Some(future);
                requeue = std::mem::take(&mut slot.repoll);
                None
            } else {
                // Cleared while it was being polled.
                Some(future)
            };
            // Dropped with no lock held: a future's drop may reach the
            // executor (a delay it holds disarms itself). A drop that panics
            // is said and stops there ([`Kept`]).
            drop(tasks);
            drop(dropped);
            pass.polling = None;
            if requeue {
                self.woken.schedule(id, &state);
            }
        }
        progressed
    }

    /// Drops the aborted tasks, as the next pass would, and polls none. One
    /// that is being polled is left to who polls it.
    ///
    /// In the order the tasks were started in: a drop may wake others, which
    /// then run in it. After [`DROP_ROUNDS`] rounds of drops that start and
    /// abort further tasks it gives up, and says so in the error log: a
    /// destructor calls it, so it does not panic. What is left then stays, as
    /// if nobody had come for it.
    pub(super) fn drop_aborted(&self) {
        for _ in 0..DROP_ROUNDS {
            let mut aborted: Vec<_> = self
                .tasks
                .lock()
                .slots
                .extract_if(|_, slot| {
                    slot.future.is_some() && slot.state.aborted.load(Ordering::Acquire)
                })
                .collect();
            if aborted.is_empty() {
                return;
            }
            aborted.sort_unstable_by_key(|(id, _)| *id);
            // With no lock held, as in a pass: a task's drop may start
            // another one, and abort it.
            for (_, slot) in aborted {
                slot.state.finished.store(true, Ordering::Release);
                drop(slot);
            }
        }
        crate::log::error(&format!(
            "rustnative-core: after {DROP_ROUNDS} rounds the drops of a tree's tasks still start and abort others, which stay"
        ));
    }

    /// Whether a task is queued for the next pass. Never on a closed queue,
    /// whatever stale id a racing wake queued (T5). Locks in `close`'s
    /// order: tasks, then ids.
    pub(super) fn has_ready_work(&self) -> bool {
        !self.tasks.lock().closed && !self.woken.ids.lock().is_empty()
    }

    /// Tasks spawned and not yet finished or dropped.
    pub(super) fn len(&self) -> usize {
        self.tasks.lock().slots.len()
    }

    /// Closes the queue for good and drops every task, as aborted. The
    /// closed state is set under the tasks lock, before any task is
    /// dropped: a spawn from a task's drop, or one racing on another
    /// thread, either landed before and is dropped here, or sees the queue
    /// closed and is dropped at once ([`Self::spawn`]). The ids are cleared
    /// under the same lock (L4). Nothing reuses a queue after this: both
    /// callers are shutdowns. The tasks are dropped in the order they were
    /// started in.
    pub(super) fn close(&self) {
        let mut tasks = self.tasks.lock();
        tasks.closed = true;
        let mut taken: Vec<_> = tasks.slots.drain().collect();
        taken.sort_unstable_by_key(|(id, _)| *id);
        // Ended under the lock, before the ids are cleared, so a waker
        // after this queues nothing.
        for (_, slot) in &taken {
            slot.state.end();
        }
        self.woken.ids.lock().clear();
        drop(tasks);
        drop(taken);
    }
}

/// One pass's unpolled ids and the task it is polling. Dropped normally it
/// holds nothing; dropped by a panic out of a poll, it finishes the task
/// that panicked, puts the rest back at the front of the queue and tells
/// the host (H4).
struct Pass<'a, F: ?Sized + Future<Output = ()>> {
    queue: &'a RunQueue<F>,
    batch: VecDeque<u64>,
    polling: Option<(u64, Arc<TaskState>)>,
}

impl<F: ?Sized + Future<Output = ()>> Drop for Pass<'_, F> {
    fn drop(&mut self) {
        let polling = self.polling.take();
        let rest = std::mem::take(&mut self.batch);
        if polling.is_none() && rest.is_empty() {
            return;
        }
        // The panicking task's future went with the unwind; its slot goes
        // here, and it ends as finished.
        let slot = polling.and_then(|(id, state)| {
            state.finished.store(true, Ordering::Release);
            self.queue.tasks.lock().slots.remove(&id)
        });
        if !rest.is_empty() {
            let mut ids = self.queue.woken.ids.lock();
            for id in rest.into_iter().rev() {
                ids.push_front(id);
            }
        }
        drop(slot);
        self.queue.woken.wake_host();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::task::Poll;

    /// Counts its drops.
    struct Dropped(Arc<AtomicUsize>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    type SendQueue = RunQueue<dyn Future<Output = ()> + Send>;

    /// A future that holds `guard` and never finishes.
    fn holding(guard: impl Send + 'static) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        })
    }

    /// A closed queue takes no more work: a spawn is dropped at once, its
    /// handle reads as finished, and neither it nor an abort queues an id.
    #[test]
    fn a_spawn_on_a_closed_queue_is_dropped_at_once_and_reads_finished() {
        let queue = SendQueue::new(None);
        queue.close();
        let drops = Arc::new(AtomicUsize::new(0));
        let handle = queue.spawn(holding(Dropped(Arc::clone(&drops))));
        assert_eq!(drops.load(Ordering::SeqCst), 1, "dropped at once");
        assert!(handle.is_finished(), "and over");
        handle.abort();
        assert_eq!(queue.len(), 0, "never in the map");
        assert!(!queue.has_ready_work(), "nothing queued for a pass");
    }

    /// A task whose drop spawns on the queue that is closing: the spawn
    /// sees the queue closed and is dropped too.
    #[test]
    fn a_spawn_from_a_task_the_close_drops_is_dropped_too() {
        struct SpawnOnDrop(Arc<SendQueue>, Arc<AtomicUsize>);
        impl Drop for SpawnOnDrop {
            fn drop(&mut self) {
                let handle = self.0.spawn(holding(Dropped(Arc::clone(&self.1))));
                assert!(handle.is_finished(), "a spawn during the close reads finished");
            }
        }
        let queue = Arc::new(SendQueue::new(None));
        let drops = Arc::new(AtomicUsize::new(0));
        queue.spawn(holding(SpawnOnDrop(Arc::clone(&queue), Arc::clone(&drops))));
        queue.close();
        assert_eq!(drops.load(Ordering::SeqCst), 1, "the late spawn was dropped");
        assert_eq!(queue.len(), 0, "and never held");
    }

    /// Spawns racing a close on another thread: each is dropped, by the
    /// close or at once, and none is left in the map.
    #[test]
    fn spawns_racing_a_close_are_all_dropped() {
        let queue = Arc::new(SendQueue::new(None));
        let drops = Arc::new(AtomicUsize::new(0));
        let closed = Arc::new(AtomicBool::new(false));
        let (started, ready) = std::sync::mpsc::channel();
        let spawner = {
            let queue = Arc::clone(&queue);
            let drops = Arc::clone(&drops);
            let closed = Arc::clone(&closed);
            std::thread::spawn(move || {
                // Spawns until the close is seen, and 100 more: some land
                // before it, some race it, and some surely come after.
                let mut spawned = 0_usize;
                let mut after = 0;
                while after < 100 {
                    if spawned == 100 {
                        let _sent = started.send(());
                    }
                    drop(queue.spawn(holding(Dropped(Arc::clone(&drops)))));
                    spawned += 1;
                    if closed.load(Ordering::SeqCst) {
                        after += 1;
                    }
                }
                spawned
            })
        };
        ready.recv().expect("the spawner started");
        queue.close();
        closed.store(true, Ordering::SeqCst);
        let made = spawner.join().expect("the spawner finished");
        assert_eq!(drops.load(Ordering::SeqCst), made, "every spawn was dropped");
        assert_eq!(queue.len(), 0);
    }

    /// Wakes itself on every poll and never finishes: `yield_now` forever.
    struct Spin(Arc<AtomicUsize>);

    impl Future for Spin {
        type Output = ();
        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }

    // L3-F22, L3-RP2, indicator L3.4.13.
    #[test]
    fn a_pass_polls_a_self_waking_task_once_and_returns() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let queue = RunQueue::<dyn Future<Output = ()> + Send>::new(Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })));
        let polls = Arc::new(AtomicUsize::new(0));
        queue.spawn(Box::pin(Spin(Arc::clone(&polls))));
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        queue.spawn(Box::pin(async move { flag.store(true, Ordering::SeqCst) }));
        assert!(queue.run_pass());
        assert_eq!(polls.load(Ordering::SeqCst), 1, "polled once in the pass");
        assert!(done.load(Ordering::SeqCst), "its neighbour still ran");
        assert!(queue.has_ready_work(), "it is queued for the next pass");
        assert_eq!(wakes.load(Ordering::SeqCst), 3, "two spawns, then the self-wake");
        queue.run_pass();
        assert_eq!(polls.load(Ordering::SeqCst), 2);
    }

    // Spawned 0..4, woken again in the order 3, 1, 2, 0: the second pass
    // runs them in that order, not in spawn order.
    #[test]
    fn tasks_run_in_the_order_they_were_woken() {
        let queue = RunQueue::<dyn Future<Output = ()> + Send>::new(None);
        let order = Arc::new(Lock::new(Vec::new()));
        let wakers = Arc::new(Lock::new(vec![None; 4]));
        for id in 0..4 {
            let order = Arc::clone(&order);
            let wakers = Arc::clone(&wakers);
            let mut polled = false;
            queue.spawn(Box::pin(std::future::poll_fn(move |cx| {
                if polled {
                    order.lock().push(id);
                    return Poll::Ready(());
                }
                polled = true;
                wakers.lock()[id] = Some(cx.waker().clone());
                Poll::Pending
            })));
        }
        queue.run_pass();
        assert!(order.lock().is_empty());
        let taken: Vec<Option<Waker>> = std::mem::take(&mut *wakers.lock());
        for id in [3, 1, 2, 0] {
            if let Some(waker) = &taken[id] {
                waker.wake_by_ref();
            }
        }
        queue.run_pass();
        assert_eq!(*order.lock(), [3, 1, 2, 0]);
        assert_eq!(queue.len(), 0);
    }

    // H4 (U35 review): a panic out of one poll used to drop the pass's
    // batch, leaving every task after it flagged as queued and in no queue,
    // and the panicking task's slot in the map for good.
    #[test]
    fn a_panicking_task_ends_finished_and_its_neighbours_stay_queued() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let queue = RunQueue::<dyn Future<Output = ()> + Send>::new(Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })));
        let panicking = queue.spawn(Box::pin(async { panic!("a task's own failure") }));
        let ran = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&ran);
        queue.spawn(Box::pin(async move {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        let before = wakes.load(Ordering::SeqCst);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| queue.run_pass()));
        assert!(outcome.is_err(), "the panic reaches whoever ran the pass");
        assert!(panicking.is_finished(), "the panicking task ended as finished");
        assert!(wakes.load(Ordering::SeqCst) > before, "the host was told");
        assert!(queue.has_ready_work(), "its neighbour is still queued");
        queue.run_pass();
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert_eq!(queue.len(), 0, "no slot is left behind");
    }

    // M1 (U35 review): a task that wakes itself and runs a pass from its own
    // poll found its future out, was skipped, and kept its flag set with no
    // id queued: no wake could reach it again.
    #[test]
    fn a_nested_pass_loses_no_wake() {
        let queue = Arc::new(RunQueue::<dyn Future<Output = ()> + Send>::new(None));
        let nested = Arc::clone(&queue);
        let polls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&polls);
        queue.spawn(Box::pin(std::future::poll_fn(move |cx| {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                cx.waker().wake_by_ref();
                nested.run_pass();
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })));
        queue.run_pass();
        assert!(queue.has_ready_work(), "the wake survived the nested pass");
        queue.run_pass();
        assert_eq!(polls.load(Ordering::SeqCst), 2);
        assert_eq!(queue.len(), 0);
    }

    // M1, staged so the race happens every run: thread A's pass is polling
    // the task, which wakes itself and then holds its poll open while
    // thread B runs a pass. B's batch has the task, whose future is out, so
    // B leaves it for A, which must queue it again when it puts the future
    // back. A lost wake leaves the task unfinished after A's next pass.
    #[test]
    fn two_threads_running_passes_lose_no_wake() {
        let queue = Arc::new(RunQueue::<dyn Future<Output = ()> + Send>::new(None));
        let (polling, in_poll) = std::sync::mpsc::channel::<()>();
        let (passed, other_passed) = std::sync::mpsc::channel::<()>();
        let mut polls = 0;
        queue.spawn(Box::pin(std::future::poll_fn(move |cx| {
            polls += 1;
            if polls > 1 {
                return Poll::Ready(());
            }
            cx.waker().wake_by_ref();
            let _told = polling.send(());
            // Bounded: a broken handshake fails below rather than hanging.
            let _waited = other_passed.recv_timeout(std::time::Duration::from_secs(20));
            Poll::Pending
        })));
        let other = {
            let queue = Arc::clone(&queue);
            std::thread::spawn(move || {
                in_poll.recv().expect("thread A polled the task");
                queue.run_pass();
                passed.send(()).expect("thread A waits for this pass");
            })
        };
        queue.run_pass();
        other.join().expect("thread B's pass");
        queue.run_pass();
        assert_eq!(queue.len(), 0, "a task lost its wake to the other thread's pass");
    }

    // T5 (U35 re-review 3): a wake racing a close could queue a stale id,
    // and the closed queue then reported ready work until a pass skipped it.
    #[test]
    fn a_closed_queue_reports_no_ready_work_for_a_stale_id() {
        let queue = RunQueue::<dyn Future<Output = ()> + Send>::new(None);
        queue.close();
        // What a wake that raced the close leaves behind.
        queue.woken.ids.lock().push_back(7);
        assert!(!queue.has_ready_work(), "a closed queue has no ready work");
        assert!(!queue.run_pass(), "and a pass finds no task for the id");
    }
}
