//! Which tasks a host waits for before it lets a tree go: those that what a
//! person did began, and not those a screen has by itself.

#![allow(
    clippy::unwrap_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rustnative_core::{
    Component, ComponentContext, ComponentTree, Event, HostWake, ManualExecutor, Node, NodeId,
    Priority, Resumed, Scheduler, Services, Store, SuspendRule, TaskHandle, Theme,
};

const SECOND: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(100);

/// What a click has it begin, in the render after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Begin {
    /// A task, and once that is done another.
    Save,
    /// A task on the tree's own thread, which begins another.
    Local,
    /// Work without a result, which sends a message, or writes to a store: at
    /// that a task begins.
    Sent,
    Wrote,
    /// A message that may wait.
    Later,
    /// More renders than one pump has, and a task in the last.
    Climb,
    Paused,
    Stream,
    Upkeep,
    Nothing,
}

const KINDS: [Begin; 10] = [
    Begin::Save,
    Begin::Local,
    Begin::Sent,
    Begin::Wrote,
    Begin::Later,
    Begin::Climb,
    Begin::Paused,
    Begin::Stream,
    Begin::Upkeep,
    Begin::Nothing,
];

/// How often a tree renders for [`Begin::Climb`].
const TOP: u32 = 200;

/// It has a clock too, whose ticks are results, or what `clock` says.
#[derive(Default)]
struct Form {
    clock: Option<Begin>,
    ticked: Option<Store<u32>>,
    height: Option<Store<u32>>,
    begin: Option<Begin>,
    ticks: u32,
    saved: u32,
    told: u32,
    tell: bool,
    written: Option<Store<u32>>,
    seen: u32,
    last: Option<TaskHandle>,
}

enum Heard {
    Tick,
    Begun,
    Saved,
    Told,
}

/// A stream that nothing comes from.
struct Silent;

impl futures_core::Stream for Silent {
    type Item = Heard;
    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Heard>> {
        std::task::Poll::Pending
    }
}

impl Component for Form {
    type Props = ();
    type Message = Heard;
    fn new((): ()) -> Self {
        Self::default()
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let shown = format!("{} {} {}", self.ticks, self.saved, self.told);
        let keys = KINDS.iter().map(|kind| format!("{kind:?}")).chain(["cancel".to_owned()]);
        let buttons = keys.map(|key| Node::button(key.as_str(), "Press"));
        Node::column("form", std::iter::once(Node::label("shown", shown)).chain(buttons))
    }
    fn render(&mut self, context: &mut ComponentContext<'_, Heard>) -> Node {
        let ticked = self.ticked.get_or_insert_with(|| Store::new("ticked", 0)).clone();
        let written = context.select(&ticked, |ticked| *ticked);
        let (clock, background) = (self.clock, context.task_scope().background());
        let callback = context.callback();
        if clock == Some(Begin::Wrote) {
            self.ticks = written;
        }
        context.effect("clock", self.ticks, move |effect| {
            let tick = effect.sleep(TICK);
            match clock {
                None => {
                    effect.spawn(async move {
                        tick.await;
                        Heard::Tick
                    });
                }
                Some(Begin::Wrote) => {
                    background.spawn_local(async move {
                        tick.await;
                        ticked.update(|ticked| *ticked += 1);
                    });
                }
                Some(_) => {
                    background.spawn_local(async move {
                        tick.await;
                        callback.send(Heard::Tick);
                    });
                }
            }
            Box::new(|| {})
        });
        let written = self.written.get_or_insert_with(|| Store::new("written", 0)).clone();
        let seen = context.select(&written, |written| *written);
        if seen != self.seen {
            (self.seen, self.saved, self.tell) = (seen, self.saved + 1, true);
        }
        let (scope, callback) = (context.task_scope(), context.callback());
        let second = context.sleep(SECOND);
        let height = self.height.get_or_insert_with(|| Store::new("height", 0)).clone();
        match context.select(&height, |height| *height) {
            0 => {}
            TOP => {
                height.set(0);
                context.spawn(async move {
                    second.await;
                    Heard::Saved
                });
                return self.view();
            }
            at => height.set(at + 1),
        }
        if std::mem::take(&mut self.tell) {
            context.spawn(async move {
                second.await;
                Heard::Told
            });
            return self.view();
        }
        self.last = match self.begin.take() {
            None | Some(Begin::Nothing) => return self.view(),
            Some(Begin::Save) => Some(context.spawn(async move {
                second.await;
                Heard::Saved
            })),
            Some(Begin::Local) => {
                let inside = scope.clone();
                Some(context.spawn_local(async move {
                    inside.spawn(async move {
                        second.await;
                        Heard::Told
                    });
                    Heard::Begun
                }))
            }
            Some(Begin::Sent) => Some(scope.background().spawn_local(async move {
                second.await;
                callback.send(Heard::Saved);
            })),
            Some(Begin::Wrote) => Some(scope.background().spawn_local(async move {
                second.await;
                written.update(|written| *written += 1);
            })),
            Some(Begin::Later) => {
                callback.send_with(Priority::Deferrable, Heard::Saved);
                None
            }
            Some(Begin::Climb) => {
                height.set(1);
                None
            }
            Some(Begin::Paused) => Some(scope.spawn_with(SuspendRule::Defer, async move {
                second.await;
                Heard::Saved
            })),
            Some(Begin::Stream) => Some(scope.collect(Silent, |heard| heard)),
            Some(Begin::Upkeep) => Some(scope.background().spawn_upkeep(std::future::pending())),
        };
        self.view()
    }
    fn message(&mut self, heard: Heard) {
        match heard {
            Heard::Tick => self.ticks += 1,
            Heard::Begun => {}
            Heard::Saved => (self.saved, self.tell) = (self.saved + 1, true),
            Heard::Told => self.told += 1,
        }
    }
    fn update(&mut self, event: Event) {
        if event.target() == Some(NodeId::from_key("cancel")) {
            self.last.take().unwrap().cancel();
        }
        self.begin = KINDS
            .into_iter()
            .find(|kind| event.target() == Some(NodeId::from_key(&format!("{kind:?}"))));
    }
}

