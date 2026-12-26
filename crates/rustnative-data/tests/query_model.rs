//! The query cache against a reference model (L8.11): random operations go
//! to a [`QueryClient`] and to a map that spells out the documented rules,
//! and after each one the two must agree on what is cached, what is being
//! fetched, and what every observer shows.
//!
//! The server answers with what it held when it was *asked*, so an answer is
//! as old as it can be: a result taken for newer than it is shows as a value
//! going backwards (L8-F13).
//!
//! The client outlives the component trees (windows) that use it: two open
//! and close at any point, and what was on their screens comes back with
//! them (U46 re-review N2-N4).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use proptest::prelude::*;
use rustnative_core::{
    Background, Component, ComponentContext, ComponentTree, Event, ManualExecutor, Node, Scheduler,
    Services, Theme,
};
use rustnative_data::{Query, QueryClient, QueryError, QueryKey, QueryState};

const KEYS: [[&str; 2]; 3] = [["a", "1"], ["a", "2"], ["b", "1"]];
const STALE: Duration = Duration::from_secs(10);
const RETAIN: Duration = Duration::from_secs(60);
/// How long data set under a key no query asked for is kept.
const UNCLAIMED: Duration = Duration::from_secs(300);

/// An observer: its window, which one there, and the index of the key it
/// asks for.
type Watch = (usize, usize, usize);

#[derive(Default)]
struct Server {
    values: [u64; 3],
    requests: BTreeMap<u64, Request>,
    asked: u64,
    /// The most requests in flight at once, by key.
    most: [usize; 3],
}

struct Request {
    key: usize,
    /// What the server held when it was asked.
    value: u64,
    answer: Option<bool>,
    waker: Option<Waker>,
}

thread_local! {
    static CLIENT: RefCell<Option<QueryClient>> = const { RefCell::new(None) };
    /// Each window's, also once it is closed.
    static BACKGROUNDS: RefCell<[Option<Background>; 2]> = const { RefCell::new([None, None]) };
    static SHOWN: RefCell<BTreeSet<Watch>> = const { RefCell::new(BTreeSet::new()) };
    /// Every render of an observer since the last look, with what it showed.
    static RENDERED: RefCell<Vec<(Watch, Option<u64>)>> = const { RefCell::new(Vec::new()) };
    static SERVER: RefCell<Server> = RefCell::new(Server::default());
}

fn client() -> QueryClient {
    CLIENT.with(|client| client.borrow().clone().unwrap())
}

/// The answer to one request; dropping it ends the request.
struct Answer(u64);

impl Answer {
    fn ask(key: usize) -> Self {
        SERVER.with(|server| {
            let mut server = server.borrow_mut();
            server.asked += 1;
            let (id, value) = (server.asked, server.values[key]);
            server.requests.insert(id, Request { key, value, answer: None, waker: None });
            let now = server.requests.values().filter(|request| request.key == key).count();
            server.most[key] = server.most[key].max(now);
            Self(id)
        })
    }
}

impl Future for Answer {
    type Output = Result<u64, QueryError>;
    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        SERVER.with(|server| {
            let mut server = server.borrow_mut();
            let request = server.requests.get_mut(&self.0).unwrap();
            match request.answer {
                Some(true) => Poll::Ready(Ok(request.value)),
                Some(false) => Poll::Ready(Err(QueryError::fatal("refused"))),
                None => {
                    request.waker = Some(context.waker().clone());
                    Poll::Pending
                }
            }
        })
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        // The thread's own end may drop a client after the server.
        SERVER.try_with(|server| server.borrow_mut().requests.remove(&self.0)).ok();
    }
}

fn query(key: usize) -> Query<u64> {
    Query::local(KEYS[key], move || Answer::ask(key)).stale_time(STALE).retain_time(RETAIN)
}

struct Root {
    window: usize,
}
impl Component for Root {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { window: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let background = context.background();
        BACKGROUNDS.with(|slots| slots.borrow_mut()[self.window] = Some(background));
        let children = shown_in(self.window)
            .into_iter()
            .map(|watch| {
                let key = format!("{}-{}", watch.1, watch.2);
                context.child_with_props::<Watcher, _>(key, watch, Watcher::new)
            })
            .collect::<Vec<_>>();
        Node::column("root", children)
    }
}

