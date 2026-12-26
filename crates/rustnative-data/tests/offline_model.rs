//! The offline queue under a crash at every point (L8.5): a run of the
//! application, with two clients on one store, of one process (its windows)
//! or of two, is ended before each
//! write to the store, before each request reaches the server, and before
//! each answer reaches the application, and the next run must finish what it
//! left. Every mutation the person made is run once, in the order its client
//! made them, under one idempotency key for each request it stands for, and
//! never as another person. The clients outlive the component trees they work
//! in: those end and begin at any point too, two at a time, and once one is
//! open and the network up, a run that did not crash has nothing left to send.
//!
//! Time is the scheduler's, which only moves when a test waits: the store
//! shows the clients its times that much earlier, so a claim lapses and a
//! mutation expires in virtual time. A mutation that expired before it was
//! run, or was given up, need not run.
//!
//! A server's half — running a key's write once — is
//! `rustnative-server/tests/deferred.rs`; a write torn half way through is
//! `FileStateStore`'s (`rustnative-core/tests/state_formats.rs`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use proptest::prelude::*;
use rustnative_core::{
    Background, Component, ComponentContext, ComponentTree, Event, ManualExecutor,
    MemoryStateStore, Node, Scheduler, ServiceError, Services, StateChange, StateStore, Theme,
};
use rustnative_data::mutation::Process as ProcessId;
use rustnative_data::{
    ConflictPolicy, Mutation, MutationError, MutationRequest, Owner, QueryClient,
};

/// How many more steps the process lives; `None` once it has crashed.
struct Fuse(Mutex<Option<usize>>);

impl Fuse {
    fn new(steps: usize) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Some(steps))))
    }

    /// Takes a step; `false` when the process ended before it.
    fn step(&self) -> bool {
        let mut left = self.0.lock();
        *left = left.and_then(|left| left.checked_sub(1));
        left.is_some()
    }

    fn crashed(&self) -> bool {
        self.0.lock().is_none()
    }
}

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;

/// The seconds that have passed, in this run and the one before it.
#[derive(Clone, Default)]
struct Clock(Arc<AtomicU64>);

