//! Scope-bound cancellation as a property (`PLAN.md` Milestone 41): for
//! random sequences of mounting, unmounting, and time passing, no task ever
//! delivers to a component instance after that instance unmounted — and
//! every instance still mounted when its task comes due does receive it.
//!
//! Each mount draws its way of starting work and its delay independently
//! (L4-F12; U38 fix round 1): a spawned task, a `!Send` task on the UI
//! thread, a task spawned under a suspension rule, a collected stream (two
//! items, apart), work prepared off the UI thread, a supervised task whose
//! first attempt panics and is restarted, work offloaded to the executor
//! and awaited on the UI thread, a consumer of a provided value inside a
//! provider that is itself unmounted, and a deferred value. A deferred
//! value arrives as a render, which an unmounted instance never runs, so
//! it is checked for delivery only; every other kind is also checked for
//! never delivering late, and
//! `every_kind_is_unmounted_while_its_work_is_pending` requires each of
//! them to be unmounted with its work pending often enough that the
//! property tests something.

use std::cell::{Cell, RefCell};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::{TestCaseError, TestRunner};
use rustnative_core::scheduler::{Scheduler, SleepFuture};
use rustnative_core::{
    Component, ComponentContext, Event, Node, NodeId, Size, SupervisionPolicy, SuspendRule, Window,
};
use rustnative_headless::{HeadlessApp, Query};

/// How a [`Worker`] starts its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Spawn,
    SpawnLocal,
    SpawnWith,
    Collect,
    Prepare,
    Supervised,
    Offload,
    Consumer,
    Deferred,
}

const KINDS: [Kind; 9] = [
    Kind::Spawn,
    Kind::SpawnLocal,
    Kind::SpawnWith,
    Kind::Collect,
    Kind::Prepare,
    Kind::Supervised,
    Kind::Offload,
    Kind::Consumer,
    Kind::Deferred,
];

/// The delays a mount may draw, in milliseconds.
const DELAYS: [u64; 5] = [10, 27, 44, 61, 78];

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
    Mounted(u32, Kind),
    Delivered(u32),
    Unmounted(u32),
}

#[derive(Clone)]
struct Journal {
    records: Rc<RefCell<Vec<Record>>>,
    next: Rc<Cell<u32>>,
    /// What the next mount starts, and its delay: set by the test before
    /// each click that mounts.
    plan: Rc<Cell<(Kind, u64)>>,
}

impl Default for Journal {
    fn default() -> Self {
        Self {
            records: Rc::default(),
            next: Rc::default(),
            plan: Rc::new(Cell::new((Kind::Spawn, DELAYS[0]))),
        }
    }
}

impl PartialEq for Journal {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.records, &other.records)
    }
}

