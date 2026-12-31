//! The scheduler's code that several threads run at once, in every order its
//! threads can be switched in and with every value a read may see (loom,
//! Task 3.5). It is the scheduler's own code, not a copy: with `--cfg loom`
//! [`crate::lock::Lock`] and the scheduler's atomics are loom's.
//!
//! `tools/gate/loom.sh` runs these and nothing else: any other test of the
//! crate would use loom's types outside a model.
//!
//! Some orderings weaker than `SeqCst` no model can turn red, as something
//! else does their work. `Gated`'s second look at `suspended` is under the
//! lock that both writes are under, and a first look that finds `true` leads
//! to it. `TaskScope::is_suspended` is asked on the one thread that writes the
//! flag, as a scope is not `Send`. Where a result is queued or delivered, or a
//! local task begins, nothing is read by way of `cancelled`, and a cancel that
//! came before is seen in any ordering. A counter of ids is `Relaxed`: a
//! read-modify-write gives each caller a number of its own, and nothing is read
//! by way of the number.
//!
//! So it is in the run queue. A pass that reads `aborted` has swapped `queued`
//! before, as the abort did after its write. A pass that finds a task being
//! polled clears `queued` by a swap, which keeps what the wake handed over for
//! the swap that queues the task again. A close marks its tasks as queued under
//! the tasks' lock, and nothing is read by way of that.
//!
//! No model reaches `finished` as a task that panicked leaves it, nor
//! `Offloaded`'s slot, which is a lock.

use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use loom::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use loom::thread;

use super::queue::RunQueue;
use super::supervise::{Acquire, Credit};
use super::suspend::{Gated, Suspension};
use super::{
    Executor, HostExecutor, HostWake, LocalPool, Resumed, Scheduler, TaskHandle, TaskScope,
};
use crate::clock::ManualClock;
use crate::identity::ComponentId;

/// Runs `model` in every order with at most three switches that no thread
/// asked for: more than any of the races these were written for needs, and
/// the count of orders grows with each by a factor of the model's length.
fn explore(model: impl Fn() + Send + Sync + 'static) {
    let mut builder = loom::model::Builder::new();
    builder.preemption_bound = Some(3);
    builder.check(model);
}

// R9: the pass that finds a task being polled by the other clears the queued
// flag by a `swap`, so that what the wake before it published is seen by the
// poll after it. On x86 a `store` there passes every other test.
#[test]
fn two_passes_and_a_wake_leave_no_task_asleep() {
    explore(|| {
        let queue = Arc::new(RunQueue::<dyn Future<Output = ()> + Send>::new(None));
        let published = Arc::new(AtomicUsize::new(0));
        let kept = Arc::new(Mutex::new(None));
        let (seen, keep) = (Arc::clone(&published), Arc::clone(&kept));
        queue.spawn(Box::pin(std::future::poll_fn(move |cx| {
            keep.lock().unwrap().get_or_insert_with(|| cx.waker().clone());
            if seen.load(Ordering::Relaxed) == 1 { Poll::Ready(()) } else { Poll::Pending }
        })));
        queue.run_pass();
        let waker: Waker = kept.lock().unwrap().take().unwrap();
        waker.wake_by_ref();

        let twice = Arc::clone(&queue);
        let once = Arc::clone(&queue);
        let threads = [
            thread::spawn(move || {
                twice.run_pass();
                twice.run_pass();
            }),
            thread::spawn(move || {
                once.run_pass();
            }),
            thread::spawn(move || {
                waker.wake_by_ref();
                published.store(1, Ordering::Relaxed);
                waker.wake();
            }),
        ];
        for thread in threads {
            thread.join().unwrap();
        }
        while queue.has_ready_work() {
            queue.run_pass();
        }
        assert_eq!(queue.len(), 0, "the last wake was seen by a poll");
    });
}

/// An executor with one task that waits one millisecond, and its clock.
fn delayed() -> (HostExecutor, ManualClock, Box<dyn super::ExecutorHandle>) {
    let clock = ManualClock::new();
    let executor = HostExecutor::new(Arc::new(clock.clone()));
    let handle = executor.spawn(executor.sleep(Duration::from_millis(1)));
    (executor, clock, handle)
}

fn settle(executor: &HostExecutor) {
    while executor.has_ready_work() {
        executor.run_ready();
    }
    assert_eq!(executor.pending_task_count(), 0, "no task waits for good");
    assert_eq!(executor.armed_timer_count(), 0, "no delay is left armed");
}

#[test]
fn a_delay_armed_while_its_time_comes_still_fires() {
    explore(|| {
        let (executor, clock, _handle) = delayed();
        let arming = executor.clone();
        let arming = thread::spawn(move || arming.run_ready());
        clock.advance(Duration::from_millis(1));
        executor.run_ready();
        arming.join().unwrap();
        // The delay counts from its first poll, which may be after that.
        clock.advance(Duration::from_millis(1));
        settle(&executor);
    });
}

