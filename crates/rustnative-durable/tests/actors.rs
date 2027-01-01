//! The local actor system's failure paths: unreadable storage (L9-F30),
//! alarms that crash or re-arm (L9-F30, L9-F56), bounded mailboxes and
//! actor counts (L9-F30, Task 8.5), panicking handlers, and messages sent
//! as an idle actor exits (L9-F35).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

#[path = "common/beside.rs"]
mod beside;
mod common;
#[path = "common/writer.rs"]
mod writer;

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use beside::{beside_a_reader, beside_a_write};
use common::steady;
use rustnative_durable::{Actor, ActorContext, AskError, LocalActorSystem, Storage, StorageError};
use rustnative_server::db::Db;
use writer::hold_the_writer;

static ALARMS: AtomicU32 = AtomicU32::new(0);

/// What a panic is raised with, whose own drop panics too.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's own drop");
    }
}

/// Counts; `0` panics, and `13` with a [`Bomb`]; its alarm panics the first time and re-arms itself
/// for an hour.
struct Counter(u32);

#[async_trait::async_trait]
impl Actor for Counter {
    type Message = u32;
    type Reply = u32;

    async fn start(_: &str, storage: &Storage) -> Result<Self, StorageError> {
        Ok(Self(storage.get("count").await?.unwrap_or_default()))
    }

    async fn handle(&mut self, add: u32, context: &ActorContext) -> u32 {
        assert!(add != 0, "a bug in the handler");
        if add == 13 {
            std::panic::panic_any(Bomb);
        }
        if add == 1000 {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        self.0 += add;
        context.storage().put("count", &self.0).await.unwrap();
        if add == 7 {
            context.set_alarm(Duration::ZERO).await.unwrap();
        }
        self.0
    }

    async fn alarm(&mut self, context: &ActorContext) {
        let first = ALARMS.fetch_add(1, Ordering::SeqCst) == 0;
        assert!(!first, "the process died in the alarm");
        context.set_alarm(Duration::from_secs(3600)).await.unwrap();
    }
}

/// Reads with a connection of its own, still held while it stores.
struct Holder(Db);

static HOLDERS_DB: std::sync::OnceLock<Db> = std::sync::OnceLock::new();

#[async_trait::async_trait]
impl Actor for Holder {
    type Message = ();
    type Reply = i64;

    async fn start(_: &str, _: &Storage) -> Result<Self, StorageError> {
        Ok(Self(HOLDERS_DB.get().expect("the test set it").clone()))
    }

