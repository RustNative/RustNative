//! The local actor system's failure paths: unreadable storage (L9-F30),
//! alarms that crash or re-arm (L9-F30, L9-F56), bounded mailboxes and
//! actor counts (L9-F30, Task 8.5), panicking handlers, and messages sent
//! as an idle actor exits (L9-F35).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rustnative_durable::{Actor, ActorContext, LocalActorSystem, Storage, StorageError};
use rustnative_server::db::Db;

static ALARMS: AtomicU32 = AtomicU32::new(0);

/// Counts; `0` panics; its alarm panics the first time and re-arms itself
/// for an hour.
struct Counter(u32);

#[async_trait::async_trait]
impl Actor for Counter {
    type Message = u32;
    type Reply = u32;

    fn start(_: &str, storage: &Storage) -> Result<Self, StorageError> {
        Ok(Self(storage.get("count")?.unwrap_or_default()))
    }

    async fn handle(&mut self, add: u32, context: &ActorContext) -> u32 {
        assert!(add != 0, "a bug in the handler");
        if add == 1000 {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        self.0 += add;
        context.storage().put("count", &self.0).unwrap();
        if add == 7 {
            context.set_alarm(Duration::ZERO).unwrap();
        }
        self.0
    }

    async fn alarm(&mut self, context: &ActorContext) {
        let first = ALARMS.fetch_add(1, Ordering::SeqCst) == 0;
        assert!(!first, "the process died in the alarm");
        context.set_alarm(Duration::from_secs(3600)).unwrap();
    }
}

/// Reads with a connection of its own, still held while it stores.
struct Holder(Db);

static HOLDERS_DB: std::sync::OnceLock<Db> = std::sync::OnceLock::new();

#[async_trait::async_trait]
impl Actor for Holder {
    type Message = ();
    type Reply = i64;

    fn start(_: &str, _: &Storage) -> Result<Self, StorageError> {
        Ok(Self(HOLDERS_DB.get().expect("the test set it").clone()))
    }

    async fn handle(&mut self, (): (), context: &ActorContext) -> i64 {
        let held = self.0.get().unwrap();
        let one = held.query_row("SELECT 1", [], |row| row.get(0)).unwrap();
        context.storage().put("count", &one).unwrap();
        one
    }
}

// L9-F40: with one pooled connection, an actor's storage waited for the
// connection the actor itself held. On a thread, for a deadlock blocks the
// timer that would report it.
#[test]
fn an_actor_holding_the_only_connection_can_still_store() {
    let (done, answered) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let db = HOLDERS_DB.get_or_init(|| Db::memory("actors-holder", 1).unwrap()).clone();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let reply = runtime.block_on(async {
            let system =
                LocalActorSystem::<Holder>::new(db.clone(), Duration::from_secs(5)).unwrap();
            system.ask("a", ()).await
        });
        done.send((reply, stored(&db, "a"))).unwrap();
    });
    let (reply, stored) =
        answered.recv_timeout(Duration::from_secs(10)).expect("it answered, without a deadlock");
    assert_eq!((reply, stored.as_deref()), (Ok(1), Some("1")));
}

fn stored(db: &Db, actor: &str) -> Option<String> {
    db.get()
        .unwrap()
        .query_row(
            "SELECT value FROM _actor_storage WHERE actor = ?1 AND key = 'count'",
            [actor],
            |row| row.get(0),
        )
        .ok()
}

// L9-F30: a value that does not decode stops the actor; it is not read as
// empty and then overwritten.
#[tokio::test]
async fn an_undecodable_value_is_an_error_not_an_empty_state() {
    let db = Db::memory("actors-undecodable", 2).unwrap();
    let system = LocalActorSystem::<Counter>::new(db.clone(), Duration::from_secs(1)).unwrap();
    db.get()
        .unwrap()
        .execute(
            "INSERT INTO _actor_storage (actor, key, value) VALUES ('a', 'count', '\"many\"')",
            [],
        )
        .unwrap();
    let error = system.ask("a", 1).await.unwrap_err();
    assert!(error.contains("count"), "{error}");
    // U46, after U36 N2: it quoted the stored value.
    assert!(!error.contains("many"), "{error}");
    assert_eq!(stored(&db, "a").as_deref(), Some("\"many\""), "the real state is untouched");
}