fn shown_in(window: usize) -> Vec<Watch> {
    let of_window = |watch: &Watch| watch.0 == window;
    SHOWN.with(|shown| shown.borrow().iter().copied().filter(of_window).collect())
}

struct Watcher {
    watch: Watch,
}
impl Component for Watcher {
    type Props = Watch;
    type Message = ();
    fn new(watch: Watch) -> Self {
        Self { watch }
    }
    fn props(&self) -> &Watch {
        &self.watch
    }
    fn set_props(&mut self, watch: Watch) {
        self.watch = watch;
    }
    fn view(&self) -> Node {
        Node::label("state", "")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let state = client().use_query(context, query(self.watch.2));
        let value = state.data().map(|value| **value);
        RENDERED.with(|rendered| rendered.borrow_mut().push((self.watch, value)));
        let text = match state {
            QueryState::Loading => "loading".to_owned(),
            QueryState::Empty => "empty".to_owned(),
            QueryState::Failure(_) => "failed".to_owned(),
            QueryState::Success(value) => format!("ok {value}"),
            QueryState::Refreshing(value) => format!("refreshing {value}"),
        };
        Node::label("state", text)
    }
}

// ---------------------------------------------------------------- model ----

/// What the client keeps for one key, by the documented rules.
#[derive(Debug, Default)]
struct Entry {
    value: Option<u64>,
    fetched_at: Option<Duration>,
    invalidated: bool,
    failed: bool,
    /// By window and slot.
    observers: BTreeSet<(usize, usize)>,
    in_flight: Option<InFlight>,
    /// When it is collected, if nothing observes it by then: not before the
    /// first time, and by the second. They differ once a window has closed,
    /// as its timers start again in the other one, and which it had is not
    /// the model's to say.
    collect_at: Option<(Duration, Duration)>,
    /// Whether a query asked for it, or it was only ever set.
    claimed: bool,
}

#[derive(Debug)]
struct InFlight {
    value: u64,
    invalidated: bool,
    written: bool,
}

#[derive(Default)]
struct Model {
    now: Duration,
    server: [u64; 3],
    entries: BTreeMap<usize, Entry>,
    fetches: u64,
    /// Which windows are open.
    open: [bool; 2],
}

impl Model {
    /// When something with nothing to observe it is collected: not while
    /// there is no window to run the timer.
    fn after(&self, time: Duration) -> Option<(Duration, Duration)> {
        let at = self.now + time;
        self.open.contains(&true).then_some((at, at))
    }

    fn open(&mut self, window: usize, shown: &[Watch]) {
        let first = !self.open.contains(&true);
        self.open[window] = true;
        if first {
            let (retained, unclaimed) = (self.after(RETAIN), self.after(UNCLAIMED));
            for entry in self.entries.values_mut() {
                entry.collect_at = if entry.claimed { retained } else { unclaimed };
            }
        }
        for watch in shown {
            self.observe(*watch);
        }
    }

    /// The window closed; `cut` are the keys whose request ended with it.
    fn close(&mut self, window: usize, shown: &[Watch], cut: &[usize]) {
        self.open[window] = false;
        for watch in shown {
            self.unobserve(*watch);
        }
        let (retained, unclaimed) = (self.after(RETAIN), self.after(UNCLAIMED));
        for (key, entry) in &mut self.entries {
            let restarted = if entry.claimed { retained } else { unclaimed };
            if cut.contains(key) {
                entry.in_flight = None;
                entry.collect_at = restarted;
            } else if let Some((first, _)) = entry.collect_at {
                entry.collect_at = restarted.map(|(_, last)| (first, last));
            }
        }
        for key in cut {
            // Asked again for the windows that are left.
            if !self.entries[key].observers.is_empty() {
                self.fetch(*key);
            }
        }
        if !self.open.contains(&true) {
            assert!(self.entries.values().all(|entry| entry.in_flight.is_none()));
        }
    }