/// Whether the clock went on, and what a click began too.
fn both_changed(before: &str, after: &str) -> bool {
    let (ticks, rest) = before.split_once(' ').unwrap();
    let (now, rest_now) = after.split_once(' ').unwrap();
    ticks != now && rest != rest_now
}

struct Desk {
    tree: ComponentTree,
    executor: ManualExecutor,
    /// Whether a tick and an end of what a click began came in one pump, and
    /// whether they came at the same time.
    met: [bool; 2],
}

impl Desk {
    fn new() -> Self {
        Self::with_clock(None)
    }

    fn with_clock(clock: Option<Begin>) -> Self {
        let executor = ManualExecutor::new();
        let tree = ComponentTree::with_scheduler(
            Form { clock, ..Form::default() },
            Services::default(),
            Theme::default(),
            Scheduler::with_executor(Arc::new(executor.clone())),
        );
        let mut desk = Self { tree, executor, met: [false; 2] };
        // A task on the tree's own thread first runs in a pump.
        desk.tree.pump_tasks();
        desk.executor.run_until_stalled();
        desk
    }

    /// A person's click, or the same of nobody's.
    fn click(&mut self, key: &str, person: bool) {
        let click = Event::Click { target: NodeId::from_key(key) };
        if person {
            self.tree.tracking_work(|tree| tree.dispatch(click));
        } else {
            self.tree.dispatch(click);
        }
        // A sleep is counted from when its task first runs.
        self.executor.run_until_stalled();
    }

    /// Lets `ticks` of the clock go by, and says whether there was tracked
    /// work after each.
    fn pass(&mut self, ticks: u32) -> Vec<bool> {
        let mut had = Vec::new();
        for _ in 0..ticks {
            self.executor.advance(TICK);
            self.executor.run_until_stalled();
            let before = self.shown();
            self.tree.pump_tasks();
            self.met[0] |= both_changed(&before, &self.shown());
            while self.tree.has_ready_tasks() {
                self.tree.pump_tasks();
            }
            self.met[1] |= both_changed(&before, &self.shown());
            self.tree.pump_deferred();
            self.executor.run_until_stalled();
            had.push(self.tree.has_tracked_work());
        }
        had
    }

    fn shown(&self) -> String {
        let mut shown = String::new();
        self.tree.view().visit(&mut |node, _, _| {
            if let Node::Label(label) = node {
                label.text().clone_into(&mut shown);
            }
        });
        shown
    }
}

#[test]
fn what_a_click_began_is_followed_to_its_end_and_a_clock_is_not() {
    let mut desk = Desk::new();
    desk.click("Nothing", true);
    desk.click("Save", false);
    assert!(!desk.tree.has_tracked_work(), "nobody asked for it, or it began nothing");
    assert_eq!(desk.pass(30), [false; 30]);
    assert_eq!(desk.shown(), "30 1 1", "the clock, the save, and what came after it");

    desk.click("Save", true);
    assert!(desk.tree.has_tracked_work());
    assert_eq!(desk.pass(15), [true; 15], "also when the save is done: it began one more");
    assert_eq!(desk.shown(), "45 2 1");
    desk.pass(10);
    assert_eq!(desk.shown(), "55 2 2");
    assert!(!desk.tree.has_tracked_work(), "all is done, and the clock goes on");
    assert_eq!(desk.pass(20), [false; 20]);
}

