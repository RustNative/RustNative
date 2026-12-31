//! Work that is followed to its end: what a person's act began, told apart
//! from what a screen does by itself.
//!
//! A host that must not let go of a tree in the middle of what somebody asked
//! for (a server whose client has left) has the tree act through
//! [`ComponentTree::tracking_work`](crate::ComponentTree::tracking_work), and
//! waits while
//! [`ComponentTree::has_tracked_work`](crate::ComponentTree::has_tracked_work).
//! A task is followed when it is spawned in there, or by a task that is
//! followed itself, or as something of such a task arrives: its result, a
//! message it sent by a [`Callback`](crate::Callback), what it wrote to a
//! [`Store`](crate::Store). A message that has not arrived yet, a deferrable one
//! say, is waited for too. So a clock that the
//! act began or set back is, for as long as it ticks. One that was begun when
//! the screen was is not. Nor is what pauses while its component is hidden
//! ([`SuspendRule::Defer`](super::SuspendRule::Defer),
//! [`TaskScope::collect`](super::TaskScope::collect)), nor
//! [`Background::spawn_upkeep`](super::Background::spawn_upkeep).

use std::future::Future;
use std::pin::pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock, Weak};
use std::task::Poll;

use super::{AtomicBool, AtomicU64, SchedulerInner};

/// Whether what is spawned now is followed, and how much of it goes on.
pub(super) struct Tracking {
    on: AtomicBool,
    left: AtomicU64,
    /// Who wrote to a store since the tree rendered last, while something is
    /// followed: [`NOBODY`], [`FOLLOWED`] or [`OTHERS`].
    wrote: AtomicU64,
    /// How many writes there were to stores, which are the tree's matter and
    /// not known here ([`Scheduler::count_writes_by`](super::Scheduler)).
    writes: OnceLock<fn() -> u64>,
}

const NOBODY: u64 = 0;
const FOLLOWED: u64 = 1;
const OTHERS: u64 = 2;

impl Tracking {
    pub(super) fn new() -> Self {
        Self {
            on: AtomicBool::new(false),
            left: AtomicU64::new(0),
            wrote: AtomicU64::new(NOBODY),
            writes: OnceLock::new(),
        }
    }
}

/// One followed task or message, until this is dropped: with its future, or
/// once its result is delivered. The host is woken after the last one, as a
/// cancelled one ends without a result.
pub(crate) struct Tracked(Weak<SchedulerInner>);

impl Drop for Tracked {
    fn drop(&mut self) {
        if let Some(inner) = self.0.upgrade()
            && inner.tracking.left.fetch_sub(1, Ordering::SeqCst) == 1
        {
            inner.wake_host();
        }
    }
}

/// Marks what a [`Callback`](crate::Callback) sends while something is
/// followed.
#[derive(Clone)]
pub(crate) struct Marks(Weak<SchedulerInner>);

impl Marks {
    pub(super) fn of(inner: &Arc<SchedulerInner>) -> Self {
        Self(Arc::downgrade(inner))
    }

    pub(crate) fn mark(&self) -> Option<Tracked> {
        self.0.upgrade()?.track()
    }
}

/// For as long as this lives, what is spawned is followed.
pub(crate) struct Following {
    inner: Arc<SchedulerInner>,
    before: bool,
}

impl Drop for Following {
    fn drop(&mut self) {
        self.inner.tracking.on.store(self.before, Ordering::SeqCst);
    }
}

impl SchedulerInner {
    /// The mark of a task that is spawned now, if it is to be followed.
    pub(super) fn track(self: &Arc<Self>) -> Option<Tracked> {
        self.tracking.on.load(Ordering::SeqCst).then(|| {
            self.tracking.left.fetch_add(1, Ordering::SeqCst);
            Tracked(Arc::downgrade(self))
        })
    }

    pub(super) fn follow(self: &Arc<Self>) -> Following {
        let before = self.tracking.on.swap(true, Ordering::SeqCst);
        Following { inner: Arc::clone(self), before }
    }

    pub(super) fn has_tracked(&self) -> bool {
        self.tracking.left.load(Ordering::SeqCst) > 0
    }

    pub(super) fn count_writes_by(&self, count: fn() -> u64) {
        self.tracking.writes.get_or_init(|| count);
    }

    fn writes(&self) -> u64 {
        self.tracking.writes.get().map_or(0, |count| count())
    }

    /// Whether somebody wrote to a store since this was taken last, while
    /// something is followed: the tree is to render before another runs.
    pub(super) fn has_written(&self) -> bool {
        self.tracking.wrote.load(Ordering::SeqCst) != NOBODY
    }

    /// Takes that back, and says whether it was a followed task.
    pub(super) fn take_written(&self) -> bool {
        self.tracking.wrote.swap(NOBODY, Ordering::SeqCst) == FOLLOWED
    }

    /// `work` on the tree's own thread, where it can spawn more: that is
    /// followed too, if this is (`tracked`).
    pub(super) async fn followed<F: Future>(
        self: &Arc<Self>,
        tracked: Option<&Tracked>,
        work: F,
    ) -> F::Output {
        let mut work = pin!(work);
        std::future::poll_fn(|context| {
            // The last followed one may have ended with what it wrote.
            let wrote = self.tracking.wrote.load(Ordering::SeqCst);
            if wrote == NOBODY && !self.has_tracked() {
                return work.as_mut().poll(context);
            }
            // A store does not say who wrote to it, so what the one kind wrote
            // is rendered before the other goes on: a clock that had its render
            // with a click would be followed for good.
            let own = if tracked.is_some() { FOLLOWED } else { OTHERS };
            if wrote != NOBODY && wrote != own {
                context.waker().wake_by_ref();
                self.wake_host();
                return Poll::Pending;
            }
            let _following = tracked.map(|_| self.follow());
            let before = self.writes();
            let polled = work.as_mut().poll(context);
            if self.writes() != before {
                self.tracking.wrote.store(own, Ordering::SeqCst);
            }
            polled
        })
        .await
    }
}