    fn claim(&mut self, key: usize) -> &mut Entry {
        let entry = self.entries.entry(key).or_default();
        if !entry.claimed {
            entry.claimed = true;
            entry.collect_at = None;
        }
        entry
    }

    fn fetch(&mut self, key: usize) {
        let value = self.server[key];
        let entry = self.entries.get_mut(&key).unwrap();
        if entry.in_flight.is_none() {
            entry.in_flight = Some(InFlight { value, invalidated: false, written: false });
            self.fetches += 1;
        }
    }

    fn fetch_if_stale(&mut self, key: usize) {
        let entry = &self.entries[&key];
        let fresh = entry.value.is_some()
            && !entry.invalidated
            && entry.fetched_at.is_some_and(|at| self.now < at + STALE);
        if !fresh {
            self.fetch(key);
        }
    }

    fn observe(&mut self, (window, slot, key): Watch) {
        let entry = self.claim(key);
        entry.collect_at = None;
        if entry.observers.insert((window, slot)) {
            self.fetch_if_stale(key);
        }
    }

    fn unobserve(&mut self, (window, slot, key): Watch) {
        let until = self.after(RETAIN);
        let entry = self.entries.get_mut(&key).unwrap();
        entry.observers.remove(&(window, slot));
        if entry.observers.is_empty() {
            entry.in_flight = None;
            entry.collect_at = until;
        }
    }

    fn prefetch(&mut self, window: usize, key: usize) {
        self.claim(key);
        if self.open[window] {
            self.fetch_if_stale(key);
        }
        let until = self.after(RETAIN);
        self.entries.get_mut(&key).unwrap().collect_at = until;
    }

    fn invalidate(&mut self, prefix: &[&str]) {
        for (key, parts) in KEYS.iter().enumerate() {
            let Some(entry) = self.entries.get_mut(&key).filter(|entry| entry.claimed) else {
                continue;
            };
            if parts.starts_with(prefix) {
                entry.invalidated = true;
                if let Some(in_flight) = &mut entry.in_flight {
                    in_flight.invalidated = true;
                }
                if !entry.observers.is_empty() {
                    self.fetch(key);
                }
            }
        }
    }

    fn set(&mut self, key: usize) {
        self.server[key] += 1;
        let until = self.after(UNCLAIMED);
        let entry = self.entries.entry(key).or_default();
        entry.value = Some(self.server[key]);
        if let Some(in_flight) = &mut entry.in_flight {
            in_flight.written = true;
        }
        if !entry.claimed {
            entry.collect_at = until;
        }
    }

    fn complete(&mut self, key: usize, ok: bool) {
        let (now, until) = (self.now, self.after(RETAIN));
        let Some(entry) = self.entries.get_mut(&key) else { return };
        let Some(answer) = entry.in_flight.take() else { return };
        if ok {
            if !answer.written {
                entry.value = Some(answer.value);
                entry.failed = false;
            }
            if !answer.written && !answer.invalidated {
                entry.fetched_at = Some(now);
                entry.invalidated = false;
            }
        } else {
            entry.failed = true;
        }
        if entry.observers.is_empty() {
            entry.collect_at = until;
        } else if answer.invalidated || (ok && answer.written) {
            // What was written is a guess until the server is asked again.
            self.fetch(key);
        }
    }

    fn focus(&mut self) {
        let observed = self.entries.iter().filter(|(_, entry)| !entry.observers.is_empty());
        for key in observed.map(|(key, _)| *key).collect::<Vec<_>>() {
            self.fetch_if_stale(key);
        }
    }

    /// `kept` says whether the client still has what it may have collected.
    fn advance(&mut self, by: Duration, kept: impl Fn(usize) -> bool) {
        self.now += by;
        let now = self.now;
        for entry in self.entries.values_mut() {
            // Its timer finds a fetch or an observer, and that one's end
            // starts another.
            if entry.collect_at.is_some_and(|(_, last)| last <= now)
                && (entry.in_flight.is_some() || !entry.observers.is_empty())
            {
                entry.collect_at = None;
            }
        }
        self.entries.retain(|key, entry| match entry.collect_at {
            _ if entry.in_flight.is_some() || !entry.observers.is_empty() => true,
            Some((_, last)) if last <= now => false,
            Some((first, _)) if first <= now => kept(*key),
            _ => true,
        });
    }

