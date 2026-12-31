//! Suspendable task scopes and update priorities (`PLAN.md` Milestone 54,
//! `C01`–`C03`).
//!
//! # Suspension
//!
//! A component whose subtree is hidden — a screen under another on a
//! navigation stack, a non-selected tab, a collapsed panel, a minimized
//! window — keeps its state but should not keep working. The framework
//! suspends its task scope, and the scopes of its effects, while it is
//! hidden, and resumes them when it is shown. What that means for a task is
//! stated when it is spawned, by its [`SuspendRule`]:
//!
//! - [`SuspendRule::Complete`] (the default for [`TaskScope::spawn`]): runs
//!   on, and its result is delivered, hidden or not — right for a request
//!   whose answer the screen needs when it comes back.
//! - [`SuspendRule::Cancel`]: cancelled when the scope is suspended — right
//!   for work only worth doing while seen.
//! - [`SuspendRule::Defer`]: paused — not polled at all — while suspended,
//!   and continued on resume. A periodic task (a clock, a poll) spawned
//!   with this rule does no work while its screen is hidden.
//!
//! # Priorities
//!
//! A message carries a [`Priority`]. Input feedback is
//! [`Priority::Immediate`]; ordinary messages are [`Priority::Normal`];
//! [`Priority::Deferrable`] ones — the results of expensive work a person
//! is not waiting on keystroke by keystroke — are delivered only after
//! everything more urgent, a budgeted slice at a time
//! (`ComponentTree::pump_deferred`), which a host runs only while no input
//! waits — so they never delay the response to input, and each slice
//! commits whole.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, Waker};

use super::{AtomicBool, AtomicU64, TaskHandle, TaskScope};
use crate::lock::{Lock, call_out};

/// What happens to a task while its scope is suspended; see the [module
/// documentation](crate::scheduler::suspend).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum SuspendRule {
    /// It runs on and its result is delivered.
    #[default]
    Complete,
    /// It is cancelled.
    Cancel,
    /// It is paused, and continues on resume.
    Defer,
}

/// How urgently a message must be delivered; see the [module
/// documentation](crate::scheduler::suspend).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Hash)]
#[non_exhaustive]
pub enum Priority {
    /// Input feedback: delivered before anything else.
    Immediate,
    /// Delivered in order with other ordinary messages.
    #[default]
    Normal,
    /// Delivered only when nothing more urgent is waiting, a slice at a
    /// time.
    Deferrable,
}

/// The failure a boundary removed a component for: what goes wrong in the
/// component's work after that is a part of it.
#[derive(Debug, Clone)]
pub(crate) struct Removal {
    /// The boundary's key path.
    pub(crate) boundary: String,
    /// How many failures it had contained, with this one.
    pub(crate) attempt: u32,
}

/// Set once a boundary has removed the component.
pub(crate) type Contained = Arc<OnceLock<Removal>>;

/// The suspension state a component's scope shares with its effects'.
#[derive(Default)]
pub(crate) struct Suspension {
    /// Shared with the work that may outlive the component.
    pub(crate) contained: Contained,
    suspended: AtomicBool,
    /// One waker per paused task, by its key (L3-F28: a waker per poll
    /// used to pile up while a paused task was woken again and again).
    /// Keys are allocated in the order tasks first paused, and a resume
    /// wakes them in that order: wake order is run order, so a map with no
    /// order would resume them differently in every process (L3).
    parked: Lock<BTreeMap<u64, Waker>>,
    next_key: AtomicU64,
    cancel_on_suspend: Lock<Vec<TaskHandle>>,
}

impl Suspension {
    pub(super) fn suspend(&self) {
        {
            let _parked = self.parked.lock();
            self.suspended.store(true, Ordering::Release);
        }
        // Taken, then cancelled with no lock held: a cancel wakes the host
        // and settles the task (L3-F25).
        let cancelled = std::mem::take(&mut *self.cancel_on_suspend.lock());
        for task in cancelled {
            task.cancel();
        }
    }

    pub(super) fn resume(&self) {
        let wakers = {
            let mut parked = self.parked.lock();
            self.suspended.store(false, Ordering::Release);
            std::mem::take(&mut *parked)
        };
        for waker in wakers.into_values() {
            call_out("a paused task's waker");
            waker.wake();
        }
    }

    fn is_suspended(&self) -> bool {
        self.suspended.load(Ordering::Acquire)
    }
}

/// A future that is not polled while its scope is suspended.
pub(super) struct Gated<F> {
    pub(super) future: Pin<Box<F>>,
    pub(super) suspension: Arc<Suspension>,
    /// Its entry in `parked`, once it has paused.
    pub(super) key: Option<u64>,
}