impl Clock {
    fn now(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
    fn pass(&self, seconds: u64) {
        self.0.fetch_add(seconds, Ordering::SeqCst);
    }
}

/// A stored queue with its times moved.
fn moved(queue: &[u8], move_by: impl Fn(u64) -> u64) -> Vec<u8> {
    let mut queue: serde_json::Value = serde_json::from_slice(queue).unwrap();
    for entry in queue["mutations"].as_array_mut().unwrap() {
        for time in ["/expires", "/claim/until"] {
            if let Some(time) = entry.pointer_mut(time) {
                *time = move_by(time.as_u64().unwrap()).into();
            }
        }
    }
    serde_json::to_vec(&queue).unwrap()
}

/// The store on disk: a crashed process writes nothing more. Its times are as
/// late as the clients' own, which are real, and what has passed.
struct Disk {
    files: MemoryStateStore,
    fuse: Arc<Fuse>,
    clock: Clock,
}

impl StateStore for Disk {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.files.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        if self.fuse.step() { self.files.save(key, value) } else { Err(ServiceError::new("dead")) }
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        if self.fuse.step() { self.files.remove(key) } else { Err(ServiceError::new("dead")) }
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        let mut dead = Ok(());
        let passed = self.clock.now() * 1000;
        self.files.update(key, &mut |stored| {
            let stored = stored.map(|queue| moved(queue, |time| time.saturating_sub(passed)));
            match change(stored.as_deref()) {
                StateChange::Keep => StateChange::Keep,
                write if self.fuse.step() => match write {
                    StateChange::Save(queue) => {
                        StateChange::Save(moved(&queue, |time| time + passed))
                    }
                    other => other,
                },
                _ => {
                    dead = Err(ServiceError::new("dead"));
                    StateChange::Keep
                }
            }
        })?;
        dead
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Network {
    #[default]
    Up,
    /// Requests do not arrive.
    Down,
    /// Requests arrive and run; their answers do not come back.
    LosesAnswers,
    /// Requests arrive and are turned away, to be sent again later.
    Busy,
    /// Requests arrive and run, and are never answered.
    Hangs,
}

/// What the server makes of a mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Kind {
    Fine,
    /// Never accepted.
    Refused,
    /// In conflict, unless it is forced.
    Conflicting,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Item {
    /// Which client made it, and its place among that client's.
    maker: usize,
    place: u64,
    kind: Kind,
}

type Id = (usize, u64);

/// A server that answers each idempotency key once, and repeats the answer.
#[derive(Default)]
struct Server {
    network: Network,
    answers: BTreeMap<String, Result<(), MutationError>>,
    /// What was run, in order.
    effects: Vec<Id>,
    /// Every key each mutation was sent under, and as whom.
    keys: BTreeMap<(Id, bool), BTreeSet<String>>,
    owners: BTreeMap<Id, BTreeSet<Option<String>>>,
    /// The requests not answered yet: whose, of which mutation, since when.
    running: Vec<(usize, Id, u64)>,
    /// The mutations that two clients were sending at once, with neither
    /// claim old enough to have lapsed.
    twice: Vec<Id>,
}

/// A request on its way, until it is answered or given up.
struct Running(Arc<Mutex<Server>>, (usize, Id, u64));

impl Running {
    fn start(server: &Arc<Mutex<Server>>, client: usize, id: Id, now: u64) -> Self {
        let one = (client, id, now);
        let mut running = server.lock();
        let beside = running
            .running
            .iter()
            .any(|(by, other, since)| *by != client && *other == id && now - since < 30);
        if beside {
            running.twice.push(id);
        }
        running.running.push(one);
        drop(running);
        Self(Arc::clone(server), one)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut server = self.0.lock();
        let at = server.running.iter().position(|one| *one == self.1);
        if let Some(at) = at {
            server.running.remove(at);
        }
    }
}

fn item(request: &MutationRequest) -> (Id, Kind) {
    let item: Item = serde_json::from_value(request.payload.clone()).unwrap();
    ((item.maker, item.place), item.kind)
}

impl Server {
    fn answer(&mut self, request: &MutationRequest) -> Result<(), MutationError> {
        let (id, kind) = item(request);
        self.keys.entry((id, request.force)).or_default().insert(request.key.clone());
        self.owners.entry(id).or_default().insert(request.owner.clone());
        if let Some(answer) = self.answers.get(&request.key) {
            return answer.clone();
        }
        let answer = match kind {
            Kind::Refused => Err(MutationError::Rejected("no".into())),
            Kind::Conflicting if !request.force => Err(MutationError::Conflict { server: None }),
            Kind::Fine | Kind::Conflicting => {
                self.effects.push(id);
                Ok(())
            }
        };
        self.answers.insert(request.key.clone(), answer.clone());
        answer
    }
}

thread_local! {
    static BACKGROUND: RefCell<Option<Background>> = const { RefCell::new(None) };
}

struct Host;
impl Component for Host {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("host", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        BACKGROUND.with(|slot| *slot.borrow_mut() = Some(context.background()));
        self.view()
    }
}

fn person(index: usize) -> Owner {
    Owner::Principal(format!("person {index}"))
}

/// One run of the application. Ending it drops its tasks with its tree, as a
/// tree does since U35.
struct Process {
    executor: ManualExecutor,
    /// The windows that are open; both clients work in either.
    trees: [Option<ComponentTree>; 2],
    clients: [QueryClient; 2],
    clock: Clock,
}

impl Process {
    fn start(
        files: &MemoryStateStore,
        server: &Arc<Mutex<Server>>,
        fuse: &Arc<Fuse>,
        clock: &Clock,
        owner: usize,
        apart: bool,
    ) -> Self {
        // A run is another process than the one before it.
        let process = ProcessId::another();
        let clients = [0, 1].map(|by| {
            let process = if apart { ProcessId::another() } else { Arc::clone(&process) };
            let disk = Disk { files: files.clone(), fuse: Arc::clone(fuse), clock: clock.clone() };
            let client = QueryClient::new()
                .in_process(process)
                .with_offline_queue(Arc::new(disk), ConflictPolicy::ClientWins);
            let (server, fuse, clock) = (Arc::clone(server), Arc::clone(fuse), clock.clone());
            client.register_mutation("add", move |request| {
                let (server, fuse, clock) = (Arc::clone(&server), Arc::clone(&fuse), clock.clone());
                async move {
                    let _running = Running::start(&server, by, item(&request).0, clock.now());
                    if !fuse.step() {
                        std::future::pending::<()>().await;
                    }
                    let (network, answer) = {
                        let mut server = server.lock();
                        let arrives = !matches!(server.network, Network::Down | Network::Busy);
                        let answer = arrives.then(|| server.answer(&request));
                        (server.network, answer)
                    };
                    if !fuse.step() {
                        std::future::pending::<()>().await;
                    }
                    match (network, answer) {
                        (Network::Up, Some(answer)) => answer,
                        (Network::Hangs, _) => std::future::pending().await,
                        (Network::Busy, _) => Err(MutationError::NotYet("busy".into())),
                        _ => Err(MutationError::Unreachable("no answer".into())),
                    }
                }
            });
            client.set_owner(person(owner));
            client
        });
        let executor = ManualExecutor::new();
        let mut process = Self { executor, trees: [None, None], clients, clock: clock.clone() };
        process.open(0);
        process
    }