    fn shows(&self, key: usize) -> String {
        let entry = &self.entries[&key];
        match (entry.value, &entry.in_flight) {
            (Some(value), Some(_)) => format!("refreshing {value}"),
            (Some(value), None) => format!("ok {value}"),
            (None, None) if entry.failed => "failed".to_owned(),
            (None, _) => "loading".to_owned(),
        }
    }
}

// ----------------------------------------------------------- operations ----

#[derive(Debug, Clone)]
enum Op {
    Observe(Watch),
    Unobserve(Watch),
    Prefetch(usize, usize),
    /// A window opens, with what was on its screen; or closes.
    Open(usize),
    Close(usize),
    /// The server answers the request in flight for the key.
    Complete(usize, bool),
    Invalidate(&'static [&'static str]),
    /// The server's value changes, and the client is told so.
    Commit(usize),
    /// The server's value changes to one the client sets itself.
    Set(usize),
    Focus,
    Advance(u64),
}

fn op() -> impl Strategy<Value = Op> {
    // Mostly the first window, so that enough happens in one.
    let window = || prop::sample::select(vec![0_usize, 0, 1]);
    let watch = move || (window(), 0..2_usize, 0..KEYS.len());
    let key = || 0..KEYS.len();
    prop_oneof![
        4 => watch().prop_map(Op::Observe),
        3 => watch().prop_map(Op::Unobserve),
        1 => (window(), key()).prop_map(|(window, key)| Op::Prefetch(window, key)),
        2 => (0..2_usize).prop_map(Op::Open),
        1 => (0..2_usize).prop_map(Op::Close),
        6 => (key(), prop::bool::weighted(0.8)).prop_map(|(key, ok)| Op::Complete(key, ok)),
        2 => prop::sample::select(vec![&["a"] as &[&str], &["a", "1"], &["b"], &["c"], &[]])
            .prop_map(Op::Invalidate),
        3 => key().prop_map(Op::Commit),
        2 => key().prop_map(Op::Set),
        1 => Just(Op::Focus),
        3 => prop::sample::select(vec![1_u64, 9, 10, 59, 60, 300]).prop_map(Op::Advance),
    ]
}

struct Harness {
    executor: ManualExecutor,
    trees: [Option<ComponentTree>; 2],
    model: Model,
    /// The newest value each key was shown with.
    newest: [u64; 3],
}

impl Harness {
    fn new() -> Self {
        CLIENT.with(|client| *client.borrow_mut() = Some(QueryClient::with_seed(7)));
        SHOWN.with(|shown| shown.borrow_mut().clear());
        RENDERED.with(|rendered| rendered.borrow_mut().clear());
        // After the last case's client, whose requests ended with it.
        SERVER.with(|server| drop(server.take()));
        let executor = ManualExecutor::new();
        let model = Model::default();
        let mut harness = Self { executor, trees: [None, None], model, newest: [0; 3] };
        // Both have been open, so that both have a `Background`.
        harness.open(1);
        harness.trees[1] = None;
        harness.model.open[1] = false;
        harness.open(0);
        harness
    }

    fn open(&mut self, window: usize) {
        if self.trees[window].is_some() {
            return;
        }
        self.trees[window] = Some(ComponentTree::with_scheduler(
            Root { window },
            Services::default(),
            Theme::default(),
            Scheduler::with_executor(Arc::new(self.executor.clone())),
        ));
        client().bind(BACKGROUNDS.with(|slots| slots.borrow()[window].clone().unwrap()));
        self.model.open(window, &shown_in(window));
    }

    fn close(&mut self, window: usize) {
        let requests = || {
            SERVER.with(|server| {
                server.borrow().requests.iter().map(|(id, r)| (*id, r.key)).collect()
            })
        };
        let before: BTreeMap<u64, usize> = requests();
        if self.trees[window].take().is_none() {
            return;
        }
        self.settle();
        let after = requests();
        let cut = before.iter().filter(|(id, _)| !after.contains_key(id));
        let cut = cut.map(|(_, key)| *key).collect::<Vec<_>>();
        self.model.close(window, &shown_in(window), &cut);
    }

