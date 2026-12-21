//! Scope-bound cancellation as a property (`PLAN.md` Milestone 41): for
//! random sequences of mounting, unmounting, and time passing, no task ever
//! delivers to a component instance after that instance unmounted — and
//! every instance still mounted when its task comes due does receive it.
//!
//! Every way a component starts work that delivers is covered (L4-F12): a
//! spawned task, a collected stream (two items, apart), work prepared off
//! the UI thread, a supervised task whose first attempt panics and is
//! restarted, and a deferred value (computed off the UI thread, delivered
//! as a render).

use std::cell::{Cell, RefCell};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use proptest::prelude::*;
use rustnative_core::scheduler::{Scheduler, SleepFuture};
use rustnative_core::{
    Component, ComponentContext, Event, Node, NodeId, Size, SupervisionPolicy, Window,
};
use rustnative_headless::{HeadlessApp, Query};

/// How a [`Worker`] starts its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Spawn,
    Collect,
    Prepare,
    Supervised,
    Deferred,
}

const KINDS: [Kind; 5] =
    [Kind::Spawn, Kind::Collect, Kind::Prepare, Kind::Supervised, Kind::Deferred];

/// `count` items of `id`, `delay` apart, on the scheduler's clock.
struct Ticks {
    scheduler: Scheduler,
    delay: Duration,
    sleep: Option<Pin<Box<SleepFuture>>>,
    left: u32,
    id: u32,
}