impl<F: Future> Future for Gated<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        if self.suspension.suspended.load(Ordering::Acquire) {
            // Cloned, and the replaced waker dropped, with no lock held.
            let waker = cx.waker().clone();
            let this = &mut *self;
            let key = *this
                .key
                .get_or_insert_with(|| this.suspension.next_key.fetch_add(1, Ordering::Relaxed));
            // Checked again and parked under one lock, so a resume between
            // the two cannot be missed.
            let mut parked = this.suspension.parked.lock();
            if this.suspension.suspended.load(Ordering::Acquire) {
                let replaced = parked.insert(key, waker);
                drop(parked);
                drop(replaced);
                return Poll::Pending;
            }
        }
        self.future.as_mut().poll(cx)
    }
}

impl<F> Drop for Gated<F> {
    fn drop(&mut self) {
        if let Some(key) = self.key {
            let parked = self.suspension.parked.lock().remove(&key);
            drop(parked);
        }
    }
}

impl TaskScope {
    pub(crate) fn suspension(&self) -> &Arc<Suspension> {
        &self.inner.suspension
    }

    /// Suspends the scope: [`SuspendRule::Cancel`] tasks are cancelled and
    /// [`SuspendRule::Defer`] tasks pause.
    pub fn suspend(&self) {
        self.inner.suspension.suspend();
    }

    /// Resumes the scope: paused tasks continue.
    pub fn resume(&self) {
        self.inner.suspension.resume();
    }

    /// Whether the scope is suspended.
    #[must_use]
    pub fn is_suspended(&self) -> bool {
        self.inner.suspension.is_suspended()
    }

    /// Spawns `future` under `rule`; see [`SuspendRule`].
    pub fn spawn_with<M, F>(&self, rule: SuspendRule, future: F) -> TaskHandle
    where
        M: Send + 'static,
        F: Future<Output = M> + Send + 'static,
    {
        match rule {
            SuspendRule::Complete => self.spawn(future),
            // Not followed to its end: hidden, it comes to none.
            SuspendRule::Defer => self.spawn_marked(
                None,
                Gated {
                    future: Box::pin(future),
                    suspension: Arc::clone(&self.inner.suspension),
                    key: None,
                },
            ),
            SuspendRule::Cancel => {
                let handle = self.spawn(future);
                let settled = {
                    let mut cancellable = self.inner.suspension.cancel_on_suspend.lock();
                    let (live, settled): (Vec<_>, Vec<_>) = std::mem::take(&mut *cancellable)
                        .into_iter()
                        .partition(|task| !task.is_finished() && !task.is_cancelled());
                    *cancellable = live;
                    cancellable.push(handle.clone());
                    settled
                };
                // Dropped, and the new task cancelled, with no lock held.
                drop(settled);
                if self.is_suspended() {
                    handle.cancel();
                }
                handle
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // L3-F28: a paused task woken again and again parked a waker per poll,
    // and a dropped one left its wakers behind until resume.
    #[test]
    fn a_gated_task_parks_one_waker_however_often_it_is_polled() {
        let suspension = Arc::new(Suspension::default());
        let mut gated = Gated {
            future: Box::pin(std::future::pending::<()>()),
            suspension: Arc::clone(&suspension),
            key: None,
        };
        suspension.suspend();
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            assert!(Pin::new(&mut gated).poll(&mut cx).is_pending());
        }
        let parked = suspension.parked.lock().len();
        drop(gated);
        assert_eq!((parked, suspension.parked.lock().len()), (1, 0));
    }

    struct Record(usize, Arc<Lock<Vec<usize>>>);

    impl std::task::Wake for Record {
        fn wake(self: Arc<Self>) {
            self.1.lock().push(self.0);
        }
    }

    // L3 (U35 review): a resume woke paused tasks in hash order, which
    // differs between processes; wake order is run order.
    #[test]
    fn a_resume_wakes_paused_tasks_in_the_order_they_paused() {
        let suspension = Arc::new(Suspension::default());
        suspension.suspend();
        let woken = Arc::new(Lock::new(Vec::new()));
        let mut tasks: Vec<_> = (0..32)
            .map(|_| Gated {
                future: Box::pin(std::future::pending::<()>()),
                suspension: Arc::clone(&suspension),
                key: None,
            })
            .collect();
        for (index, gated) in tasks.iter_mut().enumerate() {
            let waker = Waker::from(Arc::new(Record(index, Arc::clone(&woken))));
            assert!(Pin::new(gated).poll(&mut Context::from_waker(&waker)).is_pending());
        }
        suspension.resume();
        assert_eq!(*woken.lock(), (0..32).collect::<Vec<_>>());
    }
}