    fn settle(&mut self) {
        for _ in 0..10 {
            self.executor.run_until_stalled();
            for tree in self.trees.iter_mut().flatten() {
                tree.pump_tasks();
            }
        }
    }

    /// Whether that changed what an open window shows.
    fn show(&mut self, watch: Watch, on: bool) -> bool {
        let changed = SHOWN.with(|shown| {
            let mut shown = shown.borrow_mut();
            if on { shown.insert(watch) } else { shown.remove(&watch) }
        });
        let Some(tree) = self.trees[watch.0].as_mut().filter(|_| changed) else { return false };
        tree.render().expect("the tree renders");
        true
    }

    fn apply(&mut self, op: &Op) {
        match *op {
            Op::Observe(watch) => {
                if self.show(watch, true) {
                    self.model.observe(watch);
                }
            }
            Op::Unobserve(watch) => {
                if self.show(watch, false) {
                    self.model.unobserve(watch);
                }
            }
            Op::Prefetch(window, key) => {
                let background = BACKGROUNDS.with(|slots| slots.borrow()[window].clone().unwrap());
                client().prefetch(&background, &query(key));
                self.model.prefetch(window, key);
            }
            Op::Open(window) => self.open(window),
            Op::Close(window) => self.close(window),
            Op::Complete(key, ok) => {
                let waker = SERVER.with(|server| {
                    let mut server = server.borrow_mut();
                    let request = server.requests.values_mut().find(|request| request.key == key);
                    request.and_then(|request| {
                        request.answer = Some(ok);
                        request.waker.take()
                    })
                });
                if let Some(waker) = waker {
                    waker.wake();
                }
                self.model.complete(key, ok);
            }
            Op::Invalidate(prefix) => {
                client().invalidate(QueryKey::new(prefix.iter().copied()));
                self.model.invalidate(prefix);
            }
            Op::Commit(key) => {
                SERVER.with(|server| server.borrow_mut().values[key] += 1);
                self.model.server[key] += 1;
                client().invalidate(KEYS[key]);
                self.model.invalidate(&KEYS[key]);
            }
            Op::Set(key) => {
                let value = SERVER.with(|server| {
                    let mut server = server.borrow_mut();
                    server.values[key] += 1;
                    server.values[key]
                });
                client().set_data(&QueryKey::from(KEYS[key]), value);
                self.model.set(key);
            }
            Op::Focus => {
                client().window_focused();
                self.model.focus();
            }
            Op::Advance(seconds) => {
                let by = Duration::from_secs(seconds);
                self.executor.advance(by);
                self.settle();
                self.model.advance(by, |key| {
                    client().data::<u64>(&QueryKey::from(KEYS[key])).is_some()
                        || client().contains(&QueryKey::from(KEYS[key]))
                });
            }
        }
        self.settle();
    }

    fn check(&mut self) {
        let shown = SHOWN.with(|shown| shown.borrow().clone());
        for (watch, value) in RENDERED.with(|rendered| std::mem::take(&mut *rendered.borrow_mut()))
        {
            let key = watch.2;
            assert!(shown.contains(&watch), "a cancelled observer of {key} rendered");
            if let Some(value) = value {
                assert!(value >= self.newest[key], "key {key} went back to {value}");
                self.newest[key] = value;
            }
        }
        for (window, tree) in self.trees.iter().enumerate() {
            let Some(tree) = tree else { continue };
            let mut labels = Vec::new();
            tree.view().visit(&mut |node, _, _| {
                if let Node::Label(label) = node {
                    labels.push(label.text().to_owned());
                }
            });
            let shown = shown_in(window);
            let expected = shown.iter().map(|watch| self.model.shows(watch.2)).collect::<Vec<_>>();
            assert_eq!(labels, expected, "what the observers {shown:?} show");
        }
        for (key, parts) in KEYS.iter().enumerate() {
            let parts = QueryKey::from(*parts);
            let entry = self.model.entries.get(&key);
            assert_eq!(
                client().contains(&parts),
                entry.is_some_and(|entry| entry.claimed),
                "whether query {key} is kept"
            );
            assert_eq!(
                client().data::<u64>(&parts).map(|value| *value),
                entry.and_then(|entry| entry.value),
                "the data of {key}"
            );
            let (now, most) = SERVER.with(|server| {
                let server = server.borrow();
                (server.requests.values().filter(|r| r.key == key).count(), server.most[key])
            });
            assert!(most <= 1, "{most} requests for {key} at once");
            let fetching = entry.is_some_and(|entry| entry.in_flight.is_some());
            assert_eq!(now == 1, fetching, "whether {key} is being fetched");
        }
        assert_eq!(client().fetch_count(), self.model.fetches, "fetches started");
    }
}

