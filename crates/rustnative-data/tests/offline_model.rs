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
//! Time is the scheduler's, which only moves when a test waits, and the
//! processes' clocks are moved with it, or set without it: a claim lapses and
//! a mutation expires in virtual time. A mutation that expired before it was
//! run, or was given up, need not run.
//!
//! What may be sent again, and what never:
//!
//! - A request begins only while its mutation is in the store under a live
//!   claim of the process that begins it: never after its answer was stored,
//!   or the person gave it up in any window, and never on a claim that lapsed
//!   before it began.
//! - A live claim is nobody else's to take.
//! - So two requests for one mutation are on their way at once only when the
//!   first one's process could not keep its claim: the computer slept, the
//!   clock was set, or its store failed or lost the queue, and it has not had
//!   the time to renew it since. Never two of one process.
//! - Each repeat is under the same key, so the server runs it once.
//!
//! The store fails too, for one client at a time, and loses the queue, or the
//! last write to it: nothing made in a process that lives on is lost by that.
//! One that the store never had is sent without a claim.
//!
//! A version of the application can lack a handler, in one window or both,
//! until one is registered: the mutation waits for that, over a crash too.
//! What may be about the same thing keeps its order; what is not may overtake.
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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use proptest::prelude::*;
use rustnative_core::{
    Background, Component, ComponentContext, ComponentTree, Event, ManualExecutor,
    MemoryStateStore, Node, Scheduler, ServiceError, Services, StateChange, StateStore, Theme,
};
use rustnative_data::mutation::Process as ProcessId;
use rustnative_data::{
    ConflictPolicy, Mutation, MutationError, MutationRequest, Owner, QueryClient, QueuedMutation,
    Waiting,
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
/// How far the clock is set, in seconds: an hour, as for summer time.
const SET_BY: i64 = 60 * 60;

/// The computer's clock, which every process on it reads, in this run and the
/// one before it.
#[derive(Clone, Default)]
struct Clock(Arc<Mutex<Time>>);

#[derive(Default)]
struct Time {
    /// In seconds ahead of the real time.
    now: i64,
    /// How often it went on by more than a claim lasts, or was set, or a store
    /// failed: a claim may not have been renewed in time.
    leaps: usize,
    /// For how long time has gone on by itself since, in seconds.
    quiet: u64,
    processes: Vec<Arc<ProcessId>>,
}

impl Clock {
    fn now(&self) -> i64 {
        self.0.lock().now
    }
    fn leaps(&self) -> usize {
        self.0.lock().leaps
    }
    /// Time goes on; the processes run every few seconds.
    fn pass(&self, seconds: u64) {
        self.0.lock().quiet += seconds;
        self.move_by(i64::try_from(seconds).unwrap());
    }
    /// It is set forward, or back, or goes on while nothing runs.
    fn set(&self, by: i64) {
        self.leap();
        self.move_by(by);
    }
    fn leap(&self) {
        let mut time = self.0.lock();
        (time.leaps, time.quiet) = (time.leaps + 1, 0);
    }
    fn move_by(&self, seconds: i64) {
        let mut time = self.0.lock();
        time.now += seconds;
        for process in &time.processes {
            process.set_clock_ahead(time.now);
        }
    }
    /// Whether a process that had a claim at `leaps` may not have it now.
    fn may_have_cost_a_claim(&self, leaps: usize) -> bool {
        let time = self.0.lock();
        time.leaps > leaps && time.quiet <= 10
    }
    /// Another process, on this clock.
    fn process(&self) -> Arc<ProcessId> {
        let mut time = self.0.lock();
        let process = ProcessId::another();
        process.set_clock_ahead(time.now);
        time.processes.push(Arc::clone(&process));
        process
    }
}

const QUEUE: &str = rustnative_data::mutation::OFFLINE_QUEUE_KEY;

fn entries(queue: Option<&[u8]>) -> Vec<serde_json::Value> {
    let queue = queue.map(|queue| serde_json::from_slice::<serde_json::Value>(queue).unwrap());
    queue.map_or_else(Vec::new, |queue| queue["mutations"].as_array().unwrap().clone())
}

fn key_of(entry: &serde_json::Value) -> String {
    entry["key"].as_str().unwrap().to_owned()
}

fn id_of(payload: &serde_json::Value) -> Id {
    let item: Item = serde_json::from_value(payload.clone()).unwrap();
    (item.maker, item.place)
}

/// The key a mutation was made under: one that overwrites has its own.
fn first_key(key: &str) -> &str {
    key.trim_end_matches("-forced")
}

/// What the test knows of a mutation, whatever a client says of it.
struct Made {
    key: String,
    item: Item,
    owner: Owner,
    /// The kinds it has had.
    kinds: BTreeSet<String>,
}

/// Whose live claim `entry` has.
fn claimed_by(entry: &serde_json::Value, now: u64) -> Option<&str> {
    let until = entry["claim"]["until"].as_u64()?;
    // One that ends later than any could is from before the clock was set back.
    (now < until && until <= now + 60_000).then(|| entry["claim"]["by"].as_str().unwrap())
}

/// What is wrong with the store, as one client finds it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Fault {
    #[default]
    None,
    /// It cannot be read or written.
    Locked,
    /// It cannot be written.
    Full,
    /// What it is given is written, and still it says that it failed.
    Late,
    /// Two in three times it cannot be read where no change is made.
    Unsteady,
}