// L9-F30, L9-F56: an alarm is deleted only once it is handled, and only if
// the actor did not set another meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupted_alarm_fires_again_and_a_reset_one_is_kept() {
    let db = Db::memory("actors-alarms", 2).unwrap();
    let system = LocalActorSystem::<Counter>::new(db.clone(), Duration::from_secs(5)).unwrap();
    system.ask("a", 7).await.unwrap();
    assert_eq!(system.fire_alarms().unwrap(), 1);
    assert_eq!(system.fire_alarms().unwrap(), 0, "being delivered: not delivered twice");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(system.fire_alarms().unwrap(), 1, "its handler crashed: delivered again");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(ALARMS.load(Ordering::SeqCst), 2);
    let at: i64 = db
        .get()
        .unwrap()
        .query_row("SELECT at FROM _actor_alarms WHERE actor = 'a'", [], |row| row.get(0))
        .unwrap();
    assert!(at > 0, "the alarm set while handling is kept");
    assert_eq!(system.fire_alarms().unwrap(), 0, "and it is not due");
    assert_eq!(system.ask("a", 1).await.unwrap(), 8, "the state survived the restart");
}

// Task 8.5, L9-F30: a full mailbox and the actor limit refuse at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_mailbox_and_the_actor_limit_refuse_rather_than_queue() {
    let db = Db::memory("actors-limits", 2).unwrap();
    let system = LocalActorSystem::<Counter>::new(db, Duration::from_secs(5)).unwrap().limits(1, 1);
    let busy = system.clone();
    let handling = tokio::spawn(async move { busy.ask("a", 1000).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let waiting = system.clone();
    let queued = tokio::spawn(async move { waiting.ask("a", 1).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let refused = system.ask("a", 1).await.unwrap_err();
    assert!(refused.contains("full"), "{refused}");
    let limited = system.ask("b", 1).await.unwrap_err();
    assert!(limited.contains("limit"), "{limited}");
    assert_eq!(handling.await.unwrap().unwrap(), 1000);
    assert_eq!(queued.await.unwrap().unwrap(), 1001, "the queued message was handled");
}

// A panicking handler answers with an error, and the actor restarts from
// its storage.
#[tokio::test]
async fn a_panicking_handler_answers_with_an_error_and_restarts() {
    let db = Db::memory("actors-panic", 2).unwrap();
    let system = LocalActorSystem::<Counter>::new(db, Duration::from_secs(5)).unwrap();
    assert_eq!(system.ask("a", 2).await.unwrap(), 2);
    assert!(system.ask("a", 0).await.unwrap_err().contains("panicked"));
    assert_eq!(system.ask("a", 3).await.unwrap(), 5);
}

// L9-F35: a message that arrives as an idle actor exits is still handled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_message_is_lost_as_an_idle_actor_exits() {
    let db = Db::memory("actors-eviction-race", 4).unwrap();
    let system = LocalActorSystem::<Counter>::new(db, Duration::from_millis(1)).unwrap();
    for expected in 1..=200 {
        let total = system.ask("a", 1).await.unwrap_or_else(|error| panic!("{expected}: {error}"));
        assert_eq!(total, expected);
        tokio::time::sleep(Duration::from_micros(900)).await;
    }
}

static INSIDE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OVERLAPS: AtomicU32 = AtomicU32::new(0);

/// Adds slowly, noticing if another instance of itself is handling too.
struct Careful(u32);

#[async_trait::async_trait]
impl Actor for Careful {
    type Message = u32;
    type Reply = u32;

    fn start(_: &str, storage: &Storage) -> Result<Self, StorageError> {
        Ok(Self(storage.get("count")?.unwrap_or_default()))
    }

    async fn handle(&mut self, add: u32, context: &ActorContext) -> u32 {
        if INSIDE.swap(true, Ordering::SeqCst) {
            OVERLAPS.fetch_add(1, Ordering::SeqCst);
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
        self.0 += add;
        context.storage().put("count", &self.0).unwrap();
        INSIDE.store(false, Ordering::SeqCst);
        self.0
    }
}

// I1 (U14 review): while an evicted instance handles what was sent before
// its eviction, a new instance of the same id waits for it: one message
// at a time, and no update lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_evicted_instance_and_its_successor_never_overlap() {
    let db = Db::memory("actors-successor", 4).unwrap();
    let system = LocalActorSystem::<Careful>::new(db, Duration::from_millis(1)).unwrap();
    let senders: Vec<_> = (0..8)
        .map(|index| {
            let system = system.clone();
            tokio::spawn(async move {
                for round in 0..40 {
                    system.ask("a", 1).await.unwrap();
                    let pause = (index * 7 + round * 3) % 4;
                    tokio::time::sleep(Duration::from_micros(400 * pause)).await;
                }
            })
        })
        .collect();
    for sender in senders {
        sender.await.unwrap();
    }
    assert_eq!(OVERLAPS.load(Ordering::SeqCst), 0, "two instances handled at once");
    assert_eq!(system.ask("a", 0).await.unwrap(), 320, "no update lost");
}
