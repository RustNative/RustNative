//! A client that does what comes to it, on three instances that hold its
//! session, with everything lost on the way that can be.
//!
//! What must hold, at every tree the client takes: the state has what the
//! client did, in the order it did it and each once, and lacks only
//!
//! - what changes nothing,
//! - a value the client itself replaced before it was answered,
//! - what was not answered yet, and then nothing done after it either.
//!
//! So nothing is lost of which the client was told that it is done. Without a
//! database, and within the grace period, it always gets its own session. With
//! one it may have to start afresh (its seal was used up, and the instance that
//! did is gone), and sees that by another session; but it never goes on in its
//! own with something missing.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustnative_core::wire::{WireKind, WireNode};
use rustnative_core::{Component, ComponentContext, Event, Node, NodeId};
use rustnative_server::auth::session::Sealer;
use rustnative_server::config::Secret;
use rustnative_server::db::Db;
use rustnative_sync::live::{LiveApp, LiveServer};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::Role;

const BUTTONS: i64 = 32;

/// Keeps every event it got, beside a clock.
struct Logged {
    log: Vec<i64>,
    now: u64,
    clock: watch::Receiver<u64>,
}

impl Component for Logged {
    type Props = ();
    type Message = u64;
    fn new((): ()) -> Self {
        unreachable!("only ever a root")
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut nodes = vec![
            Node::label("log", serde_json::to_string(&self.log).unwrap()),
            Node::label("clock", self.now.to_string()),
            Node::slider("one", 0, 0, 1_000_000),
            Node::slider("two", 0, 0, 1_000_000),
        ];
        nodes.extend((0..BUTTONS).map(|button| Node::button(format!("b{button}"), "Press")));
        Node::column("all", nodes)
    }
    fn render(&mut self, context: &mut ComponentContext<'_, u64>) -> Node {
        let (mut clock, shown) = (self.clock.clone(), self.now);
        context.spawn(async move {
            let later = clock.wait_for(|now| *now > shown).await.map(|now| *now);
            match later {
                Ok(now) => now,
                Err(_) => std::future::pending().await,
            }
        });
        self.view()
    }
    fn message(&mut self, now: u64) {
        self.now = now;
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } => {
                let pressed = |button: &i64| target == NodeId::from_key(&format!("b{button}"));
                self.log.extend((0..BUTTONS).find(pressed));
            }
            Event::ValueChanged { value, .. } => self.log.push(value),
            _ => {}
        }
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!({ "log": self.log, "now": self.now }))
    }
}

struct App(watch::Receiver<u64>);

impl LiveApp for App {
    type Root = Logged;
    fn root(&self, snapshot: Option<Value>) -> Logged {
        let state = snapshot.unwrap_or_default();
        Logged {
            log: serde_json::from_value(state["log"].clone()).unwrap_or_default(),
            now: state["now"].as_u64().unwrap_or(0),
            clock: self.0.clone(),
        }
    }
}

/// The log that `tree` shows.
fn log_of(tree: &WireNode) -> Option<Vec<i64>> {
    match &tree.content {
        WireKind::Label { text } => serde_json::from_str(text).ok(),
        WireKind::Column { children, .. } => children.iter().find_map(log_of),
        _ => None,
    }
}

struct Instance {
    server: Arc<LiveServer<App>>,
    tick: watch::Sender<u64>,
}

fn instance(db: Option<&Db>) -> Instance {
    let (tick, clock) = watch::channel(0);
    let server = LiveServer::new(App(clock), Duration::from_secs(60));
    let (sealer, lifetime) = (Sealer::new(&Secret::new([7; 32])), Duration::from_secs(120));
    match db {
        Some(db) => server.seal_snapshots_once(sealer, lifetime, db.clone()).unwrap(),
        None => server.seal_snapshots(sealer, lifetime),
    }
    Instance { server, tick }
}

#[derive(Clone, Copy, Debug)]
enum Did {
    Click(i64),
    /// Something that changes nothing.
    Still,
    /// A new value of one of the two sliders.
    Value(&'static str, i64),
}

impl Did {
    fn frame(self, sequence: u64) -> Value {
        let event = match self {
            Self::Click(button) => json!({ "event": "click", "target": format!("b{button}") }),
            Self::Still => json!({ "event": "click", "target": "clock" }),
            Self::Value(slider, value) => {
                json!({ "event": "value_changed", "target": slider, "value": value })
            }
        };
        json!({ "frame": "event", "sequence": sequence, "event": event })
    }
}

/// A connection, and what the client sent that has not reached the server.
struct Line {
    socket: WebSocketStream<tokio::io::DuplexStream>,
    way: VecDeque<Value>,
    welcomed: bool,
}

impl Line {
    async fn delivers(&mut self, count: usize) {
        for frame in self.way.drain(..count.min(self.way.len())) {
            // The server may have closed it.
            drop(self.socket.send(Message::Text(frame.to_string())).await);
        }
    }