/// One client's way to the store on disk: a crashed process writes nothing
/// more.
#[derive(Clone)]
struct Disk {
    files: MemoryStateStore,
    /// What the last write replaced.
    previous: Arc<Mutex<Option<Vec<u8>>>>,
    fuse: Arc<Fuse>,
    clock: Clock,
    server: Arc<Mutex<Server>>,
    process: Arc<ProcessId>,
    fault: Arc<Mutex<Fault>>,
    loads: Arc<AtomicUsize>,
    /// The keys it has stored, or found there: another can have sent those.
    told: Arc<Mutex<BTreeSet<String>>>,
}

impl Disk {
    /// Whether a request under `key` may begin: on a live claim of its
    /// process, or as nobody else can know of it.
    fn may_begin(&self, key: &str) -> bool {
        let stored = self.files.load(QUEUE).unwrap();
        let entry = entries(stored.as_deref()).into_iter().find(|entry| key_of(entry) == key);
        entry.map_or_else(
            || !self.told.lock().contains(key),
            |entry| claimed_by(&entry, self.process.now()) == Some(self.process.id()),
        )
    }

    /// Looks at the claims in `after`, which this client writes over `before`.
    fn check_claims(&self, before: Option<&[u8]>, after: &[u8]) {
        let (before, now) = (entries(before), self.process.now());
        let mut ids = BTreeSet::new();
        for id in entries(Some(after)).iter().map(|entry| id_of(&entry["payload"])) {
            if !ids.insert(id) {
                self.server.lock().doubled.push(id);
            }
        }
        for entry in entries(Some(after)) {
            let old = before.iter().find(|old| key_of(old) == key_of(&entry));
            let (id, process) = (id_of(&entry["payload"]), self.process.id());
            let whose = old.and_then(|old| claimed_by(old, now));
            let is_ours = claimed_by(&entry, now) == Some(process);
            let mut server = self.server.lock();
            if is_ours && whose.is_some_and(|by| by != process) {
                server.stolen.push(id);
            }
            if is_ours && old.is_none_or(|old| old["claim"] != entry["claim"]) {
                for one in server.running.iter_mut().filter(|one| one.id == id) {
                    if one.process == process {
                        (one.leaps, one.lost) = (self.clock.leaps(), false);
                    } else {
                        one.lost |= self.clock.may_have_cost_a_claim(one.leaps);
                    }
                }
            }
        }
    }

    /// An older version writes the queue it reads: it keeps no names of writes.
    fn write_as_older(&self) {
        let Some(before) = self.files.load(QUEUE).unwrap() else { return };
        let mut queue: serde_json::Value = serde_json::from_slice(&before).unwrap();
        queue.as_object_mut().unwrap().remove("written");
        self.files.save(QUEUE, &serde_json::to_vec(&queue).unwrap()).unwrap();
        *self.previous.lock() = Some(before);
    }

    /// The store loses the queue, or, going `back`, its last write.
    fn lose(&self, back: bool) {
        let previous = self.previous.lock().take().filter(|_| back);
        match previous {
            Some(previous) => self.files.save(QUEUE, &previous).unwrap(),
            None => self.files.remove(QUEUE).unwrap(),
        }
    }
}

impl StateStore for Disk {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        if key != QUEUE && *self.fault.lock() != Fault::Locked {
            return self.files.load(key);
        }
        let nth = self.loads.fetch_add(1, Ordering::SeqCst);
        match *self.fault.lock() {
            Fault::Locked => Err(ServiceError::new("locked")),
            Fault::Unsteady if !nth.is_multiple_of(3) => Err(ServiceError::new("unsteady")),
            _ => self.files.load(key),
        }
    }
    fn save(&self, _: &str, _: &[u8]) -> Result<(), ServiceError> {
        Err(ServiceError::new("the queue is changed in one step"))
    }
    fn remove(&self, _: &str) -> Result<(), ServiceError> {
        Err(ServiceError::new("the queue is changed in one step"))
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        let fault = *self.fault.lock();
        if fault == Fault::Locked {
            return Err(ServiceError::new("locked"));
        }
        let mut failed = None;
        self.files.update(key, &mut |stored| {
            let change = change(stored);
            let StateChange::Save(queue) = &change else { return change };
            if fault == Fault::Full {
                failed = Some("full");
                return StateChange::Keep;
            }
            if !self.fuse.step() {
                failed = Some("dead");
                return StateChange::Keep;
            }
            if key == QUEUE {
                self.check_claims(stored, queue);
                *self.previous.lock() = stored.map(<[u8]>::to_vec);
            }
            if fault == Fault::Late {
                failed = Some("late");
            }
            change
        })?;
        if let Some(why) = failed.filter(|why| *why != "late") {
            return Err(ServiceError::new(why));
        }
        let stored = self.files.load(QUEUE)?;
        self.told.lock().extend(entries(stored.as_deref()).iter().map(key_of));
        failed.map_or(Ok(()), |why| Err(ServiceError::new(why)))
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
    /// Which thing it is about; `None`: it does not say.
    #[serde(default)]
    about: Option<u8>,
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
    /// How many requests have begun.
    begun: usize,
    /// The requests not answered yet.
    running: Vec<Request>,
    /// The mutations a request was begun for without a claim to it.
    unclaimed: Vec<Id>,
    /// The mutations that were on their way twice at once, where the first
    /// one's process could have kept its claim.
    twice: Vec<Id>,
    /// The mutations whose live claim another process took.
    stolen: Vec<Id>,
    /// The mutations that were stored twice in one queue.
    doubled: Vec<Id>,
    /// What a sign-out dropped, or the person gave up, while the stores worked,
    /// and what was begun of it after that.
    dropped: BTreeSet<Id>,
    raised: Vec<Id>,
}