#[test]
fn a_task_on_the_trees_thread_hands_it_on_and_what_pauses_is_not_waited_for() {
    let mut desk = Desk::new();
    desk.click("Local", true);
    assert!(desk.tree.has_tracked_work());
    assert_eq!(desk.pass(5), [true; 5], "it is done, and what it began is not");
    desk.pass(10);
    assert!(!desk.tree.has_tracked_work());
    for kind in ["Paused", "Stream", "Upkeep"] {
        desk.click(kind, true);
        assert!(!desk.tree.has_tracked_work(), "{kind}");
        assert_eq!(desk.pass(3), [false; 3], "{kind}");
    }
}

#[test]
fn what_followed_work_sends_or_writes_is_followed_on() {
    for kind in ["Sent", "Wrote", "Later", "Climb"].into_iter().take(if cfg!(miri) { 1 } else { 4 })
    {
        let mut desk = Desk::new();
        desk.click(kind, true);
        assert!(desk.tree.has_tracked_work(), "{kind}");
        assert_eq!(desk.pass(8), [true; 8], "{kind}");
        desk.pass(20);
        assert!(desk.shown().ends_with(" 1 1"), "{kind}: {}", desk.shown());
        assert_eq!(desk.pass(15), [false; 15], "{kind}: all is done, and the clock goes on");
        desk.click(kind, false);
        assert_eq!(desk.pass(30), [false; 30], "{kind}: nobody asked for it");
    }
}

// Every end of such work comes together with a tick. Were it rendered with it,
// the next tick would be followed, and the one after that, for good.
#[test]
fn a_clock_that_ticks_as_followed_work_ends_is_not_followed_from_then_on() {
    for (at, clock) in [None, Some(Begin::Sent), Some(Begin::Wrote)].into_iter().enumerate() {
        for (of, kind) in ["Save", "Local", "Sent", "Wrote", "Later"].into_iter().enumerate() {
            // Two of them for Miri, where each takes most of a minute.
            if cfg!(miri) && (at == 0 || of != 2 * at) {
                continue;
            }
            let mut desk = Desk::with_clock(clock);
            assert_eq!(desk.pass(3), [false; 3], "{clock:?} {kind}");
            desk.click(kind, true);
            assert_eq!(desk.pass(8), [true; 8], "{clock:?} {kind}");
            desk.pass(14);
            assert_eq!(desk.pass(20), [false; 20], "{clock:?} {kind}: all is done");
            assert!(desk.shown().starts_with("45 "), "{clock:?} {kind}: {}", desk.shown());
            // What two write to stores is shown one after the other.
            let met = [desk.met[0] || clock == Some(Begin::Wrote), desk.met[1]];
            assert_eq!(met, [true; 2], "{clock:?} {kind}: they never came together");
        }
    }
}

// What a clock did just before a click is not shown with what the click does.
#[test]
fn what_waits_to_be_shown_when_a_person_acts_is_not_followed() {
    // For Miri one clock and two kinds.
    let (clocks, kinds) = if cfg!(miri) { (1, 2) } else { (2, 3) };
    for clock in [Some(Begin::Sent), Some(Begin::Wrote)].into_iter().take(clocks) {
        let mut desk = Desk::with_clock(clock);
        desk.tree.scheduler().set_host(HostWake::new(|| {}, || Resumed::Queued));
        desk.pass(3);
        for kind in ["Nothing", "Save", "Wrote"].into_iter().take(kinds) {
            desk.executor.advance(TICK);
            desk.click(kind, true);
            desk.pass(25);
            assert_eq!(desk.pass(10), [false; 10], "{clock:?} {kind}");
        }
    }
}

// Whoever waits for the last one sleeps until there is something to do.
#[test]
fn the_host_is_woken_when_the_last_one_is_cancelled() {
    let wakes_of = |person| {
        let mut desk = Desk::new();
        let wakes = Arc::<AtomicUsize>::default();
        let count = Arc::clone(&wakes);
        desk.tree.scheduler().set_host(HostWake::new(
            move || {
                count.fetch_add(1, Ordering::SeqCst);
            },
            || Resumed::Queued,
        ));
        desk.click("Save", person);
        assert_eq!(desk.tree.has_tracked_work(), person);
        let before = wakes.load(Ordering::SeqCst);
        desk.click("cancel", false);
        assert!(!desk.tree.has_tracked_work());
        wakes.load(Ordering::SeqCst) - before
    };
    assert_eq!(wakes_of(true), wakes_of(false) + 1, "once more than for one nobody waits for");
}
