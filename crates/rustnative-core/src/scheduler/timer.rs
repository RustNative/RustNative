//! Armed delays, one entry per delay (L3-RP6).
//!
//! [`super::HostExecutor`] and [`super::ManualExecutor`] used to push
//! `(deadline, waker)` on every pending poll of a delay and remove nothing
//! when the delay was dropped, so a per-message timeout or a debounce left
//! one entry per message for the whole timeout, every pass scanned them
//! all, and the next deadline a host armed its timer for could be a
//! cancelled delay's. A delay now holds the key of its one entry: a poll
//! replaces the entry's waker, and dropping the delay removes it.
//!
//! Entries are ordered by deadline and then by when they were armed, so
//! delays due together fire in the order they were armed.

use std::collections::BTreeMap;
use std::task::Waker;
use std::time::Duration;

/// A delay's entry: its deadline, then the order it was armed in.
pub(super) type TimerKey = (Duration, u64);

#[derive(Default)]
pub(super) struct Timers {
    armed: BTreeMap<TimerKey, Waker>,
    next: u64,
    /// Its executor was shut down: nothing is armed any more.
    closed: bool,
}

impl Timers {
    /// Arms `key`'s entry for `deadline` with `waker`, allocating the key
    /// on first use. Returns whether the entry is new, and the waker it
    /// replaced, for the caller to drop once its lock is released.
    pub(super) fn arm(
        &mut self,
        key: &mut Option<TimerKey>,
        deadline: Duration,
        waker: Waker,
    ) -> (bool, Option<Waker>) {
        let entry = *key.get_or_insert_with(|| {
            self.next += 1;
            (deadline, self.next)
        });
        match self.armed.get_mut(&entry) {
            Some(current) if current.will_wake(&waker) => (false, Some(waker)),
            Some(current) => (false, Some(std::mem::replace(current, waker))),
            None => (self.armed.insert(entry, waker).is_none(), None),
        }
    }

    /// Removes `key`'s entry, returning its waker for the caller to drop
    /// once its lock is released.
    pub(super) fn disarm(&mut self, key: TimerKey) -> Option<Waker> {
        self.armed.remove(&key)
    }

    /// The earliest armed deadline.
    pub(super) fn next_deadline(&self) -> Option<Duration> {
        self.armed.keys().next().map(|(deadline, _)| *deadline)
    }

    /// Removes the entries due at `now`, in deadline-then-armed order.
    pub(super) fn take_due(&mut self, now: Duration) -> Vec<Waker> {
        let mut due = Vec::new();
        while let Some(entry) = self.armed.first_entry() {
            if entry.key().0 > now {
                break;
            }
            due.push(entry.remove());
        }
        due
    }

    pub(super) fn len(&self) -> usize {
        self.armed.len()
    }

    /// Removes every entry and returns their wakers, for the caller to drop
    /// once its lock is released. Key allocation goes on where it was: a
    /// delay that outlives this still holds its old key, and a new delay
    /// with the same deadline must not get that key, or dropping the old
    /// delay would disarm the new one (L4). Closed for good: a delay polled
    /// after this asks [`Self::is_closed`] and stays pending instead of
    /// arming.
    pub(super) fn close(&mut self) -> BTreeMap<TimerKey, Waker> {
        self.closed = true;
        std::mem::take(&mut self.armed)
    }

    /// Whether [`Self::close`] has run.
    pub(super) fn is_closed(&self) -> bool {
        self.closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::task::Wake;

    use proptest::prelude::*;

    struct Record(usize, Arc<Mutex<Vec<usize>>>);

    impl Wake for Record {
        fn wake(self: Arc<Self>) {
            self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(self.0);
        }
    }

    proptest! {
        // Indicator L3.4.4: delays fire in deadline order, equal deadlines
        // in the order they were armed, each exactly once, a past deadline
        // at the first look.
        #[test]
        fn delays_fire_in_deadline_then_armed_order_exactly_once(
            deadlines in proptest::collection::vec(0_u64..20, 0..40),
            looks in proptest::collection::vec(0_u64..25, 1..6),
            repolls in 0_usize..3,
        ) {
            let fired = Arc::new(Mutex::new(Vec::new()));
            let mut timers = Timers::default();
            let mut keys = vec![None; deadlines.len()];
            for _ in 0..=repolls {
                for (index, deadline) in deadlines.iter().enumerate() {
                    let waker = Waker::from(Arc::new(Record(index, Arc::clone(&fired))));
                    timers.arm(&mut keys[index], Duration::from_millis(*deadline), waker);
                }
            }
            prop_assert_eq!(timers.len(), deadlines.len(), "a re-poll replaces, never adds");
            let mut looks = looks;
            looks.sort_unstable();
            looks.push(25);
            for now in looks {
                for waker in timers.take_due(Duration::from_millis(now)) {
                    waker.wake();
                }
            }
            let mut expected: Vec<usize> = (0..deadlines.len()).collect();
            expected.sort_by_key(|index| deadlines[*index]);
            prop_assert_eq!(fired.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone(), expected);
            prop_assert_eq!(timers.next_deadline(), None);
        }
    }
}