#[test]
fn a_delay_given_up_while_it_is_armed_or_fires_leaves_nothing() {
    explore(|| {
        let clock = ManualClock::new();
        let executor = HostExecutor::new(Arc::new(clock.clone()));
        // The second delay is never due, so only its drop disarms it.
        let delays = [1, 9].map(|time| executor.sleep(Duration::from_millis(time)));
        let handle = executor.spawn(Box::pin(async {
            for delay in delays {
                delay.await;
            }
        }));
        let running = executor.clone();
        let running = thread::spawn(move || {
            running.run_ready();
            clock.advance(Duration::from_millis(1));
            running.run_ready();
        });
        handle.abort();
        running.join().unwrap();
        settle(&executor);
    });
}

#[test]
fn a_shutdown_leaves_no_delay_armed() {
    explore(|| {
        let (executor, _clock, _handle) = delayed();
        let arming = executor.clone();
        let mut held = executor.sleep(Duration::from_millis(1));
        let arming = thread::spawn(move || {
            arming.run_ready();
            assert!(held.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
            held
        });
        executor.shutdown();
        // The task's delay went with its task; this one outlives the shutdown.
        let _held = arming.join().unwrap();
        settle(&executor);
    });
}

// The host is told once the task is queued: told before, it could look, find
// nothing and sleep on, as nothing tells it again.
#[test]
fn a_host_that_runs_only_when_told_leaves_no_task_waiting() {
    explore(|| {
        let executor = HostExecutor::new(Arc::new(ManualClock::new()));
        let told = Arc::new(Flag(AtomicBool::new(false)));
        let tell = Arc::clone(&told);
        // The `Release` is the host's own. The swap is for loom's order: it puts
        // a plain store in none with an earlier swap, and lets the last one,
        // after the join, read past it, which the memory model rules out.
        executor.bind_wake(Arc::new(move || {
            tell.0.swap(true, Ordering::Release);
        }));
        let elsewhere = executor.clone();
        let spawning = thread::spawn(move || drop(elsewhere.spawn(Box::pin(async {}))));
        let host = || {
            while told.0.swap(false, Ordering::AcqRel) {
                executor.run_ready();
            }
        };
        host();
        spawning.join().unwrap();
        host();
        assert_eq!(executor.pending_task_count(), 0, "a task waits and the host sleeps");
    });
}

struct Flag(AtomicBool);

impl Wake for Flag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Release);
    }
}

#[test]
fn a_place_given_back_wakes_the_collection_that_waits_for_it() {
    explore(|| {
        let credit = Arc::new(Credit::new(2));
        let woken = Arc::new(Flag(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&woken));
        let take = || pin!(Acquire(&credit)).poll(&mut Context::from_waker(&waker));
        let given: Vec<_> = [take(), take()]
            .into_iter()
            .map(|place| {
                let Poll::Ready(place) = place else { panic!("the window is open") };
                thread::spawn(move || drop(place))
            })
            .collect();
        let waited = take();
        for thread in given {
            thread.join().unwrap();
        }
        assert!(waited.is_ready() || woken.0.load(Ordering::Acquire), "nobody woke it");
        drop(waited);
        let all = [take(), take(), take()].map(|place| place.is_ready());
        assert_eq!(all, [true, true, false], "both places are back, and no third");
    });
}

/// `future`, paused while `suspension` is.
fn gated<F: Future>(suspension: &Arc<Suspension>, future: F) -> Gated<F> {
    Gated { future: Box::pin(future), suspension: Arc::clone(suspension), key: None }
}

// Never: a wake lost. A pass finds the scope suspended and parks the task while
// the scope resumes: parked after the resume has taken the wakers, nobody
// would wake it.
#[test]
fn a_task_that_pauses_while_its_scope_resumes_goes_on() {
    explore(|| {
        let executor = HostExecutor::new(Arc::new(ManualClock::new()));
        let suspension = Arc::new(Suspension::default());
        suspension.suspend();
        let _handle = executor.spawn(Box::pin(gated(&suspension, async {})));
        let pausing = executor.clone();
        let pausing = thread::spawn(move || pausing.run_ready());
        suspension.resume();
        // Hidden and shown again: it may be parked from the first time still.
        suspension.suspend();
        suspension.resume();
        pausing.join().unwrap();
        settle(&executor);
    });
}

// Never: a task that goes on in a scope from before it was shown. It finds the
// flag down without a lock, so the flag alone hands over what the resuming
// thread wrote first.
#[test]
fn a_task_that_goes_on_sees_what_was_written_before_the_resume() {
    explore(|| {
        let suspension = Arc::new(Suspension::default());
        suspension.suspend();
        let written = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&written);
        let mut task = gated(&suspension, async move { seen.load(Ordering::Relaxed) });
        let going_on = thread::spawn(move || {
            let polled = pin!(&mut task).poll(&mut Context::from_waker(Waker::noop()));
            assert_ne!(polled, Poll::Ready(0), "it ran on what was there before the resume");
        });
        written.store(1, Ordering::Relaxed);
        suspension.resume();
        going_on.join().unwrap();
    });
}