    async fn handle(&mut self, (): (), context: &ActorContext) -> i64 {
        let held = self.0.get().unwrap();
        let one = held.query_row("SELECT 1", [], |row| row.get(0)).unwrap();
        context.storage().put("count", &one).await.unwrap();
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

/// What `error` and every cause behind it say.
fn chain(error: &dyn std::error::Error) -> String {
    let causes = std::iter::successors(error.source(), |cause| cause.source());
    causes.fold(format!("{error} {error:?}"), |text, cause| format!("{text}\n{cause} {cause:?}"))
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
    db.blocking_writer()
        .unwrap()
        .execute(
            "INSERT INTO _actor_storage (actor, key, value) VALUES ('a', 'count', '\"many\"')",
            [],
        )
        .unwrap();
    let error = system.ask("a", 1).await.unwrap_err();
    assert!(matches!(error, AskError::Storage(_)), "{error:?}");
    assert!(error.to_string().contains("count"), "{error}");
    // U46, after U36 N2: it quoted the stored value.
    assert!(!chain(&error).contains("many"), "{}", chain(&error));
    assert_eq!(stored(&db, "a").as_deref(), Some("\"many\""), "the real state is untouched");
}

// L9-F30, L9-F56: an alarm is deleted only once it is handled, and only if
// the actor did not set another meanwhile.
#[tokio::test(start_paused = true)]
async fn an_interrupted_alarm_fires_again_and_a_reset_one_is_kept() {
    let db = Db::memory("actors-alarms", 2).unwrap();
    steady(&db);
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let system = LocalActorSystem::<Counter>::new(db.clone(), Duration::from_secs(5))
        .unwrap()
        .with_clock(Arc::clone(&clock));
    system.ask("a", 7).await.unwrap();
    assert_eq!(system.fire_alarms().await.unwrap(), 1);
    assert_eq!(system.fire_alarms().await.unwrap(), 0, "being delivered: not delivered twice");
    // Handled after the alarm that is before it in the mailbox.
    assert_eq!(system.ask("a", 1).await.unwrap(), 8, "the state survived the restart");
    clock.fetch_add(2000, Ordering::SeqCst);
    assert_eq!(system.fire_alarms().await.unwrap(), 1, "its handler crashed: delivered again");
    assert_eq!(system.ask("a", 1).await.unwrap(), 9);
    assert_eq!(ALARMS.load(Ordering::SeqCst), 2);
    let at: i64 = db
        .get()
        .unwrap()
        .query_row("SELECT at FROM _actor_alarms WHERE actor = 'a'", [], |row| row.get(0))
        .unwrap();
    assert!(at > 0, "the alarm set while handling is kept");
    assert_eq!(system.fire_alarms().await.unwrap(), 0, "and it is not due");
}

/// How often a [`Reminder`]'s alarm was handled, for each id.
static HANDLED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Sets its alarm so many seconds from now, and answers how many it counted.
/// Its storage is the one it was started with. `busy` does not answer how many
/// before [`BUSY`] lets it.
struct Reminder(Storage);

static BUSY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(0);

#[async_trait::async_trait]
impl Actor for Reminder {
    type Message = Option<u64>;
    type Reply = u32;

    async fn start(_: &str, storage: &Storage) -> Result<Self, StorageError> {
        Ok(Self(storage.clone()))
    }

    async fn handle(&mut self, after: Option<u64>, context: &ActorContext) -> u32 {
        if let Some(seconds) = after {
            context.set_alarm(Duration::from_secs(seconds)).await.unwrap();
        } else if context.id() == "busy" {
            BUSY.acquire().await.unwrap().forget();
        }
        self.0.get("count").await.unwrap().unwrap_or_default()
    }

    async fn alarm(&mut self, context: &ActorContext) {
        HANDLED.lock().unwrap().push(context.id().to_owned());
        let count = self.0.get::<u32>("count").await.unwrap().unwrap_or_default() + 1;
        self.0.put("count", &count).await.unwrap();
        assert_eq!(
            context.storage().get("count").await.unwrap(),
            Some(count),
            "it reads its own write"
        );
        if count < 3 {
            context.set_alarm(Duration::from_secs(1)).await.unwrap();
        }
    }
}

fn handled(id: &str) -> usize {
    HANDLED.lock().unwrap().iter().filter(|handled| *handled == id).count()
}

/// Reminders in a database of their own, at a time the test moves.
fn reminders(name: &str) -> (LocalActorSystem<Reminder>, Db, Arc<AtomicU64>) {
    let (db, clock) = (Db::memory(name, 2).unwrap(), Arc::new(AtomicU64::new(1_000_000)));
    steady(&db);
    let system = LocalActorSystem::new(db.clone(), Duration::from_secs(5)).unwrap();
    (system.with_clock(Arc::clone(&clock)), db, clock)
}

// E.4 (U24)
#[tokio::test(start_paused = true)]
async fn an_alarm_fires_when_the_clock_says_so() {
    let (system, _db, clock) = reminders("actors-clock");
    system.ask("clock", Some(3600)).await.unwrap();
    clock.fetch_add(3_599_999, Ordering::SeqCst);
    assert_eq!(system.fire_alarms().await.unwrap(), 0);
    clock.fetch_add(1, Ordering::SeqCst);
    assert_eq!(system.fire_alarms().await.unwrap(), 1);
    assert_eq!(system.ask("clock", None).await.unwrap(), 1);
}

// U22 fix round 1: the alarm was handled, could not be cleared, and was
// handled again on top of what it had stored.
#[tokio::test(start_paused = true)]
async fn an_alarm_whose_end_is_not_stored_changed_nothing() {
    let (system, db, clock) = reminders("actors-alarm-once");
    system.ask("once", Some(0)).await.unwrap();
    db.blocking_writer()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER stuck BEFORE DELETE ON _actor_alarms
             BEGIN SELECT RAISE(ABORT, 'no room'); END",
        )
        .unwrap();
    assert_eq!(system.fire_alarms().await.unwrap(), 1);
    assert_eq!(system.ask("once", None).await.unwrap(), 0, "its write went with its end");
    db.blocking_writer().unwrap().execute_batch("DROP TRIGGER stuck").unwrap();
    clock.fetch_add(2000, Ordering::SeqCst);
    assert_eq!(system.fire_alarms().await.unwrap(), 1, "delivered again");
    assert_eq!(system.ask("once", None).await.unwrap(), 1, "counted once");
    assert_eq!(handled("once"), 2);
    assert_eq!(system.fire_alarms().await.unwrap(), 0, "the one it set is a second away");
    clock.fetch_add(1000, Ordering::SeqCst);
    assert_eq!(system.fire_alarms().await.unwrap(), 1, "and was stored with its count");
}

// A46: its lease ran out while it waited in the mailbox, so it was sent
// twice.
#[tokio::test(start_paused = true)]
async fn an_alarm_sent_twice_is_handled_once() {
    let (system, _db, clock) = reminders("actors-alarm-twice");
    system.ask("busy", Some(0)).await.unwrap();
    let sent_twice = async {
        assert_eq!(system.fire_alarms().await.unwrap(), 1);
        clock.fetch_add(60_000, Ordering::SeqCst);
        assert_eq!(system.fire_alarms().await.unwrap(), 1, "the lease ran out");
        BUSY.add_permits(2);
    };
    // The first is before the alarms in the mailbox, and holds them up.
    let (before, ()) = tokio::join!(system.ask("busy", None), sent_twice);
    assert_eq!(before.unwrap(), 0);
    assert_eq!(system.ask("busy", None).await.unwrap(), 1);
    assert_eq!(handled("busy"), 1);
}

// As of a full disk, at each place on an alarm's way: it is delivered again.
#[tokio::test(start_paused = true)]
async fn an_alarm_is_not_lost_to_an_error_of_the_database() {
    let run = |db: &Db, sql: &str| db.blocking_writer().unwrap().execute_batch(sql).unwrap();
    let gone = "ALTER TABLE _actor_alarms RENAME TO away";
    let back = "ALTER TABLE away RENAME TO _actor_alarms";
    let no_room = |when: &str| {
        format!(
            "CREATE TRIGGER no_{when} BEFORE {when} ON _actor_alarms
             BEGIN SELECT RAISE(ABORT, 'no room'); END;"
        )
    };
    let (system, db, clock) = reminders("actors-alarm-errors");

    // Before it is taken: `fire_alarms` says so, and the next one delivers it.
    for (id, breaks, mends) in
        [("read", gone.to_owned(), back), ("claimed", no_room("UPDATE"), "DROP TRIGGER no_UPDATE")]
    {
        system.ask(id, Some(0)).await.unwrap();
        run(&db, &breaks);
        system.fire_alarms().await.expect_err(id);
        run(&db, mends);
        assert_eq!(system.fire_alarms().await.unwrap(), 1, "{id}");
        assert_eq!(system.ask(id, None).await.unwrap(), 1, "{id}");
        assert_eq!(handled(id), 1, "{id}");
        run(&db, "DELETE FROM _actor_alarms");
    }

    // Once its actor has it, and its lease cannot be given back either: it
    // fires again when that has run out.
    let both = no_room("DELETE") + &no_room("UPDATE");
    for (id, breaks, mends, times) in [
        ("looked at", gone, back, 0),
        ("ended", both.as_str(), "DROP TRIGGER no_DELETE; DROP TRIGGER no_UPDATE", 1),
    ] {
        system.ask(id, Some(0)).await.unwrap();
        assert_eq!(system.fire_alarms().await.unwrap(), 1, "{id}");
        run(&db, breaks);
        // Answered behind the alarm.
        assert_eq!(system.ask(id, None).await.unwrap(), 0, "{id}: what it did is not kept");
        assert_eq!(handled(id), times, "{id}");
        run(&db, mends);
        assert_eq!(system.fire_alarms().await.unwrap(), 0, "{id}: it is leased");
        clock.fetch_add(60_000, Ordering::SeqCst);
        assert_eq!(system.fire_alarms().await.unwrap(), 1, "{id}");
        assert_eq!(system.ask(id, None).await.unwrap(), 1, "{id}");
        assert_eq!(handled(id), times + 1, "{id}");
        run(&db, "DELETE FROM _actor_alarms");
    }
}

/// A write to the table of the alarms that changes nothing.
const ALARMS_WRITTEN: &str = "UPDATE _actor_alarms SET failures = failures";

// Nobody but standard error hears of an error on an alarm's way, and in a
// database in memory each of these was one: the alarm came late, or twice.
#[tokio::test]
async fn an_alarm_is_looked_for_once_a_write_is_over() {
    let (system, db, _clock) = reminders("actors-locked-due");
    system.ask("due", Some(0)).await.unwrap();
    assert_eq!(beside_a_write(&db, ALARMS_WRITTEN, system.fire_alarms()).await.unwrap(), 1);
}

#[tokio::test]
async fn an_alarm_is_taken_once_nobody_reads_it() {
    let (system, db, _clock) = reminders("actors-locked-claim");
    system.ask("taken", Some(0)).await.unwrap();
    assert_eq!(beside_a_reader(&db, "_actor_alarms", system.fire_alarms()).await.unwrap(), 1);
}

#[tokio::test]
async fn an_actor_looks_at_its_alarm_once_a_write_is_over() {
    let (system, db, _clock) = reminders("actors-locked-look");
    system.ask("look", Some(0)).await.unwrap();
    assert_eq!(system.fire_alarms().await.unwrap(), 1);
    // Answered behind the alarm.
    let counted = beside_a_write(&db, ALARMS_WRITTEN, system.ask("look", None)).await;
    assert_eq!((counted.unwrap(), handled("look")), (1, 1));
}

#[tokio::test]
async fn an_alarms_end_is_stored_once_nobody_reads_it() {
    let (system, db, _clock) = reminders("actors-locked-end");
    system.ask("end", Some(0)).await.unwrap();
    assert_eq!(system.fire_alarms().await.unwrap(), 1);
    let counted = beside_a_reader(&db, "_actor_alarms", system.ask("end", None)).await;
    assert_eq!((counted.unwrap(), handled("end")), (1, 1));
}

#[tokio::test]
async fn an_alarm_is_given_back_once_nobody_reads_it() {
    let db = Db::memory("actors-locked-back", 2).unwrap();
    let system = stubborn(&db, &Arc::new(AtomicU64::new(1_000_000)));
    system.ask("back", true).await.unwrap();
    assert_eq!(system.fire_alarms().await.unwrap(), 1);
    beside_a_reader(&db, "_actor_alarms", system.ask("back", false)).await.unwrap();
    let failures = "SELECT failures FROM _actor_alarms";
    let failures: u32 = db.get().unwrap().query_row(failures, [], |row| row.get(0)).unwrap();
    assert_eq!(failures, 1);
}

/// Sets its alarm when asked to; the alarm always panics, that of `held`
/// once [`HELD`] lets it.
struct Stubborn;

static HELD: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(0);
static PANICKED: AtomicU32 = AtomicU32::new(0);
/// How many alarms have come to wait for [`HELD`], which lets them by in turn.
static WAITING: AtomicU32 = AtomicU32::new(0);

async fn until_waiting(alarms: u32) {
    while WAITING.load(Ordering::SeqCst) < alarms {
        tokio::task::yield_now().await;
    }
}

/// What `call` gives, which has half a minute and not the whole run: the clock
/// of a paused runtime would not count it.
async fn in_time<F: Future>(what: &str, call: F) -> F::Output {
    let mut call = std::pin::pin!(call);
    for _ in 0..30_000 {
        tokio::select! {
            biased;
            done = &mut call => return done,
            () = tokio::task::yield_now() => {}
        }
        std::thread::park_timeout(Duration::from_millis(1));
    }
    panic!("half a minute, and {what}");
}

#[async_trait::async_trait]
impl Actor for Stubborn {
    type Message = bool;
    type Reply = ();