impl futures_core::Stream for Ticks {
    type Item = u32;
    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<u32>> {
        if self.left == 0 {
            return Poll::Ready(None);
        }
        let (scheduler, delay) = (self.scheduler.clone(), self.delay);
        let sleep = self.sleep.get_or_insert_with(|| Box::pin(scheduler.sleep(delay)));
        match sleep.as_mut().poll(context) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(()) => {
                self.sleep = None;
                self.left -= 1;
                Poll::Ready(Some(self.id))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Record {
    Mounted(u32),
    Delivered(u32),
    Unmounted(u32),
}

#[derive(Clone, Default)]
struct Journal {
    records: Rc<RefCell<Vec<Record>>>,
    next: Rc<Cell<u32>>,
}

impl PartialEq for Journal {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.records, &other.records)
    }
}

struct Worker {
    props: (Journal, u64, Kind),
    id: u32,
}

impl Component for Worker {
    type Props = (Journal, u64, Kind);
    type Message = u32;
    fn new((journal, delay, kind): (Journal, u64, Kind)) -> Self {
        let id = journal.next.get();
        journal.next.set(id + 1);
        journal.records.borrow_mut().push(Record::Mounted(id));
        Self { props: (journal, delay, kind), id }
    }
    fn props(&self) -> &(Journal, u64, Kind) {
        &self.props
    }
    fn set_props(&mut self, _: (Journal, u64, Kind)) {}
    fn view(&self) -> Node {
        Node::label("worker", "working")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, u32>) -> Node {
        let (id, delay, kind) = (self.id, Duration::from_millis(self.props.1), self.props.2);
        if kind == Kind::Deferred {
            // Its result arrives as a render with the value present.
            if context.deferred("work", id, |id| id).current == Some(id) {
                let mut records = self.props.0.records.borrow_mut();
                if !records.contains(&Record::Delivered(id)) {
                    records.push(Record::Delivered(id));
                }
            }
            return self.view();
        }
        context.effect("work", (), move |effects| {
            let scope = effects.task_scope();
            match kind {
                Kind::Spawn => {
                    let sleep = effects.sleep(delay);
                    effects.spawn(async move {
                        sleep.await;
                        id
                    });
                }
                Kind::Collect => {
                    let ticks = Ticks {
                        scheduler: scope.scheduler().clone(),
                        delay: delay / 2,
                        sleep: None,
                        left: 2,
                        id,
                    };
                    scope.collect(ticks, |id| id);
                }
                Kind::Prepare => {
                    scope.prepare(move || id);
                }
                Kind::Deferred => {}
                Kind::Supervised => {
                    let scheduler = scope.scheduler().clone();
                    let attempts = Arc::new(AtomicU32::new(0));
                    let policy = SupervisionPolicy::RestartWithBackoff {
                        initial: delay,
                        max: delay,
                        attempts: 1,
                    };
                    scope.spawn_supervised(
                        policy,
                        move || {
                            let (attempts, sleep) =
                                (Arc::clone(&attempts), scheduler.sleep(Duration::from_millis(1)));
                            async move {
                                sleep.await;
                                assert!(
                                    attempts.fetch_add(1, Ordering::SeqCst) > 0,
                                    "the first attempt fails"
                                );
                            }
                        },
                        move |outcome| {
                            assert!(outcome.is_ok(), "the restart succeeds");
                            id
                        },
                    );
                }
            }
            Box::new(|| {})
        });
        self.view()
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, id: u32) {
        self.props.0.records.borrow_mut().push(Record::Delivered(id));
    }
    fn unmounted(&mut self) {
        self.props.0.records.borrow_mut().push(Record::Unmounted(self.id));
    }
}

struct Board {
    journal: Journal,
    slots: [Option<u64>; 3],
    generation: [u32; 3],
}

impl Component for Board {
    type Props = Journal;
    type Message = ();
    fn new(journal: Journal) -> Self {
        Self { journal, slots: [None; 3], generation: [0; 3] }
    }
    fn props(&self) -> &Journal {
        &self.journal
    }
    fn set_props(&mut self, journal: Journal) {
        self.journal = journal;
    }
    fn view(&self) -> Node {
        Node::label("unused", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let mut children: Vec<Node> =
            (0..3).map(|slot| Node::button(format!("toggle-{slot}"), "Toggle")).collect();
        for (slot, delay) in self.slots.iter().enumerate() {
            if let Some(delay) = delay {
                // A fresh key per mount, so a remount is a new instance.
                let key = format!("worker-{slot}-{}", self.generation[slot]);
                let kind = KINDS[usize::try_from(self.generation[slot]).unwrap_or(0) % KINDS.len()];
                children.push(context.child_with_props(
                    key,
                    (self.journal.clone(), *delay, kind),
                    Worker::new,
                ));
            }
        }
        Node::column("board", children)
    }
    fn update(&mut self, event: Event) {
        for slot in 0..3 {
            if matches!(&event, Event::Click { target } if *target == NodeId::from_key(&format!("toggle-{slot}")))
            {
                if self.slots[slot].is_some() {
                    self.slots[slot] = None;
                } else {
                    self.generation[slot] += 1;
                    self.slots[slot] = Some(10 + 17 * u64::from(self.generation[slot] % 5));
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
enum Step {
    Toggle(usize),
    Advance(u64),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![(0..3_usize).prop_map(Step::Toggle), (0..60_u64).prop_map(Step::Advance)]
}

// Selected by `-- property` (the nightly 100 000-case run).
mod property {
    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn no_task_delivers_after_its_owner_unmounts(steps in proptest::collection::vec(step(), 1..40)) {
            let journal = Journal::default();
            let root = journal.clone();
            let mut app = HeadlessApp::launch(Window::new("board", Size::new(300, 400)), move || Board::new(root.clone()));
            for step in &steps {
                match step {
                    Step::Toggle(slot) => app.click(&Query::key(format!("toggle-{slot}"))).unwrap(),
                    Step::Advance(ms) => app.advance(Duration::from_millis(*ms)),
                }
            }
            // Let everything still pending come due — in steps: one
            // `advance` does not fire a delay armed during it (a supervised
            // restart's backoff), though a real clock would (OWED.md, U38).
            for _ in 0..50 {
                app.advance(Duration::from_millis(10));
            }
            let records = journal.records.borrow().clone();
            for (index, record) in records.iter().enumerate() {
                if let Record::Unmounted(id) = record {
                    prop_assert!(
                        !records[index..].contains(&Record::Delivered(*id)),
                        "instance {id} received its task after unmounting: {records:?}"
                    );
                }
            }
            // Not vacuous: every instance never unmounted received its task.
            for record in &records {
                if let Record::Mounted(id) = record {
                    let unmounted = records.contains(&Record::Unmounted(*id));
                    let delivered = records.contains(&Record::Delivered(*id));
                    prop_assert!(unmounted || delivered, "instance {id} neither delivered nor unmounted: {records:?}");
                }
            }
        }
    }
}