    /// The next frame within `wait`; `Err` once it is closed.
    async fn reads(&mut self, wait: Duration) -> Result<Option<Value>, ()> {
        match tokio::time::timeout(wait, self.socket.next()).await {
            Err(_) => Ok(None),
            Ok(Some(Ok(Message::Text(text)))) => Ok(Some(serde_json::from_str(&text).unwrap())),
            Ok(_) => Err(()),
        }
    }
}

/// One thing the client did.
struct Done {
    sequence: u64,
    did: Did,
    /// A newer value took its place before it was answered.
    replaced: bool,
}

/// The client, as `rn.js` and `LiveClient` are.
#[derive(Default)]
struct Client {
    session: Value,
    secret: Value,
    sealed: Value,
    /// The session `sealed` is of.
    sealed_of: Value,
    sequence: u64,
    acknowledged: u64,
    /// Everything it did in this session.
    done: Vec<Done>,
    unanswered: Vec<(u64, Did)>,
    trees: u32,
}

impl Client {
    async fn calls(&self, instance: &Instance) -> Line {
        let (near, far) = tokio::io::duplex(1 << 20);
        let mut socket = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
        let server = Arc::clone(&instance.server);
        tokio::spawn(async move {
            server.accept(far).await;
        });
        let hello = json!({
            "frame": "hello", "session": self.session, "secret": self.secret,
            "sealed": self.sealed,
        });
        socket.send(Message::Text(hello.to_string())).await.unwrap();
        Line { socket, way: VecDeque::new(), welcomed: false }
    }

    fn does(&mut self, did: Did, line: Option<&mut Line>) {
        if let (Did::Value(slider, _), Some(&(sequence, Did::Value(last, _)))) =
            (did, self.unanswered.last())
            && slider == last
        {
            self.unanswered.pop();
            let before = self.done.iter_mut().find(|done| done.sequence == sequence);
            before.unwrap().replaced = true;
        }
        self.sequence += 1;
        let sequence = self.sequence;
        self.unanswered.push((sequence, did));
        self.done.push(Done { sequence, did, replaced: false });
        if let Some(line) = line.filter(|line| line.welcomed) {
            line.way.push_back(did.frame(sequence));
        }
    }

    /// Takes a frame. Where to go, if it is a drain's.
    fn takes(&mut self, frame: &Value, line: &mut Line, afresh: bool, at: &str) -> Option<usize> {
        if frame["frame"] == "welcome" {
            if !self.session.is_null() && self.session != frame["session"] {
                assert!(afresh || self.sealed_of != self.session, "{at}: it starts afresh");
                self.unanswered.clear();
                self.done.clear();
            }
            (self.session, self.secret) = (frame["session"].clone(), frame["secret"].clone());
            line.welcomed = true;
            line.way.extend(self.unanswered.iter().map(|(sequence, did)| did.frame(*sequence)));
            return None;
        }
        if frame["sealed"].is_string() {
            (self.sealed, self.sealed_of) = (frame["sealed"].clone(), self.session.clone());
        }
        if let Some(sequence) = frame["acknowledged"].as_u64() {
            let done = self.acknowledged.max(sequence);
            self.acknowledged = done;
            self.unanswered.retain(|(sequence, _)| *sequence > done);
        }
        if frame["frame"] == "tree" {
            let tree: WireNode = serde_json::from_value(frame["tree"].clone()).unwrap();
            self.trees += 1;
            self.checks(&log_of(&tree).unwrap(), at);
        }
        (frame["frame"] == "drain")
            .then(|| frame["to"].as_str().unwrap().strip_prefix("ws://").unwrap().parse().unwrap())
    }

    /// The invariant above, for a state with `log`.
    fn checks(&self, log: &Vec<i64>, at: &str) {
        let (mut there, mut missing) = (0, None);
        for Done { sequence, did, replaced } in &self.done {
            let entry = match did {
                Did::Still => continue,
                Did::Click(entry) | Did::Value(_, entry) => entry,
            };
            if log.get(there) == Some(entry) {
                assert_eq!(missing, None, "{at}: {sequence} is there, one before is not: {log:?}");
                there += 1;
            } else if !replaced {
                assert!(
                    *sequence > self.acknowledged,
                    "{at}: {did:?} is lost, number {sequence} of {} answered: {log:?}",
                    self.acknowledged
                );
                missing.get_or_insert(*sequence);
            }
        }
        assert_eq!(there, log.len(), "{at}: something not done, or done twice: {log:?}");
    }
}

/// Numbers that are the same each time.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).unwrap() % bound
    }
}