/// Which process began a request, of which mutation, and when.
struct Request {
    /// Its number.
    nth: usize,
    process: String,
    id: Id,
    /// How often the clock had leapt when it was last claimed.
    leaps: usize,
    /// Whether another process has taken the mutation since, rightly.
    lost: bool,
}

/// A request on its way, until it is answered or given up.
struct Running(Arc<Mutex<Server>>, usize);

impl Running {
    fn start(server: &Arc<Mutex<Server>>, disk: &Disk, request: &MutationRequest) -> Self {
        let (claimed, clock) = (disk.may_begin(&request.key), &disk.clock);
        let mut running = server.lock();
        running.begun += 1;
        let nth = running.begun;
        let (process, id) = (disk.process.id().to_owned(), item(request).0);
        let one = Request { nth, process, id, leaps: clock.leaps(), lost: false };
        let mut beside = running.running.iter().filter(|other| other.id == one.id);
        if beside.any(|other| {
            other.process == one.process
                || !(other.lost || clock.may_have_cost_a_claim(other.leaps))
        }) {
            running.twice.push(one.id);
        }
        if running.dropped.contains(&one.id) {
            running.raised.push(one.id);
        }
        if !claimed {
            running.unclaimed.push(one.id);
        }
        running.running.push(one);
        drop(running);
        Self(Arc::clone(server), nth)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut server = self.0.lock();
        server.running.retain(|one| one.nth != self.1);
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

/// Registers the code that sends mutations of `name`.
fn handle(
    client: &QueryClient,
    name: &str,
    server: &Arc<Mutex<Server>>,
    fuse: &Arc<Fuse>,
    disk: &Disk,
) {
    let (server, fuse, disk) = (Arc::clone(server), Arc::clone(fuse), disk.clone());
    client.register_mutation(name, move |request| {
        let (server, fuse) = (Arc::clone(&server), Arc::clone(&fuse));
        let disk = disk.clone();
        async move {
            if !fuse.step() {
                std::future::pending::<()>().await;
            }
            let _running = Running::start(&server, &disk, &request);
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
}

/// One run of the application. Ending it drops its tasks with its tree, as a
/// tree does since U35.
struct Process {
    executor: ManualExecutor,
    /// The windows that are open; both clients work in either.
    trees: [Option<ComponentTree>; 2],
    clients: [QueryClient; 2],
    disks: [Disk; 2],
    clock: Clock,
    /// The kinds each client has a handler for.
    handlers: [BTreeSet<&'static str>; 2],
    /// Every mutation, oldest first.
    made: Vec<Made>,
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
        let process = clock.process();
        let previous = Arc::default();
        let disks = [(); 2].map(|()| Disk {
            files: files.clone(),
            previous: Arc::clone(&previous),
            fuse: Arc::clone(fuse),
            clock: clock.clone(),
            server: Arc::clone(server),
            process: if apart { clock.process() } else { Arc::clone(&process) },
            fault: Arc::default(),
            loads: Arc::default(),
            told: Arc::default(),
        });
        let clients = [0, 1].map(|client: usize| {
            let disk = disks[client].clone();
            let client = QueryClient::new()
                .in_process(Arc::clone(&disk.process))
                .with_offline_queue(Arc::new(disk.clone()), ConflictPolicy::ClientWins);
            handle(&client, "add", server, fuse, &disk);
            client.set_owner(person(owner));
            client
        });
        let executor = ManualExecutor::new();
        let mut process = Self {
            executor,
            trees: [None, None],
            clients,
            disks,
            clock: clock.clone(),
            handlers: [(); 2].map(|()| BTreeSet::from(["add"])),
            made: Vec::new(),
        };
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

    fn works(&self) -> bool {
        self.disks.iter().all(|disk| *disk.fault.lock() == Fault::None)
    }

    /// Up to a minute passes with the processes awake; more, as while the
    /// computer sleeps.
    fn wait(&mut self, seconds: u64) {
        let step = if seconds <= 60 { 10 } else { seconds };
        if seconds <= 60 {
            self.settle(); // what it has to do now, it does before
        }
        for _ in 0..seconds.div_ceil(step) {
            if seconds <= 60 {
                if !self.works() {
                    self.clock.leap();
                }
                self.clock.pass(step);
            } else {
                self.clock.set(i64::try_from(step).unwrap());
            }
            self.executor.advance(Duration::from_secs(step));
            self.settle();
        }
    }

    /// Notes what is new in the clients' queues: after each operation, so in
    /// the order it was made.
    fn note(&mut self) {
        for queued in self.clients.iter().flat_map(QueryClient::queued_mutations) {
            let key = first_key(&queued.key);
            if let Some(made) = self.made.iter_mut().find(|made| made.key == key) {
                made.kinds.insert(queued.kind);
                continue;
            }
            self.made.push(Made {
                key: key.to_owned(),
                item: serde_json::from_value(queued.payload).unwrap(),
                owner: queued.owner,
                kinds: BTreeSet::from([queued.kind]),
            });
        }
    }

    /// What is said to hold a client's queue up is the one the others wait
    /// for (U46 re-review 2 P2), apart from those without a handler and what
    /// waits for these. It is as of the last look, and without a window none
    /// is had when a handler is registered: then it is one that is queued.
    fn check_held_up(&self) {
        let closed = self.trees.iter().all(Option::is_none);
        for (at, client) in self.clients.iter().enumerate() {
            let waiting = client.store().read(|cache| cache.waiting().to_vec());
            if !closed {
                for one in &waiting {
                    self.check_waiting(at, one, &waiting);
                }
            }
            let held_up = client.store().read(|cache| cache.held_up().map(|held| held.key.clone()));
            let Some(held_up) = held_up else { continue };
            let (mut queued, unhandled) = (client.queued_mutations(), client.unhandled_mutations());
            queued.retain(|queued| !unhandled.contains(queued));
            if closed {
                let held_up = queued.iter().any(|one| first_key(&one.key) == first_key(&held_up));
                assert!(held_up, "one that can be sent is held up");
                continue;
            }
            queued.retain(|queued| waiting.iter().all(|one| one.key != queued.key));
            let first = queued.first().map(|queued| first_key(&queued.key));
            assert_eq!(first, Some(first_key(&held_up)), "the rest waits for the one held up");
        }
    }

    /// `one`, which the client at `at` says waits, does: for an older one that
    /// this client has no handler for, and that it may be about the same thing
    /// as, or as one between them that waits too.
    fn check_waiting(&self, at: usize, one: &Waiting, waiting: &[Waiting]) {
        let place = |key: &str| self.made.iter().position(|made| made.key == first_key(key));
        let (from, to) = (place(&one.waits_for).unwrap(), place(&one.key).unwrap());
        assert!(from < to, "it waits for an older one");
        let root = &self.made[from];
        assert!(root.kinds.contains(&one.kind), "of a kind that one has had");
        assert!(!self.handlers[at].contains(&*one.kind), "and that has no handler here");
        let listed = self.clients[at].queued_mutations();
        let mut behind = vec![root];
        for (place, made) in self.made.iter().enumerate().take(to + 1).skip(from + 1) {
            let is_it = |key: &str| first_key(key) == made.key;
            let waits = waiting.iter().any(|other| is_it(&other.key));
            let here = listed.iter().any(|queued| is_it(&queued.key));
            let about = |before: &&Made| match (before.item.about, made.item.about) {
                (Some(before), Some(made)) => before == made,
                _ => true,
            };
            // Not seen: whether one between that is not `here`, so another
            // client's, was still queued when this one last looked. Taken as so.
            if made.owner == root.owner && (waits || !here) && behind.iter().any(about) {
                assert!(place < to || waits, "it is in the list itself");
                behind.push(made);
            }
        }
        let last = behind.last().map(|made| &*made.key);
        assert_eq!(last, Some(first_key(&one.key)), "what waits may be about the same thing");
    }
}

#[derive(Debug, Clone, Copy)]
enum Op {
    /// One of the clients makes a mutation.
    Mutate(usize, Kind),
    /// The same, of a kind that has no handler yet, if so, and about one
    /// thing, if it says which.
    MutateLate(usize, bool, Option<u8>),
    /// A client gets that handler.
    Register(usize),
    /// A client makes the oldest one it has no handler for one of another
    /// kind, and gets the handler of that one, which the other client has not.
    Rename(usize),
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
    /// So many seconds pass: [`Process::wait`].
    Wait(u64),
    /// The clock is set forward, or back.
    SetClock(i64),
    /// The person gives up the oldest mutation a client shows.
    Discard(usize),
    /// One client's store fails from now on, or works again.
    Store(usize, Fault),
    /// The stored queue is gone, or, going back, the last write to it.
    Lose(bool),
    /// An older version of the application writes the queue it reads.
    Older,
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
    let mut kept = BTreeMap::<Id, (Kind, i64)>::new();
    // One given up may still be sent, by a process that did not know: too late.
    // So may one that had expired, where the clock is set back.
    let mut given_up = BTreeSet::new();
    let mut made_at = BTreeMap::<Id, i64>::new();
    let mut process = Process::start(&files, &server, &fuse, &clock, owner, apart);
    let finish = [
        Op::Store(0, Fault::None),
        Op::Store(1, Fault::None),
        Op::Network(Network::Up),
        Op::Open(0),
        Op::Online(0, true),
        Op::Online(1, true),
        Op::Register(0),
        Op::Register(1),
        Op::Settle,
        // The longest wait before a mutation is sent again, by either client,
        // and before the other sees it.
        Op::Wait(HOUR),
        Op::Wait(HOUR),
        Op::Wait(HOUR),
    ];
    // Two clients of which one had no handler send by turns, and each looks
    // every ten seconds whether it is its own.
    let late = |op: &Op| matches!(op, Op::MutateLate(..) | Op::Register(_));
    let turns = if ops.iter().any(late) { &[Op::Wait(60); 2][..] } else { &[] };
    // Which thing each is about.
    let mut about = BTreeMap::new();
    for op in ops.iter().chain(&finish).chain(turns) {
        if fuse.crashed() {
            break;
        }
        match *op {
            Op::Mutate(..) | Op::MutateLate(..) => {
                let (maker, kind, name, thing) = match *op {
                    Op::Mutate(maker, kind) => (maker, kind, "add", None),
                    Op::MutateLate(maker, true, thing) => (maker, Kind::Fine, "late", thing),
                    Op::MutateLate(maker, false, thing) => (maker, Kind::Fine, "add", thing),
                    _ => unreachable!("the arm is of these two"),
                };
                let item = Item { maker, place: made[maker], kind, about: thing };
                about.insert((maker, item.place), thing);
                made[maker] += 1;
                makers.insert((maker, item.place), owner);
                made_at.insert((maker, item.place), clock.now());
                let mutation = Mutation::new(name, item);
                process.clients[maker]
                    .mutate(match thing {
                        Some(thing) => mutation.invalidates(["things", &thing.to_string()]),
                        None => mutation,
                    })
                    .unwrap();
                // The call returned in a living process: it is made.
                if !fuse.crashed() {
                    kept.insert((maker, item.place), (kind, clock.now()));
                }
            }
            Op::Register(client) => {
                let disk = &process.disks[client];
                process.handlers[client].insert("late");
                handle(&process.clients[client], "late", &server, &fuse, disk);
            }
            Op::Rename(at) => {
                let (client, disk) = (&process.clients[at], &process.disks[at]);
                if let Some(oldest) = client.unhandled_mutations().into_iter().next() {
                    let renamed = client.rename_mutation(&oldest.key, "new", oldest.payload);
                    let is_it = |one: &QueuedMutation| one.key == oldest.key && one.kind == "new";
                    assert!(!renamed || client.queued_mutations().iter().any(is_it));
                    process.handlers[at].insert("new");
                    handle(client, "new", &server, &fuse, disk);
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
                if process.works() && !fuse.crashed() {
                    let before = makers.iter().filter(|(_, by)| **by != owner);
                    server.lock().dropped.extend(before.map(|(id, _)| *id));
                }
            }
            Op::Open(window) => process.open(window),
            Op::Close(window) => drop(process.trees[window].take()),
            Op::Step => process.step(),
            Op::Settle => process.settle(),
            Op::Wait(seconds) => process.wait(seconds),
            Op::SetClock(by) => clock.set(by),
            Op::Discard(client) => {
                let client = &process.clients[client];
                if let Some(oldest) = client.queued_mutations().first() {
                    kept.remove(&id_of(&oldest.payload));
                    given_up.insert(id_of(&oldest.payload));
                    assert!(client.discard(&oldest.key), "it was shown");
                    if process.works() && !fuse.crashed() {
                        server.lock().dropped.insert(id_of(&oldest.payload));
                    }
                }
            }
            Op::Store(client, fault) => {
                *process.disks[client].fault.lock() = fault;
                clock.leap();
            }
            Op::Older => process.disks[0].write_as_older(),
            Op::Lose(back) => {
                process.disks[0].lose(back);
                clock.leap();
            }
        }
        let expired =
            made_at.iter().filter(|(_, made)| clock.now() - **made >= i64::try_from(DAY).unwrap());
        given_up.extend(expired.map(|(id, _)| *id));
        {
            let server = server.lock();
            kept.retain(|id, (kind, made)| {
                let age =
                    clock.now() - *made + i64::try_from(NEXT_RUN.iter().sum::<u64>()).unwrap();
                let refused = *kind == Kind::Refused && server.keys.contains_key(&(*id, false));
                age < i64::try_from(DAY).unwrap() || refused || server.effects.contains(id)
            });
        }
        if !fuse.crashed() {
            process.note();
            process.check_held_up();
        }
    }
    let survived = !fuse.crashed();
    if survived {
        let left = process.clients.iter().flat_map(QueryClient::queued_mutations);
        assert_eq!(left.collect::<Vec<_>>(), [], "nothing is held up for good");
    }
    drop(process);
    if !survived && ops.iter().any(|op| matches!(op, Op::Store(..) | Op::Lose(_))) {
        // What only that process remembered has ended with it.
        let stored = entries(files.load(QUEUE).unwrap().as_deref());
        let stored: BTreeSet<_> = stored.iter().map(|entry| id_of(&entry["payload"])).collect();
        kept.retain(|id, _| stored.contains(id) || server.lock().effects.contains(id));
    }

    server.lock().network = Network::Up;
    server.lock().running.clear();
    let fuse = Fuse::new(usize::MAX);
    let mut next = Process::start(&files, &server, &fuse, &clock, owner, apart);
    next.settle();
    // The handler that was missing comes with the next run, and not at once.
    for client in 0..2 {
        for kind in ["late", "new"] {
            handle(&next.clients[client], kind, &server, &fuse, &next.disks[client]);
        }
    }
    // What the first run claimed, it holds for half a minute.
    for seconds in NEXT_RUN {
        next.wait(seconds);
    }
    let left = next.clients.iter().flat_map(QueryClient::queued_mutations);
    let left = left.filter(|queued| queued.owner == person(owner)).collect::<Vec<_>>();
    assert_eq!(left, [], "everything left is sent (step {steps})");
    let server = server.lock();
    assert_eq!(server.unclaimed, [], "a request begins on a claim to it (step {steps})");
    assert_eq!(server.raised, [], "what was given up is not begun again (step {steps})");
    assert_eq!(server.doubled, [], "each is stored once (step {steps})");
    assert_eq!(server.stolen, [], "nobody takes over a live claim (step {steps})");
    assert_eq!(server.twice, [], "each is sent by one client at a time (step {steps})");
    for maker in 0..2 {
        let effects = server.effects.iter().filter(|id| !given_up.contains(*id));
        let places = effects.filter(|(by, _)| *by == maker);
        let places = places.map(|(_, place)| *place).collect::<Vec<_>>();
        let may_be_one = |one, other| match (about[&(maker, one)], about[&(maker, other)]) {
            (Some(one), Some(other)) => one == other,
            _ => true,
        };
        let in_order = places.iter().enumerate().all(|(at, place)| {
            let later = &places[at + 1..];
            !later.contains(place)
                && later.iter().all(|later| place < later || !may_be_one(*place, *later))
        });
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
    // The data layer writes a line for each change a server refuses or a store
    // loses, as it should, and here they are many: a night wrote 4 GB of them.
    // What fails says itself what it was, and with which operations.
    rustnative_core::log::set_error_log(|_| {});
    for apart in [false, true] {
        let survived = (0..2000).any(|steps| crash_after(steps, ops, apart));
        assert!(survived, "a run of a few operations ends");
    }
}

#[test]
fn what_waits_for_a_change_another_client_sends_is_not_the_one_held_up() {
    // Found by a random run in CI: the second waits for the first, which only
    // the other client can send, and the third is tried meanwhile.
    crash_everywhere(&[
        Op::MutateLate(0, true, Some(2)),
        Op::MutateLate(0, false, Some(2)),
        Op::Network(Network::Down),
        Op::MutateLate(0, false, Some(1)),
        Op::Mutate(1, Kind::Fine),
        Op::Register(1),
        Op::Settle,
    ]);
}

#[test]
fn what_another_process_renamed_and_sends_is_not_held_up_here() {
    // Found by a long random run: the first was tried here, then the other
    // process makes it one of a kind that has no handler here, and sends it.
    crash_everywhere(&[
        Op::MutateLate(0, true, None),
        Op::Network(Network::Hangs),
        Op::Register(0),
        Op::Settle,
        Op::MutateLate(0, false, None),
        Op::Wait(HOUR),
        Op::Rename(1),
    ]);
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
fn what_is_given_up_without_a_window_holds_nothing_up() {
    crash_everywhere(&[
        Op::Network(Network::Down),
        Op::Mutate(0, Kind::Fine),
        Op::Settle,
        Op::Close(0),
        Op::Discard(0),
        Op::Mutate(0, Kind::Fine),
    ]);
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
        client
            .mutate(Mutation::new("add", Item { maker: 0, place, kind: Kind::Fine, about: None }))
            .unwrap();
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

#[test]
fn a_mutation_claimed_before_the_computer_slept_is_claimed_again_before_it_is_sent() {
    // The seed in `offline_model.proptest-regressions`: the request was begun
    // on a claim that had lapsed an hour before, and the other process,
    // rightly, sent it too.
    crash_everywhere(&[
        Op::Mutate(1, Kind::Fine),
        Op::Online(0, false),
        Op::Network(Network::Hangs),
        Op::Wait(HOUR),
    ]);
}

#[test]
fn a_mutation_claimed_before_the_clock_was_set_is_claimed_again_before_it_is_sent() {
    for by in [SET_BY, -SET_BY] {
        crash_everywhere(&[
            Op::Mutate(1, Kind::Conflicting),
            Op::Online(0, false),
            Op::Network(Network::Hangs),
            Op::SetClock(by),
            Op::Settle,
        ]);
        // Set back again, once the other has taken the mutation over: the
        // claim it was taken from has not lapsed by this clock.
        crash_everywhere(&[
            Op::Mutate(1, Kind::Fine),
            Op::SetClock(by),
            Op::Mutate(0, Kind::Fine),
            Op::SetClock(-by),
        ]);
    }
}

#[test]
fn a_mutation_given_up_in_one_process_is_not_begun_in_the_other() {
    crash_everywhere(&[
        Op::Mutate(1, Kind::Fine),
        Op::Mutate(0, Kind::Fine),
        Op::Discard(0),
        Op::Step,
    ]);
}

#[test]
fn a_mutation_given_up_before_the_store_goes_back_is_not_begun_on_its_old_claim() {
    // Seed 502 of the long run: the queue the store went back to still had
    // the claim, and the request, not begun yet, asked only that.
    crash_everywhere(&[
        Op::Mutate(1, Kind::Fine),
        Op::Mutate(0, Kind::Fine),
        Op::Step,
        Op::Discard(0),
        Op::Lose(true),
    ]);
}

#[test]
fn a_mutation_taken_over_before_its_request_began_is_left_to_who_has_it() {
    // The process was suspended after it claimed the mutation: before it
    // turned to it, or once the request was its executor's to run.
    for handed_over in [false, true] {
        let (files, server) = (MemoryStateStore::new(), Arc::new(Mutex::new(Server::default())));
        let (fuse, clock) = (Fuse::new(usize::MAX), Clock::default());
        let [mut slept, mut awake] =
            [(); 2].map(|()| Process::start(&files, &server, &fuse, &clock, 0, false));
        server.lock().network = Network::Hangs;
        awake.clients[0].set_online(false);
        slept.clients[0]
            .mutate(Mutation::new(
                "add",
                Item { maker: 0, place: 0, kind: Kind::Fine, about: None },
            ))
            .unwrap();
        if handed_over {
            for tree in slept.trees.iter_mut().flatten() {
                tree.pump_tasks();
            }
        }
        clock.pass(60);
        awake.clients[0].set_online(true);
        awake.settle();
        assert_eq!(server.lock().running.len(), 1, "it is taken over");
        slept.settle();
        assert_eq!(server.lock().running.len(), 1, "and sent by one of them");

        // It goes when the other has sent it.
        server.lock().network = Network::Up;
        for _ in 0..20 {
            clock.pass(20);
            for process in [&mut slept, &mut awake] {
                process.executor.advance(Duration::from_secs(20));
                process.settle();
            }
        }
        let server = server.lock();
        assert_eq!((&server.effects, &server.twice), (&vec![(0, 0)], &vec![]));
        assert_eq!(server.unclaimed, []);
        for process in [&slept, &awake] {
            assert_eq!(process.clients[0].queued_mutations(), []);
        }
    }
}

#[test]
fn a_queue_the_store_lost_is_put_back_by_those_who_made_it() {
    // The review of c247a218: what was made and not yet sent was gone, with
    // nothing said. Gone back by one write, the store has the first alone.
    for back in [false, true] {
        for network in [Network::Up, Network::Hangs, Network::LosesAnswers] {
            crash_everywhere(&[
                Op::Network(network),
                Op::Mutate(0, Kind::Fine),
                Op::Mutate(1, Kind::Conflicting),
                Op::Mutate(0, Kind::Fine),
                Op::Lose(back),
                Op::Settle,
                Op::Mutate(1, Kind::Fine),
                Op::Lose(back),
                Op::Settle,
            ]);
        }
    }
}

#[test]
fn a_write_that_was_made_and_reported_as_failed_loses_and_repeats_nothing() {
    crash_everywhere(&[
        Op::Store(0, Fault::Late),
        Op::Mutate(0, Kind::Fine),
        Op::Mutate(1, Kind::Fine),
        Op::Settle,
        Op::Mutate(0, Kind::Fine),
        Op::Wait(HOUR),
    ]);
}

#[test]
fn a_sign_out_the_store_refused_costs_nothing_made_after_signing_in_again() {
    // The review of c247a218: once its store worked again, the window that had
    // signed out dropped what the other had made since.
    for fault in [Fault::Full, Fault::Locked, Fault::Late] {
        for refused in 0..2 {
            crash_everywhere(&[
                Op::Network(Network::Busy),
                Op::Mutate(0, Kind::Fine),
                Op::Mutate(1, Kind::Fine),
                Op::Settle,
                Op::Store(refused, fault),
                Op::SignIn(1),
                Op::SignIn(0),
                Op::Mutate(1 - refused, Kind::Fine),
                Op::Mutate(refused, Kind::Fine),
                Op::Settle,
                Op::Store(refused, Fault::None),
                Op::Wait(60),
            ]);
        }
    }
}

#[test]
fn what_a_sign_out_dropped_stays_dropped_when_the_store_loses_the_queue() {
    for back in [false, true] {
        for again in 0..2 {
            crash_everywhere(&[
                Op::Network(Network::Down),
                Op::Mutate(0, Kind::Fine),
                Op::Mutate(1, Kind::Fine),
                Op::SignIn(1),
                Op::Lose(back),
                Op::SignIn(0),
                Op::Lose(back),
                Op::Mutate(again, Kind::Fine),
                Op::Network(Network::Up),
                Op::Settle,
            ]);
        }
    }
}

#[test]
fn a_conflict_keeps_its_place_when_the_store_wrote_and_said_it_failed() {
    // The review of c247a218: the forced request went to the end of the
    // queue, behind what was made after it.
    crash_everywhere(&[
        Op::Store(1, Fault::Late),
        Op::Mutate(1, Kind::Conflicting),
        Op::Mutate(1, Kind::Fine),
        Op::Settle,
        Op::Store(1, Fault::None),
        Op::Mutate(1, Kind::Fine),
    ]);
}

#[test]
fn a_forced_request_the_store_wrote_and_said_it_failed_is_stored_once() {
    for steps in 1..6 {
        let mut ops = vec![Op::Store(0, Fault::Late), Op::Mutate(0, Kind::Conflicting)];
        ops.extend(vec![Op::Step; steps]);
        ops.extend([Op::Network(Network::Busy), Op::Mutate(0, Kind::Fine), Op::Settle]);
        ops.extend([Op::Mutate(0, Kind::Fine), Op::Store(0, Fault::None), Op::Wait(60)]);
        crash_everywhere(&ops);
    }
}

#[test]
fn a_mutation_the_store_may_have_is_not_sent_while_it_cannot_be_asked() {
    // Written, reported as failed, and then out of reach: another process may
    // have sent it since its claim lapsed.
    crash_everywhere(&[
        Op::Store(0, Fault::Late),
        Op::Mutate(0, Kind::Fine),
        Op::Store(0, Fault::Locked),
        Op::Wait(HOUR),
    ]);
}

#[test]
fn an_expired_mutation_that_the_clock_brings_back_has_lost_its_place() {
    // Taken out by a write that was reported as failed, so it is owed still.
    crash_everywhere(&[
        Op::Network(Network::Down),
        Op::Mutate(0, Kind::Fine),
        Op::SetClock(-SET_BY),
        Op::Store(0, Fault::Late),
        Op::Mutate(0, Kind::Fine),
        Op::Wait(DAY),
        Op::Mutate(0, Kind::Fine),
        Op::SetClock(-SET_BY),
    ]);
}

#[test]
fn who_took_a_mutation_over_may_repeat_it_beside_the_first_ones_request() {
    // The first one's still hangs, its claim lost when the clock was set.
    crash_everywhere(&[
        Op::Mutate(0, Kind::Fine),
        Op::Network(Network::Hangs),
        Op::Settle,
        Op::SetClock(-SET_BY),
        Op::Mutate(1, Kind::Fine),
        Op::Network(Network::Down),
        Op::Wait(20),
    ]);
}

#[test]
fn a_claim_renewed_by_a_process_that_is_awake_is_not_lost_to_a_small_leap() {
    // It has ten seconds left, which are enough where its tasks run in time.
    crash_everywhere(&[
        Op::Network(Network::Hangs),
        Op::Mutate(1, Kind::Fine),
        Op::Mutate(0, Kind::Fine),
        Op::Wait(60),
        Op::Mutate(1, Kind::Fine),
        Op::SetClock(20),
        Op::Wait(60),
    ]);
}

#[test]
fn a_mutation_without_a_handler_is_sent_after_a_crash_at_any_point() {
    let (late, soon) = (|thing| Op::MutateLate(0, true, thing), Op::MutateLate(0, false, Some(1)));
    crash_everywhere(&[late(Some(1)), soon, late(None), Op::Settle, Op::Register(1), Op::Wait(60)]);
    // The one with the handler takes the late one, and waits for the one in
    // conflict, which the other client holds.
    crash_everywhere(&[Op::Mutate(0, Kind::Conflicting), late(None), Op::Register(1)]);
    // The one with the handler takes the late one, and the other gets a
    // handler too, while what that holds is about the same thing.
    crash_everywhere(&[
        late(Some(1)),
        soon,
        Op::Settle,
        Op::Network(Network::Busy),
        Op::Register(1),
        Op::Settle,
        Op::Register(0),
        Op::Settle,
        Op::Network(Network::Up),
    ]);
}

#[test]
fn a_mutation_renamed_while_another_client_holds_it_is_sent() {
    // The other one, which has no handler of the new kind, kept it to itself
    // until it expired: after a try, during one that fails, and during one
    // that hangs, which is not sent beside it.
    let late = Op::MutateLate(0, true, Some(1));
    let next = Op::MutateLate(0, false, Some(1));
    let hangs = [Op::Network(Network::Hangs), late, next, Op::Register(1), Op::Settle];
    crash_everywhere(&[
        Op::Network(Network::Down),
        late,
        next,
        Op::Register(1),
        Op::Settle,
        Op::Rename(0),
    ]);
    crash_everywhere(&[
        Op::Network(Network::Down),
        late,
        next,
        Op::Register(1),
        Op::Rename(0),
        Op::Settle,
    ]);
    crash_everywhere(&[&hangs[..], &[Op::Rename(0), Op::Wait(20)]].concat());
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

/// With a store that fails, or loses what it had.
fn op_or_fault() -> impl Strategy<Value = Op> {
    let faults = vec![Fault::None, Fault::Locked, Fault::Full, Fault::Late, Fault::Unsteady];
    prop_oneof![
        8 => op(),
        1 => prop::sample::select(vec![-SET_BY, -20, 20, SET_BY]).prop_map(Op::SetClock),
        1 => Just(Op::Wait(60)),
        2 => (0..2_usize, prop::sample::select(faults)).prop_map(|(at, fault)| Op::Store(at, fault)),
        1 => any::<bool>().prop_map(Op::Lose),
    ]
}

/// With mutations of a kind that has no handler until it gets one.
fn op_or_late() -> impl Strategy<Value = Op> {
    let client = || 0..2_usize;
    let thing = || prop::sample::select(vec![None, Some(1), Some(1), Some(2), Some(2)]);
    prop_oneof![
        5 => op(),
        4 => (client(), any::<bool>(), thing()).prop_map(|(at, late, thing)| Op::MutateLate(at, late, thing)),
        1 => client().prop_map(Op::Register),
    ]
}

/// And with some that a client makes another kind of. Apart from
/// [`op_or_late`], whose seeds would stand for other operations.
fn op_or_renamed() -> impl Strategy<Value = Op> {
    prop_oneof![8 => op_or_late(), 2 => (0..2_usize).prop_map(Op::Rename)]
}

fn op_or_older() -> impl Strategy<Value = Op> {
    prop_oneof![6 => op(), 1 => Just(Op::Older)]
}

/// Apart from [`op`], whose seeds would stand for other operations.
fn op_or_set_clock() -> impl Strategy<Value = Op> {
    prop_oneof![
        8 => op(),
        1 => Just(Op::Wait(60)),
        2 => prop::sample::select(vec![-SET_BY, -20, 20, SET_BY]).prop_map(Op::SetClock),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn no_run_of_operations_loses_or_repeats_a_mutation(ops in prop::collection::vec(op(), 1..12)) {
        crash_everywhere(&ops);
    }

    #[test]
    fn no_setting_of_the_clock_loses_or_repeats_a_mutation(
        ops in prop::collection::vec(op_or_set_clock(), 1..12)
    ) {
        crash_everywhere(&ops);
    }

    #[test]
    fn no_missing_handler_loses_or_repeats_a_mutation(
        ops in prop::collection::vec(op_or_late(), 1..12)
    ) {
        crash_everywhere(&ops);
    }

    #[test]
    fn no_renamed_mutation_is_lost_or_repeated(
        ops in prop::collection::vec(op_or_renamed(), 1..12)
    ) {
        crash_everywhere(&ops);
    }

    #[test]
    fn no_write_of_an_older_version_loses_or_repeats_a_mutation(
        ops in prop::collection::vec(op_or_older(), 1..14)
    ) {
        crash_everywhere(&ops);
    }

    #[test]
    fn no_fault_of_the_store_loses_or_repeats_a_mutation(
        ops in prop::collection::vec(op_or_fault(), 1..16)
    ) {
        crash_everywhere(&ops);
    }
}
