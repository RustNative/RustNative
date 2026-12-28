//! The scheduler's code that several threads run at once, in every order its
//! threads can be switched in and with every value a read may see (loom,
//! Task 3.5). It is the scheduler's own code, not a copy: with `--cfg loom`
//! [`crate::lock::Lock`] and the run queue's flags are loom's.
//!
//! `tools/gate/loom.sh` runs these and nothing else: any other test of the
//! crate would use loom's types outside a model.
//!
//! Not in a model yet, and with the standard library's atomics under `--cfg
//! loom` too, so that nothing here speaks for their orderings: `Suspension`
//! and `Gated`, the scheduler's `cancelled` and `fired` flags, and its counters
//! of ids. `Offloaded`'s slot and the scheduler's host slot are locks, and no
//! model reaches them either.

use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use loom::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use loom::thread;

use super::queue::RunQueue;
use super::supervise::{Acquire, Credit};
use super::{Executor, HostExecutor};
use crate::clock::ManualClock;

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