/// One client, for 400 steps and until everything is answered.
async fn run(seed: u64, db: Option<Db>) {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut on = [(); 3].map(|()| instance(db.as_ref()));
    let mut client = Client::default();
    let (mut entry, mut now) = (0, 0);
    let mut line = Some(client.calls(&on[0]).await);
    // Those it left, with what is still on its way.
    let mut left: Vec<Line> = Vec::new();
    for step in 0..400 {
        let at = format!("seed {seed} step {step}");
        match random.below(20) {
            0..=6 if client.unanswered.len() < 20 => {
                entry += 1;
                let did = match random.below(6) {
                    0 | 1 => Did::Click(entry % BUTTONS),
                    2 => Did::Still,
                    3 | 4 => Did::Value("one", 100 + entry),
                    _ => Did::Value("two", 100 + entry),
                };
                client.does(did, line.as_mut());
            }
            7..=9 => {
                if let Some(line) = &mut line {
                    line.delivers(1 + random.below(4)).await;
                }
            }
            10..=13 => {
                let Some(mut open) = line.take() else { continue };
                let (mut closed, mut elsewhere) = (false, None);
                for _ in 0..=random.below(5) {
                    match open.reads(Duration::from_millis([0, 2, 35][random.below(3)])).await {
                        Ok(Some(frame)) => {
                            elsewhere = client.takes(&frame, &mut open, db.is_some(), &at);
                        }
                        Ok(None) => break,
                        Err(()) => closed = true,
                    }
                    if closed || elsewhere.is_some() {
                        break;
                    }
                }
                if let Some(to) = elsewhere {
                    line = Some(client.calls(&on[to]).await);
                } else if !closed {
                    line = Some(open);
                }
            }
            14 | 15 => {
                now += 1;
                on[random.below(3)].tick.send_replace(now);
            }
            // It goes elsewhere, or is cut off; what it sent may still come.
            16 | 17 => {
                left.extend(line.take().filter(|_| random.below(2) == 0));
                if random.below(5) > 0 {
                    line = Some(client.calls(&on[random.below(3)]).await);
                }
            }
            18 if !left.is_empty() => {
                let which = random.below(left.len());
                left[which].delivers(random.below(6)).await;
                if random.below(3) == 0 {
                    drop(left.remove(which));
                }
            }
            // A deploy.
            19 if random.below(4) == 0 => {
                let which = random.below(3);
                let old = std::mem::replace(&mut on[which], instance(db.as_ref()));
                let to = format!("ws://{which}");
                old.server.instances([to.clone()]).unwrap();
                old.server.drain(&to, Duration::ZERO).unwrap();
            }
            _ => {}
        }
        if line.is_none() && random.below(3) == 0 {
            line = Some(client.calls(&on[random.below(3)]).await);
        }
    }
    // All is answered at last, and is there wherever the client goes.
    for which in [0, 1, 2, 0] {
        let at = format!("seed {seed} at the end on {which}");
        let settles = async {
            let (mut trees, mut quiet) = (client.trees, 0);
            let mut line = client.calls(&on[which]).await;
            while quiet < 2 || !client.unanswered.is_empty() || client.trees == trees {
                line.delivers(50).await;
                match line.reads(Duration::from_millis(40)).await {
                    Ok(Some(frame)) => {
                        quiet = 0;
                        client.takes(&frame, &mut line, db.is_some(), &at);
                    }
                    Ok(None) => quiet += 1,
                    Err(()) => {
                        (trees, quiet) = (client.trees, 0);
                        line = client.calls(&on[which]).await;
                    }
                }
            }
        };
        let settled = tokio::time::timeout(Duration::from_secs(20), settles).await;
        assert!(settled.is_ok(), "{at}: it never settles");
    }
}

/// Forty clients, all at once.
async fn many(db: impl Fn(u64) -> Option<Db>) {
    let runs: Vec<_> = (1..=40).map(|seed| tokio::spawn(run(seed, db(seed)))).collect();
    let mut failed = 0;
    for run in runs {
        failed += u32::from(run.await.is_err());
    }
    assert_eq!(failed, 0, "clients for which it does not hold");
}

// U51 R2, and what each review after it found.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whatever_happens_nothing_answered_is_lost() {
    many(|_| None).await;
}

// U51 fourth review 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whatever_happens_nothing_answered_is_lost_with_a_database() {
    many(|seed| Some(Db::memory(&format!("live-random-{seed}"), 2).unwrap())).await;
}