/// A scheduler whose tasks run when `HostExecutor::run_ready` is called.
fn scheduler() -> (Scheduler, HostExecutor) {
    let executor = HostExecutor::new(Arc::new(ManualClock::new()));
    let host = HostWake::new(|| {}, || Resumed::Queued);
    (Scheduler::with_host(Arc::new(executor.clone()), host), executor)
}

// Never: a task seen as cancelled, and not why. `TaskHandle::is_cancelled` is
// for any thread, and asks nothing but the flag.
#[test]
fn who_sees_a_task_cancelled_sees_what_was_written_before() {
    explore(|| {
        let (scheduler, _executor) = scheduler();
        let handle = scheduler.spawn(ComponentId::ROOT, async {});
        let written = Arc::new(AtomicUsize::new(0));
        let (seen, asked) = (Arc::clone(&written), handle.clone());
        let asking = thread::spawn(move || {
            assert!(!asked.is_cancelled() || seen.load(Ordering::Relaxed) == 1, "and not why");
        });
        written.store(1, Ordering::Relaxed);
        handle.cancel();
        asking.join().unwrap();
    });
}

// Never: a cancelled task's result delivered (P1.5). The task ends on another
// thread meanwhile, and may have looked at the flag before it was up: whoever
// delivers looks again.
#[test]
fn a_task_cancelled_while_it_ends_delivers_nothing() {
    explore(|| {
        let (scheduler, executor) = scheduler();
        let handle = scheduler.spawn(ComponentId::ROOT, async {});
        let ending = executor.clone();
        let ending = thread::spawn(move || ending.run_ready());
        handle.cancel();
        assert!(scheduler.drain().is_empty(), "delivered after the cancel");
        ending.join().unwrap();
        settle(&executor);
        assert!(scheduler.drain().is_empty(), "delivered after the cancel, later");
    });
}

// Never: a cancelled task run on. It is polled while it is cancelled, and asks
// for the next poll as ever.
#[test]
fn a_task_cancelled_while_it_runs_runs_no_further() {
    explore(|| {
        let (scheduler, executor) = scheduler();
        let polls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&polls);
        let handle = scheduler.spawn::<(), _>(
            ComponentId::ROOT,
            std::future::poll_fn(move |cx| {
                count.fetch_add(1, Ordering::Relaxed);
                cx.waker().wake_by_ref();
                Poll::Pending
            }),
        );
        let running = executor.clone();
        let running = thread::spawn(move || running.run_ready());
        handle.cancel();
        running.join().unwrap();
        let polled = polls.load(Ordering::Relaxed);
        executor.run_ready();
        assert_eq!(polls.load(Ordering::Relaxed), polled, "it ran on");
        settle(&executor);
    });
}

// Never: a task settled twice. Its scope takes the second for a task that ended
// before it was registered and keeps an entry for it for good, as it would for
// one whose end it missed while registering it.
#[test]
fn a_task_cancelled_while_it_ends_leaves_no_entry_in_its_scope() {
    explore(|| {
        let (scheduler, executor) = scheduler();
        let local = Rc::new(LocalPool::new(scheduler.host_waker()));
        let scope = TaskScope::new(scheduler, local, ComponentId::ROOT);
        let ending = executor.clone();
        let ending = thread::spawn(move || ending.run_ready());
        let handle = scope.spawn(async {});
        handle.cancel();
        ending.join().unwrap();
        settle(&executor);
        assert!(scope.inner.tasks.lock().is_empty(), "an entry for a task that is over");
    });
}

// Never: a task seen as finished, and not what it did. `TaskHandle::is_finished`
// too is for any thread, and asks nothing but the flags.
#[test]
fn who_sees_a_task_finished_sees_what_it_did() {
    explore(|| {
        let (scheduler, executor) = scheduler();
        let written = Arc::new(AtomicUsize::new(0));
        let by = Arc::clone(&written);
        let handle =
            scheduler.spawn(ComponentId::ROOT, async move { by.store(1, Ordering::Relaxed) });
        let running = thread::spawn(move || executor.run_ready());
        assert!(!handle.is_finished() || written.load(Ordering::Relaxed) == 1, "not what it did");
        running.join().unwrap();
    });
}

// Never: a task seen as over by a cancel or a shutdown, and not why.
#[test]
fn who_sees_a_task_ended_from_outside_sees_what_was_written_before() {
    let ends: [fn(&TaskHandle, &HostExecutor); 2] =
        [|task, _| task.cancel(), |_, executor| executor.shutdown()];
    for end in ends {
        explore(move || {
            let (scheduler, executor) = scheduler();
            let handle = scheduler.spawn(ComponentId::ROOT, async {});
            let written = Arc::new(AtomicUsize::new(0));
            let (seen, asked) = (Arc::clone(&written), handle.clone());
            let asking = thread::spawn(move || {
                assert!(!asked.is_finished() || seen.load(Ordering::Relaxed) == 1, "and not why");
            });
            written.store(1, Ordering::Relaxed);
            end(&handle, &executor);
            asking.join().unwrap();
        });
    }
}