/// What a provider gives its consumer: the consumer's delay.
#[derive(Debug, Clone, Copy)]
struct Provided(u64);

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
        journal.records.borrow_mut().push(Record::Mounted(id, kind));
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
        let (id, kind) = (self.id, self.props.2);
        let mut delay = Duration::from_millis(self.props.1);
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
        if kind == Kind::Consumer {
            // The delay comes from the provider this instance is mounted in.
            let provided = context.scoped::<Provided>();
            assert!(provided.is_some(), "a consumer is mounted inside its provider");
            delay = Duration::from_millis(provided.map_or(0, |provided| provided.0));
        }
        context.effect("work", (), move |effects| {
            let scope = effects.task_scope();
            match kind {
                Kind::Spawn | Kind::Consumer => {
                    let sleep = effects.sleep(delay);
                    effects.spawn(async move {
                        sleep.await;
                        id
                    });
                }
                Kind::SpawnLocal => {
                    // A `!Send` future: it holds an `Rc` across the await.
                    let (sleep, held) = (effects.sleep(delay), Rc::new(id));
                    scope.spawn_local(async move {
                        sleep.await;
                        *held
                    });
                }
                Kind::SpawnWith => {
                    let sleep = effects.sleep(delay);
                    scope.spawn_with(SuspendRule::Defer, async move {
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
                Kind::Offload => {
                    // Computed on the executor, awaited on the UI thread.
                    let (sleep, background) = (effects.sleep(delay), scope.background());
                    scope.spawn_local(async move {
                        background
                            .offload(async move {
                                sleep.await;
                                id
                            })
                            .await
                    });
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

/// Provides a value to the consumer it renders; unmounting the provider
/// unmounts the consumer with it.
struct Provider {
    props: (Journal, u64),
}

impl Component for Provider {
    type Props = (Journal, u64);
    type Message = ();
    fn new(props: (Journal, u64)) -> Self {
        Self { props }
    }
    fn props(&self) -> &(Journal, u64) {
        &self.props
    }
    fn set_props(&mut self, _: (Journal, u64)) {}
    fn view(&self) -> Node {
        Node::label("unused", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (journal, delay) = self.props.clone();
        context.provide_scoped(Provided(delay));
        let consumer =
            context.child_with_props("consumer", (journal, delay, Kind::Consumer), Worker::new);
        Node::column("provider", [consumer])
    }
    fn update(&mut self, _: Event) {}
}

struct Board {
    journal: Journal,
    slots: [Option<(Kind, u64)>; 3],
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
        for (slot, mounted) in self.slots.iter().enumerate() {
            if let Some((kind, delay)) = *mounted {
                // A fresh key per mount, so a remount is a new instance.
                let key = format!("worker-{slot}-{}", self.generation[slot]);
                let journal = self.journal.clone();
                children.push(if kind == Kind::Consumer {
                    context.child_with_props(key, (journal, delay), Provider::new)
                } else {
                    context.child_with_props(key, (journal, delay, kind), Worker::new)
                });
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
                    self.slots[slot] = Some(self.journal.plan.get());
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
enum Step {
    /// Toggles a slot; a mount starts `KINDS[.1]` with `DELAYS[.2]`.
    Toggle(usize, usize, usize),
    Advance(u64),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        (0..3_usize, 0..KINDS.len(), 0..DELAYS.len())
            .prop_map(|(slot, kind, delay)| Step::Toggle(slot, kind, delay)),
        (0..60_u64).prop_map(Step::Advance),
    ]
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    proptest::collection::vec(step(), 1..40)
}

/// Runs `steps`, checks the property, and returns the journal.
fn run(steps: &[Step]) -> Result<Vec<Record>, TestCaseError> {
    let journal = Journal::default();
    let root = journal.clone();
    let mut app = HeadlessApp::launch(Window::new("board", Size::new(300, 400)), move || {
        Board::new(root.clone())
    });
    for step in steps {
        match *step {
            Step::Toggle(slot, kind, delay) => {
                journal.plan.set((KINDS[kind], DELAYS[delay]));
                let clicked = app.click(&Query::key(format!("toggle-{slot}")));
                prop_assert!(clicked.is_ok(), "toggle-{slot}: {clicked:?}");
            }
            Step::Advance(ms) => app.advance(Duration::from_millis(ms)),
        }
    }
    // Let everything still pending come due, a delay armed during
    // the advance (a supervised restart's backoff) included.
    app.advance(Duration::from_millis(500));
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
        if let Record::Mounted(id, _) = record {
            let unmounted = records.contains(&Record::Unmounted(*id));
            let delivered = records.contains(&Record::Delivered(*id));
            prop_assert!(
                unmounted || delivered,
                "instance {id} neither delivered nor unmounted: {records:?}"
            );
        }
    }
    Ok(records)
}

/// How many instances of each kind unmounted before their work delivered —
/// the case the property exists for.
fn pending_at_unmount(records: &[Record], counts: &mut [u32; KINDS.len()]) {
    for record in records {
        if let Record::Mounted(id, kind) = record {
            let unmounted = records.iter().position(|record| *record == Record::Unmounted(*id));
            let delivered = records.iter().position(|record| *record == Record::Delivered(*id));
            if unmounted.is_some() && delivered.is_none_or(|delivered| Some(delivered) > unmounted)
            {
                if let Some(index) = KINDS.iter().position(|known| known == kind) {
                    counts[index] += 1;
                }
            }
        }
    }
}

// Selected by `-- property` (the nightly 100 000-case run).
mod property {
    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn no_task_delivers_after_its_owner_unmounts(steps in steps()) {
            run(&steps)?;
        }
    }
}

/// Fewest unmounts with work pending each kind must see in 64 fixed-seed
/// cases. Two kinds are excepted. Deferred: an unmounted instance never
/// renders, so its late delivery cannot be seen. Prepare: its work takes no
/// time, so it is delivered before any later step can unmount it. The
/// property still checks that neither delivers late.
const AT_LEAST: u32 = 5;

// U38 fix round 1 (review M1): the kind and the delay used to follow from
// a slot's mount count, so a kind was tried only on the mounts that count
// selected. The draw is fixed (deterministic) here, so the count is the
// same on every machine.
#[test]
fn every_kind_is_unmounted_while_its_work_is_pending() {
    let mut runner = TestRunner::deterministic();
    let mut counts = [0_u32; KINDS.len()];
    for _ in 0..64 {
        let steps = steps().new_tree(&mut runner).map(|tree| tree.current());
        let steps = steps.unwrap_or_else(|reason| panic!("no steps were drawn: {reason}"));
        let records = run(&steps).unwrap_or_else(|failure| panic!("{failure}"));
        pending_at_unmount(&records, &mut counts);
    }
    for (kind, count) in KINDS.iter().zip(counts) {
        if !matches!(kind, Kind::Deferred | Kind::Prepare) {
            assert!(
                count >= AT_LEAST,
                "{kind:?} was unmounted with its work pending {count} times in 64 cases, \
                 fewer than {AT_LEAST}: the property barely tests it ({counts:?})"
            );
        }
    }
}

// U35 fix round 1 (review L5): the case the stale seed was meant to keep —
// a supervised mount, then one advance — written out, so a change of the
// strategy cannot silently turn it into another case.
#[test]
fn a_supervised_mount_then_one_advance_delivers_or_unmounts() {
    let supervised = KINDS.iter().position(|kind| *kind == Kind::Supervised);
    let supervised = supervised.unwrap_or_else(|| panic!("Supervised is a kind"));
    for (index, delay) in DELAYS.iter().enumerate() {
        run(&[Step::Toggle(2, supervised, index), Step::Advance(10)])
            .unwrap_or_else(|failure| panic!("delay {delay}: {failure}"));
    }
}