    async fn start(_: &str, _: &Storage) -> Result<Self, StorageError> {
        Ok(Self)
    }

    async fn handle(&mut self, set: bool, context: &ActorContext) {
        if set {
            context.set_alarm(Duration::ZERO).await.unwrap();
        }
    }

    async fn alarm(&mut self, context: &ActorContext) {
        if context.id() == "held" {
            WAITING.fetch_add(1, Ordering::SeqCst);
            HELD.acquire().await.unwrap().forget();
            PANICKED.fetch_add(1, Ordering::SeqCst);
        }
        panic!("a bug in the alarm");
    }
}

fn stubborn(db: &Db, clock: &Arc<AtomicU64>) -> LocalActorSystem<Stubborn> {
    let system = LocalActorSystem::new(db.clone(), Duration::from_secs(3600)).unwrap();
    system.with_clock(Arc::clone(clock))
}

// U51 A1: it was delivered again by every `fire_alarms`.
#[tokio::test(start_paused = true)]
async fn an_alarm_whose_handler_always_panics_waits_longer_each_time() {
    let db = Db::memory("actors-alarm-loop", 2).unwrap();
    steady(&db);
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let system = stubborn(&db, &clock);
    system.ask("loops", true).await.unwrap();
    assert_eq!(system.fire_alarms().await.unwrap(), 1);
    for wait in [2000, 4000, 8000] {
        // Answered behind the alarm, which has panicked by then.
        system.ask("loops", false).await.unwrap();
        clock.fetch_add(wait - 1, Ordering::SeqCst);
        assert_eq!(system.fire_alarms().await.unwrap(), 0, "delivered again within {wait} ms");
        clock.fetch_add(1, Ordering::SeqCst);
        assert_eq!(system.fire_alarms().await.unwrap(), 1, "not delivered after {wait} ms");
    }
    system.ask("loops", true).await.unwrap();
    assert_eq!(system.fire_alarms().await.unwrap(), 1, "one that is set starts over");
}

// L9-F40: how often it had not been handled was read before the wait for the
// writer, and what another process counted meanwhile was left out.
#[tokio::test(start_paused = true)]
async fn an_alarm_waits_as_its_row_says_and_not_as_it_was_seen_before_the_claim() {
    let db = Db::memory("actors-alarm-count", 2).unwrap();
    steady(&db);
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let system = stubborn(&db, &clock);
    system.ask("counted", true).await.unwrap();
    let held = hold_the_writer(&db);
    {
        let mut firing = std::pin::pin!(system.fire_alarms());
        while db.writers_waiting() == 0 {
            tokio::select! {
                biased;
                fired = &mut firing => panic!("it did not wait for the writer: {fired:?}"),
                () = tokio::task::yield_now() => {}
            }
        }
        held.write("UPDATE _actor_alarms SET failures = 2");
        drop(held);
        assert_eq!(firing.await.unwrap(), 1);
    }
    // Answered behind the alarm, which has panicked by then.
    system.ask("counted", false).await.unwrap();
    let until = "SELECT lease_until FROM _actor_alarms";
    let until: i64 = db.get().unwrap().query_row(until, [], |row| row.get(0)).unwrap();
    assert_eq!(until, 1_008_000, "the third time in a row");
}

// U51 A1: the end of a delivery whose lease ran out freed the lease of the
// one after it, and a third was sent beside that.
#[tokio::test(start_paused = true)]
async fn a_delivery_that_lost_its_lease_does_not_free_another_ones() {
    let db = Db::memory("actors-alarm-token", 2).unwrap();
    steady(&db);
    let clock = Arc::new(AtomicU64::new(1_000_000));
    // As in two processes.
    let (slow, next) = (stubborn(&db, &clock), stubborn(&db, &clock));
    slow.ask("held", true).await.unwrap();
    assert_eq!(slow.fire_alarms().await.unwrap(), 1);
    // Both wait in turn, so the first to panic is the first delivery. Each
    // reads the database first, in a thread that may take its time.
    in_time("the first delivery is not at its alarm", until_waiting(1)).await;
    clock.fetch_add(60_000, Ordering::SeqCst);
    assert_eq!(next.fire_alarms().await.unwrap(), 1, "the lease ran out");
    in_time("the second delivery is not at its alarm", until_waiting(2)).await;
    HELD.add_permits(1);
    // Answered behind the alarm.
    in_time("the first delivery has not ended", slow.ask("held", false)).await.unwrap();
    assert_eq!(PANICKED.load(Ordering::SeqCst), 1);
    clock.fetch_add(30_000, Ordering::SeqCst);
    assert_eq!(slow.fire_alarms().await.unwrap(), 0, "sent beside the one that holds it");
}

// U51 D2: the clock was read once, before the wait for the writer.
#[tokio::test(start_paused = true)]
async fn the_wait_for_the_writer_does_not_come_off_an_alarms_lease() {
    let (system, db, clock) = reminders("actors-late-claim");
    system.ask("late", Some(0)).await.unwrap();
    let held = db.blocking_writer().unwrap();
    let runtime = tokio::runtime::Handle::current();
    let firing = std::thread::spawn(move || runtime.block_on(system.fire_alarms()).unwrap());
    while db.writers_waiting() == 0 {
        assert!(!firing.is_finished(), "it ended without waiting for the writer");
        std::thread::yield_now();
    }
    clock.fetch_add(50_000, Ordering::SeqCst);
    drop(held);
    assert_eq!(firing.join().unwrap(), 1);
    let until = "SELECT lease_until FROM _actor_alarms";
    let until: i64 = db.get().unwrap().query_row(until, [], |row| row.get(0)).unwrap();
    assert_eq!(until, 1_110_000, "a minute from the claim");
}

// Task 8.5, L9-F30: a full mailbox and the actor limit refuse at once.
#[tokio::test(start_paused = true)]
async fn a_full_mailbox_and_the_actor_limit_refuse_rather_than_queue() {
    let db = Db::memory("actors-limits", 2).unwrap();
    steady(&db);
    let system = LocalActorSystem::<Counter>::new(db, Duration::from_secs(5)).unwrap().limits(1, 1);
    let busy = system.clone();
    let handling = tokio::spawn(async move { busy.ask("a", 1000).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let waiting = system.clone();
    let queued = tokio::spawn(async move { waiting.ask("a", 1).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let refused = system.ask("a", 1).await.unwrap_err();
    assert!(refused == AskError::MailboxFull, "{refused}");
    let limited = system.ask("b", 1).await.unwrap_err();
    assert!(limited == AskError::TooManyActors(1), "{limited}");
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
    assert_eq!(system.ask("a", 0).await, Err(AskError::Panicked));
    assert_eq!(system.ask("a", 3).await.unwrap(), 5);
    assert_eq!(system.ask("a", 13).await, Err(AskError::Panicked));
    assert_eq!(system.ask("a", 3).await.unwrap(), 8);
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

    async fn start(_: &str, storage: &Storage) -> Result<Self, StorageError> {
        Ok(Self(storage.get("count").await?.unwrap_or_default()))
    }

    async fn handle(&mut self, add: u32, context: &ActorContext) -> u32 {
        if INSIDE.swap(true, Ordering::SeqCst) {
            OVERLAPS.fetch_add(1, Ordering::SeqCst);
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
        self.0 += add;
        context.storage().put("count", &self.0).await.unwrap();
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

/// Panics whenever it starts, but for the first time.
struct Unstartable;

static STARTS: AtomicU32 = AtomicU32::new(0);

#[async_trait::async_trait]
impl Actor for Unstartable {
    type Message = ();
    type Reply = ();

    async fn start(_: &str, _: &Storage) -> Result<Self, StorageError> {
        assert_eq!(STARTS.fetch_add(1, Ordering::SeqCst), 0, "a bug in the start");
        Ok(Self)
    }

    async fn handle(&mut self, (): (), context: &ActorContext) {
        context.set_alarm(Duration::ZERO).await.unwrap();
        panic!("so that it is started again");
    }
}

// Durable review D7: such a panic ended the actor's task. Whoever asked
// heard that the actor stopped, and its alarm waited out a lease of a minute
// each time, uncounted.
#[tokio::test(start_paused = true)]
async fn a_panic_as_an_actor_starts_is_a_failed_start() {
    let db = Db::memory("actors-unstartable", 2).unwrap();
    steady(&db);
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let system = LocalActorSystem::<Unstartable>::new(db, Duration::from_secs(3600)).unwrap();
    let system = system.with_clock(Arc::clone(&clock));
    system.ask("a", ()).await.unwrap_err();
    assert_eq!(system.fire_alarms().await.unwrap(), 1);
    for wait in [2000, 4000, 8000] {
        // Answered behind the alarm, which was released by then.
        let answer = system.ask("a", ()).await;
        assert_eq!(answer, Err(AskError::Panicked));
        clock.fetch_add(wait - 1, Ordering::SeqCst);
        assert_eq!(system.fire_alarms().await.unwrap(), 0, "delivered again within {wait} ms");
        clock.fetch_add(1, Ordering::SeqCst);
        assert_eq!(system.fire_alarms().await.unwrap(), 1, "not delivered after {wait} ms");
    }
}