fn run(ops: &[Op]) {
    let mut harness = Harness::new();
    harness.settle();
    for op in ops {
        harness.apply(op);
        harness.check();
    }
    harness.apply(&Op::Open(0));
    harness.check();
    // Once the server has answered everything, and the window was looked at
    // again (so what failed is asked for again), what is on screen is what
    // the server holds. Nothing here says that anything changed: whatever
    // needs asking for is known already.
    for round in 0..4 {
        if round == 2 {
            harness.apply(&Op::Focus);
            harness.check();
        }
        for key in 0..KEYS.len() {
            harness.apply(&Op::Complete(key, true));
            harness.check();
        }
    }
    for key in 0..KEYS.len() {
        if harness.model.entries.get(&key).is_some_and(|entry| !entry.observers.is_empty()) {
            assert_eq!(harness.model.shows(key), format!("ok {}", harness.model.server[key]));
        }
    }
}

proptest! {
    #[test]
    fn the_query_cache_follows_its_reference_model(ops in prop::collection::vec(op(), 1..40)) {
        run(&ops);
    }
}

#[test]
fn a_commit_during_a_fetch_reaches_the_screen() {
    // L8-F13, as the model tells it.
    run(&[Op::Observe((0, 0, 0)), Op::Commit(0), Op::Complete(0, true), Op::Complete(0, true)]);
}

#[test]
fn data_set_during_a_fetch_is_not_replaced_by_its_older_answer() {
    // L8-F13, the same shape through `set_data`.
    run(&[Op::Observe((0, 0, 0)), Op::Set(0), Op::Complete(0, true)]);
}

#[test]
fn a_query_whose_answer_was_dropped_for_written_data_is_asked_again() {
    // U46 review M6: the model shared the client's mistake. The answer was
    // dropped, and nothing said that the query still needed one.
    let mut harness = Harness::new();
    harness.settle();
    for op in [Op::Observe((0, 0, 0)), Op::Set(0), Op::Complete(0, true)] {
        harness.apply(&op);
        harness.check();
    }
    assert_eq!(client().fetch_count(), 2);
}

#[test]
fn a_prefetched_result_is_kept_for_its_retention_time_from_its_arrival() {
    // L8-F16: the retention time used to run from the request, and a result
    // that took longer was kept for good.
    run(&[
        Op::Prefetch(0, 0),
        Op::Advance(60),
        Op::Complete(0, true),
        Op::Advance(59),
        Op::Advance(1),
    ]);
}

#[test]
fn a_fetch_cut_off_by_the_end_of_its_window_is_made_again() {
    // U46 re-review N3: for the next window to open...
    let closed = [Op::Observe((0, 0, 0)), Op::Close(0), Op::Open(0), Op::Complete(0, true)];
    run(&closed);
    // ...and for another one that is open, whichever closes first.
    for (stays, closes) in [(0, 1), (1, 0)] {
        run(&[
            Op::Open(1),
            Op::Observe((stays, 0, 0)),
            Op::Observe((closes, 0, 0)),
            Op::Close(closes),
            Op::Complete(0, true),
            Op::Close(stays),
        ]);
    }
}

#[test]
fn data_set_under_a_key_no_query_asks_for_is_collected() {
    run(&[Op::Set(0), Op::Advance(300)]);
}