    fn open(&mut self, window: usize) {
        if self.trees[window].is_some() {
            return;
        }
        self.trees[window] = Some(ComponentTree::with_scheduler(
            Host,
            Services::default(),
            Theme::default(),
            Scheduler::with_executor(Arc::new(self.executor.clone())),
        ));
        for client in &self.clients {
            client.bind(BACKGROUND.with(|slot| slot.borrow().clone().unwrap()));
        }
    }

    fn step(&mut self) {
        self.executor.run_until_stalled();
        for tree in self.trees.iter_mut().flatten() {
            tree.pump_tasks();
        }
    }

    fn settle(&mut self) {
        for _ in 0..40 {
            self.step();
        }
    }

    fn wait(&mut self, seconds: u64) {
        self.clock.pass(seconds);
        self.executor.advance(Duration::from_secs(seconds));
        self.settle();
    }

    /// What is said to hold a client's queue up is the one the others wait
    /// for (U46 re-review 2 P2).
    fn check_held_up(&self) {
        let first_key = |key: &str| key.trim_end_matches("-forced").to_owned();
        for client in &self.clients {
            let held_up = client.store().read(|cache| cache.held_up().map(|held| held.key.clone()));
            let Some(held_up) = held_up else { continue };
            let queued = client.queued_mutations();
            let first = queued.first().map(|queued| first_key(&queued.key));
            assert_eq!(first, Some(first_key(&held_up)), "the rest waits for the one held up");
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Op {
    /// One of the clients makes a mutation.
    Mutate(usize, Kind),
    /// A client learns whether the network is reachable.
    Online(usize, bool),
    Network(Network),
    /// Someone else signs in, in both windows.
    SignIn(usize),
    /// A window opens, or is closed; the clients stay.
    Open(usize),
    Close(usize),
    /// One round of the tasks that can run.
    Step,
    Settle,
    /// So many seconds pass at once, as while a computer sleeps.
    Wait(u64),
    /// The person gives up the oldest mutation a client shows.
    Discard(usize),
}

/// Runs `ops` in a process, or with each client in one of its own (`apart`),
/// that crashes after `steps` steps, then a second one to the end; whether
/// the first got through without crashing.
fn crash_after(steps: usize, ops: &[Op], apart: bool) -> bool {
    // How long the second run takes, at most.
    const NEXT_RUN: [u64; 4] = [31; 4];
    let clock = Clock::default();
    let files = MemoryStateStore::new();
    let server = Arc::new(Mutex::new(Server::default()));
    let fuse = Fuse::new(steps);
    let mut owner = 0;
    let mut made = [0_u64; 2];
    let mut makers = BTreeMap::new();
    // Made in a living process by who is signed in at the end, and when, and
    // neither given up nor expired since.
    let mut kept = BTreeMap::new();
    let mut process = Process::start(&files, &server, &fuse, &clock, owner, apart);
    let finish = [
        Op::Network(Network::Up),
        Op::Open(0),
        Op::Online(0, true),
        Op::Online(1, true),
        Op::Settle,
        // The longest wait before a mutation is sent again, by either client,
        // and before the other sees it.
        Op::Wait(HOUR),
        Op::Wait(HOUR),
        Op::Wait(HOUR),
    ];
    for op in ops.iter().chain(&finish) {
        if fuse.crashed() {
            break;
        }
        match *op {
            Op::Mutate(maker, kind) => {
                let item = Item { maker, place: made[maker], kind };
                made[maker] += 1;
                makers.insert((maker, item.place), owner);
                process.clients[maker].mutate(Mutation::new("add", item));
                // The call returned in a living process: it is made.
                if !fuse.crashed() {
                    kept.insert((maker, item.place), (kind, clock.now()));
                }
            }
            Op::Online(client, online) => process.clients[client].set_online(online),
            Op::Network(network) => server.lock().network = network,
            Op::SignIn(person_index) => {
                if person_index != owner {
                    owner = person_index;
                    // What the one before had not sent is dropped.
                    kept.clear();
                }
                for client in &process.clients {
                    client.set_owner(person(owner));
                }
            }
            Op::Open(window) => process.open(window),
            Op::Close(window) => drop(process.trees[window].take()),
            Op::Step => process.step(),
            Op::Settle => process.settle(),
            Op::Wait(seconds) => {
                process.wait(seconds);
                let server = server.lock();
                kept.retain(|id, (kind, made)| {
                    let age = clock.now() - *made + NEXT_RUN.iter().sum::<u64>();
                    let refused = *kind == Kind::Refused && server.keys.contains_key(&(*id, false));
                    age < DAY || refused || server.effects.contains(id)
                });
            }
            Op::Discard(client) => {
                let client = &process.clients[client];
                if let Some(oldest) = client.queued_mutations().first() {
                    let oldest_item: Item = serde_json::from_value(oldest.payload.clone()).unwrap();
                    kept.remove(&(oldest_item.maker, oldest_item.place));
                    assert!(client.discard(&oldest.key), "it was shown");
                }
            }
        }
        if !fuse.crashed() {
            process.check_held_up();
        }
    }
    let survived = !fuse.crashed();
    if survived {
        let left = process.clients.iter().flat_map(QueryClient::queued_mutations);
        assert_eq!(left.collect::<Vec<_>>(), [], "nothing is held up for good");
    }
    drop(process);

    server.lock().network = Network::Up;
    server.lock().running.clear();
    let mut next = Process::start(&files, &server, &Fuse::new(usize::MAX), &clock, owner, apart);
    next.settle();
    // What the first run claimed, it holds for half a minute.
    for seconds in NEXT_RUN {
        next.wait(seconds);
    }
    let left = next.clients.iter().flat_map(QueryClient::queued_mutations);
    let left = left.filter(|queued| queued.owner == person(owner)).collect::<Vec<_>>();
    assert_eq!(left, [], "everything left is sent (step {steps})");
    let server = server.lock();
    assert_eq!(server.twice, [], "each is sent by one client at a time (step {steps})");
    for maker in 0..2 {
        let places = server.effects.iter().filter(|(by, _)| *by == maker);
        let places = places.map(|(_, place)| *place).collect::<Vec<_>>();
        let in_order = places.windows(2).all(|pair| pair[0] < pair[1]);
        assert!(in_order, "client {maker}'s run once and in order: {places:?} (step {steps})");
    }
    for (id, (kind, _)) in kept {
        let ran = server.effects.contains(&id);
        assert_eq!(ran, kind != Kind::Refused, "whether {id:?} ran (step {steps})");
        assert!(server.keys.contains_key(&(id, false)), "{id:?} is lost (step {steps})");
    }
    let mut every = BTreeSet::new();
    for (request, keys) in &server.keys {
        assert_eq!(keys.len(), 1, "{request:?} was sent under one key (step {steps})");
        assert!(every.insert(keys), "and {request:?} shares it with none (step {steps})");
    }
    for (id, owners) in &server.owners {
        let maker = Some(format!("person {}", makers[id]));
        assert!(owners.iter().eq([&maker]), "{id:?} was sent as {owners:?} (step {steps})");
    }
    survived
}

fn crash_everywhere(ops: &[Op]) {
    for apart in [false, true] {
        let survived = (0..2000).any(|steps| crash_after(steps, ops, apart));
        assert!(survived, "a run of a few operations ends");
    }
}

#[test]
fn a_mutation_being_sent_when_the_application_ends_is_not_lost() {
    // L8.5: made online, it was in memory alone until it was answered.
    crash_everywhere(&[Op::Mutate(0, Kind::Fine), Op::Settle]);
}

#[test]
fn queued_mutations_survive_a_crash_at_every_point_of_their_replay() {
    crash_everywhere(&[
        Op::Online(0, false),
        Op::Mutate(0, Kind::Fine),
        Op::Mutate(0, Kind::Fine),
        Op::Network(Network::LosesAnswers),
        Op::Online(0, true),
        Op::Settle,
        Op::Network(Network::Up),
        Op::Online(0, true),
        Op::Settle,
    ]);
}

#[test]
fn two_clients_interleaved_at_every_step_lose_and_repeat_nothing() {
    // U46 review H2: each wrote the queue it remembered over the other's.
    let mut ops = Vec::new();
    for round in 0..3 {
        for client in 0..2 {
            ops.extend([Op::Mutate(client, Kind::Fine), Op::Step]);
            if round == 1 {
                ops.push(Op::Mutate(client, Kind::Conflicting));
            }
        }
    }
    ops.push(Op::Settle);
    crash_everywhere(&ops);
}

#[test]
fn a_forced_write_survives_a_crash_at_every_point() {
    // U46 review H1 with M1
    crash_everywhere(&[
        Op::Mutate(0, Kind::Conflicting),
        Op::Mutate(0, Kind::Fine),
        Op::Network(Network::LosesAnswers),
        Op::Settle,
        Op::Network(Network::Up),
        Op::Online(0, true),
        Op::Settle,
    ]);
}

#[test]
fn a_client_outlives_its_trees_at_every_step() {
    // U46 re-review N2-N4: what a tree was doing for the client when it
    // ended held the queue up for good.
    let mut ops = vec![Op::Mutate(0, Kind::Fine), Op::Step, Op::Close(0)];
    ops.extend([Op::Mutate(0, Kind::Conflicting), Op::Mutate(1, Kind::Fine), Op::Open(1)]);
    for (opens, closes) in [(0, 1), (1, 0)] {
        ops.extend([Op::Step, Op::Mutate(opens, Kind::Fine), Op::Open(opens), Op::Step]);
        ops.extend([Op::Step, Op::Close(closes), Op::Step]);
    }
    crash_everywhere(&ops);
}

#[test]
fn what_a_client_makes_next_waits_for_what_another_took_over() {
    // Its first mutation is the other client's to send, once their tree ended
    // and that one was the first in the next: the second must not overtake.
    crash_everywhere(&[
        Op::Online(0, false),
        Op::Online(1, false),
        Op::Mutate(1, Kind::Fine),
        Op::Close(0),
        Op::Open(0),
        Op::Online(1, true),
        Op::Mutate(1, Kind::Fine),
        Op::Settle,
    ]);
}

#[test]
fn what_held_the_queue_up_goes_when_its_mutation_does() {
    // U46 re-review 2 P2: expired, or given up, it was still said to hold up
    // the ones after it, and did.
    let mut ops = vec![Op::Network(Network::Busy), Op::Mutate(0, Kind::Fine), Op::Settle];
    ops.extend([Op::Wait(HOUR), Op::Wait(HOUR), Op::Wait(DAY)]);
    ops.extend([Op::Mutate(0, Kind::Conflicting), Op::Mutate(1, Kind::Fine), Op::Settle]);
    ops.extend([Op::Discard(0), Op::Settle]);
    crash_everywhere(&ops);
}

#[test]
fn an_answer_that_never_comes_holds_nothing_up_for_good() {
    crash_everywhere(&[
        Op::Network(Network::Hangs),
        Op::Mutate(0, Kind::Fine),
        Op::Mutate(1, Kind::Conflicting),
        Op::Settle,
        Op::Wait(20),
        Op::Wait(HOUR),
        Op::Network(Network::Up),
        Op::Settle,
    ]);
}

#[test]
fn an_expired_mutation_whose_sending_was_cut_off_makes_way_for_the_next() {
    // U46 re-review 2 P8: this process's own claim kept it in the queue, and
    // nothing looked at it again when that lapsed.
    let (files, server) = (MemoryStateStore::new(), Arc::new(Mutex::new(Server::default())));
    let (fuse, clock) = (Fuse::new(usize::MAX), Clock::default());
    let mut process = Process::start(&files, &server, &fuse, &clock, 0, false);
    let client = process.clients[0].clone();
    let make = |place| {
        client.mutate(Mutation::new("add", Item { maker: 0, place, kind: Kind::Fine }));
    };
    client.set_online(false);
    make(0);
    process.wait(60);
    make(1);
    process.wait(DAY - 70);
    server.lock().network = Network::Hangs;
    client.set_online(true); // sent, and claimed for half a minute
    process.settle();
    drop(process.trees[0].take());
    process.wait(15);
    server.lock().network = Network::Up;
    process.open(0);
    process.settle();
    assert_eq!(server.lock().effects, [(0, 0)], "the claim has five seconds left at least");
    process.wait(20);
    assert_eq!(server.lock().effects, [(0, 0), (0, 1)]);
    assert_eq!(client.queued_mutations(), []);
}

fn op() -> impl Strategy<Value = Op> {
    let client = || 0..2_usize;
    let kind = prop::sample::select(vec![Kind::Fine, Kind::Fine, Kind::Refused, Kind::Conflicting]);
    let network =
        vec![Network::Up, Network::Down, Network::LosesAnswers, Network::Busy, Network::Hangs];
    prop_oneof![
        6 => (client(), kind).prop_map(|(client, kind)| Op::Mutate(client, kind)),
        3 => (client(), any::<bool>()).prop_map(|(client, online)| Op::Online(client, online)),
        3 => prop::sample::select(network).prop_map(Op::Network),
        1 => client().prop_map(Op::SignIn),
        2 => client().prop_map(Op::Open),
        2 => client().prop_map(Op::Close),
        4 => Just(Op::Step),
        3 => Just(Op::Settle),
        2 => prop::sample::select(vec![20, HOUR, DAY]).prop_map(Op::Wait),
        1 => client().prop_map(Op::Discard),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn no_run_of_operations_loses_or_repeats_a_mutation(ops in prop::collection::vec(op(), 1..12)) {
        crash_everywhere(&ops);
    }
}
