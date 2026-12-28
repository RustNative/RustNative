//! What waits for its turn to write: it holds up no other task, it is
//! stored whole or not at all, also with the application's own rows, and the
//! tables it writes to are in the format this program reads (L9-F40, plan
//! Task 1.9).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

#[path = "common/writer.rs"]
mod writer;

use std::cell::Cell;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustnative_durable::actor::SqliteBackend;
use rustnative_durable::{
    Actor, ActorContext, BatchResult, EventEnvelope, EventHandler, EventRunner, LocalActorSystem,
    LocalEngine, Signalled, Status, Storage, StorageError, Workflow, WorkflowContext,
    WorkflowError,
};
use rustnative_server::RequestScope;
use rustnative_server::db::{Db, DbError, rusqlite};
use serde_json::json;
use writer::{Held, hold_the_writer, line_up_for_the_writer};

/// Notes the events it handled, with their attempt.
#[derive(Default)]
struct Notes(Mutex<Vec<(String, u32)>>);

#[async_trait::async_trait]
impl EventHandler for Notes {
    async fn handle(&self, batch: &[EventEnvelope], _: &RequestScope) -> BatchResult {
        let events = batch.iter().map(|event| (event.id.clone(), event.attempt));
        self.0.lock().unwrap().extend(events);
        BatchResult::default()
    }
}

/// Waits for a person.
struct Approve;

#[async_trait::async_trait]
impl Workflow for Approve {
    const KIND: &'static str = "approve";
    type Input = ();
    type Output = bool;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<bool, WorkflowError> {
        context.signal("approve").await
    }
}

/// Counts in a `Cell`, which no two threads may share: storing it has to
/// compile all the same.
struct Tally(Cell<u32>);

#[async_trait::async_trait]
impl Actor for Tally {
    type Message = u32;
    type Reply = u32;

    async fn start(_: &str, storage: &Storage) -> Result<Self, StorageError> {
        Ok(Self(Cell::new(storage.get("count").await?.unwrap_or_default())))
    }

    async fn handle(&mut self, add: u32, context: &ActorContext) -> u32 {
        self.0.set(self.0.get() + add);
        context.storage().put("count", &self.0).await.unwrap();
        self.0.get()
    }

    async fn alarm(&mut self, context: &ActorContext) {
        self.handle(1, context).await;
    }
}

fn event(id: &str) -> EventEnvelope {
    EventEnvelope::new(id, "shop", "order.placed", json!({}))
}

fn events(db: &Db, notes: &Arc<Notes>) -> Result<EventRunner, DbError> {
    EventRunner::new(db.clone(), notes.clone(), 10, 3)
}

/// Goes on with `call` until so many writes wait for their turn.
async fn until_waiting<F: Future + Unpin>(db: &Db, call: &mut F, writes: usize) {
    while db.writers_waiting() != writes {
        assert!(waits(call).await, "it did not wait for the writer");
        tokio::task::yield_now().await;
    }
}

/// Whether `future` has to wait, asked once.
async fn waits<F: Future + Unpin>(future: &mut F) -> bool {
    tokio::select! {
        biased;
        _ = future => false,
        () = std::future::ready(()) => true,
    }
}

// L9-F40: each of them waited for the writer on the runtime's thread, and
// every other task of that thread with it.
#[tokio::test]
async fn what_waits_to_write_holds_up_no_other_task() {
    type Call<'a> = Pin<Box<dyn Future<Output = ()> + 'a>>;

    let db = Db::memory("writes-aside", 2).unwrap();
    let runner = events(&db, &Arc::default()).unwrap();
    let engine = LocalEngine::new(db.clone()).unwrap().register(Approve);
    let system = LocalActorSystem::<Tally>::new(db.clone(), Duration::MAX).unwrap();
    engine.start::<Approve>("due", &()).await.unwrap();
    let calls: [(&str, Call<'_>); 5] = [
        ("publish", Box::pin(async { assert!(runner.publish(&event("e")).await.unwrap()) })),
        ("start", Box::pin(async { engine.start::<Approve>("s", &()).await.unwrap() })),
        (
            "signal",
            Box::pin(async {
                assert_eq!(engine.signal("s", "approve", &true).await.unwrap(), Signalled::Taken);
            }),
        ),
        ("a run", Box::pin(engine_run(&engine))),
        ("an actor", Box::pin(async { assert_eq!(system.ask("a", 1).await, Ok(1)) })),
    ];
    for (name, mut call) in calls {
        let held = hold_the_writer(&db);
        // This test is on the same thread: it goes on, or it hangs here
        // until the wait for the writer gives up.
        while db.writers_waiting() == 0 {
            assert!(waits(&mut call).await, "{name}: it did not wait for the writer");
            tokio::task::yield_now().await;
        }
        drop(held);
        call.await;
    }
    assert_eq!(engine_status(&engine, "s"), Some(Status::Completed("true".into())));
}

async fn engine_run(engine: &LocalEngine) {
    use rustnative_durable::WorkflowEngine as _;
    engine.run_until_idle().await;
}

// L9-F40: an event or an execution stored by itself is lost when the process
// ends after the order's commit, or is there for an order that was not.
#[tokio::test]
async fn an_event_and_an_execution_are_stored_with_their_order_or_not_at_all() {
    let db = Db::memory("writes-outbox", 2).unwrap();
    let notes = Arc::new(Notes::default());
    let runner = Arc::new(events(&db, &notes).unwrap());
    let engine = LocalEngine::new(db.clone()).unwrap().register(Approve);
    let table = "CREATE TABLE orders (item TEXT NOT NULL)";
    db.write(move |connection| Ok(connection.execute_batch(table)?)).await.unwrap();
    let scope = RequestScope::default();
    for (item, in_stock) in [("coffee", false), ("tea", true)] {
        let (publisher, starter) = (Arc::clone(&runner), engine.clone());
        let placed = db.transaction(&scope, move |transaction| {
            transaction.execute("INSERT INTO orders (item) VALUES (?1)", [item])?;
            assert!(publisher.publish_in(transaction, &event(item))?);
            starter.start_in::<Approve>(transaction, item, &()).unwrap();
            if in_stock { Ok(()) } else { Err(DbError::Refused("sold out".into())) }
        });
        assert_eq!(placed.await.is_ok(), in_stock);
        runner.run_until_idle().await.unwrap();
        let handled = notes.0.lock().unwrap().iter().any(|(id, _)| id == item);
        assert_eq!(handled, in_stock, "{item}: the event");
        assert_eq!(engine_status(&engine, item).is_some(), in_stock, "{item}: the execution");
    }
}

// The order was rolled back, and its event and execution were stored alone.
#[tokio::test]
async fn an_event_and_an_execution_are_not_stored_once_their_transaction_is_over() {
    let db = Db::memory("writes-outbox-over", 2).unwrap();
    let runner = events(&db, &Arc::default()).unwrap();
    let engine = LocalEngine::new(db.clone()).unwrap().register(Approve);
    let scope = RequestScope::default();
    let placed = db.transaction(&scope, move |transaction| {
        transaction.execute_batch("ROLLBACK")?;
        assert!(runner.publish_in(transaction, &event("e")).is_err());
        assert!(engine.start_in::<Approve>(transaction, "e", &()).is_err());
        Ok(())
    });
    assert!(placed.await.is_err());
    assert_eq!((everything(&db, "_events").1, everything(&db, "_workflows").1), (0, 0));
}

/// Pays, does not wait for it, and ships.
struct Impatient(Db);

#[async_trait::async_trait]
impl Workflow for Impatient {
    const KIND: &'static str = "impatient";
    type Input = ();
    type Output = bool;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<bool, WorkflowError> {
        {
            let _held = hold_the_writer(&self.0);
            let mut pay = pin!(context.transactional_step("pay", |_| Ok(true)));
            assert!(waits(&mut pay).await, "it did not wait for the writer");
        }
        context.step("ship", |_| async { Ok(true) }).await
    }
}

// L9-F40: a step dropped as it waits to write was not run, and what comes
// behind it would be done, and recorded in its place.
#[tokio::test]
async fn nothing_goes_on_behind_a_step_dropped_as_it_waited_to_write() {
    let db = Db::memory("writes-impatient", 2).unwrap();
    let engine = LocalEngine::new(db.clone()).unwrap().register(Impatient(db.clone()));
    engine.start::<Impatient>("order", &()).await.unwrap();
    engine_run(&engine).await;
    assert_eq!(engine_status(&engine, "order"), Some(Status::Running));
    assert_eq!(everything(&db, "_workflow_steps").1, 0);
}

fn engine_status(engine: &LocalEngine, id: &str) -> Option<Status> {
    use rustnative_durable::WorkflowEngine as _;
    engine.status(id).unwrap()
}

static BUSY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(0);

// L9-F40: a write that has begun goes on without its caller. A read that did
// not wait for it answered the old value, and the next one the new.
#[tokio::test]
async fn a_put_whose_caller_went_is_done_before_the_next_read() {
    let path = std::env::temp_dir().join(format!("rn-durable-put-{}.db", std::process::id()));
    let path = path.to_str().unwrap();
    let clean = || {
        for end in ["", "-wal", "-shm"] {
            drop(std::fs::remove_file(format!("{path}{end}")));
        }
    };
    clean();
    {
        let db = Db::open(path, 1).unwrap();
        let backend = Arc::new(SqliteBackend::new(db.clone()).unwrap());
        let storage = Storage::new(backend, "a");
        // Its writes try again until another process lets go, and say so.
        let told = |_: i32| {
            BUSY.add_permits(1);
            std::thread::yield_now();
            true
        };
        db.write(move |connection| Ok(connection.busy_handler(Some(told))?)).await.unwrap();
        let elsewhere = rusqlite::Connection::open(path).unwrap();
        elsewhere.execute_batch("BEGIN IMMEDIATE").unwrap();
        {
            let mut put = pin!(storage.put("count", &1));
            tokio::select! {
                biased;
                done = &mut put => panic!("it was stored beside another writer: {done:?}"),
                begun = BUSY.acquire() => begun.unwrap().forget(),
            }
        }
        let mut read = Box::pin(storage.get::<u32>("count"));
        assert!(waits(&mut read).await, "it did not wait for the write before it");
        elsewhere.execute_batch("COMMIT").unwrap();
        assert_eq!(read.await, Ok(Some(1)));
    }
    clean();
}

// Review: a lock for each actor went to the next that waited for it, and to
// no other while that one was not polled.
#[tokio::test]
async fn a_put_that_is_kept_and_not_polled_holds_up_no_other_call() {
    let db = Db::memory("writes-kept", 2).unwrap();
    let storage = Storage::new(Arc::new(SqliteBackend::new(db.clone()).unwrap()), "a");
    let held = hold_the_writer(&db);
    let mut first = Box::pin(storage.put("first", &1));
    let mut kept = Box::pin(storage.put("kept", &2));
    assert!(waits(&mut first).await && waits(&mut kept).await);
    drop(held);
    first.await.unwrap();
    let read = tokio::time::timeout(Duration::from_secs(30), storage.get::<u32>("kept"));
    assert_eq!(read.await.expect("nobody lets it read"), Ok(Some(2)), "asked for before it");
    kept.await.unwrap();
}

// L9-F40: the lease was counted from after the wait to put an event aside,
// which it runs through, and the handler was begun on one that had run out.
#[tokio::test(start_paused = true)]
async fn the_wait_to_put_an_event_aside_comes_off_the_lease() {
    let db = Db::memory("writes-put-aside", 2).unwrap();
    let (notes, lease) = (Arc::new(Notes::default()), Duration::from_secs(60));
    let runner = events(&db, &notes).unwrap().lease(lease);
    for id in ["broken", "good"] {
        runner.publish(&event(id)).await.unwrap();
    }
    let broken = "UPDATE _events SET envelope = '{' WHERE id = 'broken'";
    db.write(move |connection| Ok(connection.execute(broken, [])?)).await.unwrap();
    let first = hold_the_writer(&db);
    let mut run = Box::pin(runner.run_batch());
    until_waiting(&db, &mut run, 1).await;
    let (second, holds) = line_up_for_the_writer(&db);
    while db.writers_waiting() < 2 {
        std::thread::yield_now();
    }
    drop(first);
    // The events are claimed, and the writer is another's again.
    holds.recv().unwrap();
    until_waiting(&db, &mut run, 1).await;
    tokio::time::advance(lease).await;
    drop(second);
    run.await.unwrap();
    assert!(notes.0.lock().unwrap().is_empty(), "handled on a lease that had run out");
    assert_eq!(runner.dead_letters().unwrap().len(), 1);
}

/// Has the writer held by another when it is done with a batch.
struct HandsOver(Db, Mutex<Option<Held>>);

#[async_trait::async_trait]
impl EventHandler for HandsOver {
    async fn handle(&self, _: &[EventEnvelope], _: &RequestScope) -> BatchResult {
        *self.1.lock().unwrap() = Some(hold_the_writer(&self.0));
        BatchResult::default()
    }
}

// L9-F40: each event of a handled batch waited for a turn of its own, and a
// lease that ran out between two had the rest handled again.
#[tokio::test]
async fn a_handled_batch_is_settled_in_one_turn() {
    let db = Db::memory("writes-one-turn", 2).unwrap();
    let handler = Arc::new(HandsOver(db.clone(), Mutex::default()));
    let runner = EventRunner::new(db.clone(), handler.clone(), 10, 3).unwrap();
    for id in ["a", "b", "c"] {
        runner.publish(&event(id)).await.unwrap();
    }
    let mut run = Box::pin(runner.run_batch());
    while handler.1.lock().unwrap().is_none() {
        assert!(waits(&mut run).await, "it handled nothing");
        tokio::task::yield_now().await;
    }
    until_waiting(&db, &mut run, 1).await;
    let (_behind, holds) = line_up_for_the_writer(&db);
    while db.writers_waiting() < 2 {
        std::thread::yield_now();
    }
    drop(handler.1.lock().unwrap().take());
    holds.recv().unwrap();
    let done = "SELECT COUNT(*) FROM _events WHERE status = 'done'";
    let done: u32 = db.get().unwrap().query_row(done, [], |row| row.get(0)).unwrap();
    assert_eq!(done, 3);
}

// L9-F40: its attempts were read before the wait for the writer, and what
// another runner used up meanwhile was left out.
#[tokio::test]
async fn an_event_has_the_attempts_its_row_has_when_it_is_claimed() {
    let db = Db::memory("writes-attempts", 2).unwrap();
    let notes = Arc::new(Notes::default());
    let runner = events(&db, &notes).unwrap();
    runner.publish(&event("e")).await.unwrap();
    let held = hold_the_writer(&db);
    let mut run = Box::pin(runner.run_batch());
    until_waiting(&db, &mut run, 1).await;
    held.write("UPDATE _events SET attempts = 2");
    drop(held);
    run.await.unwrap();
    assert_eq!(*notes.0.lock().unwrap(), [("e".to_owned(), 3)]);
}

/// Everything SQLite describes, and how many rows `table` has.
fn everything(db: &Db, table: &str) -> (Vec<Option<String>>, i64) {
    let connection = db.get().unwrap();
    let mut schema = connection.prepare("SELECT sql FROM sqlite_schema ORDER BY name").unwrap();
    let schema = schema.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    let count = format!("SELECT COUNT(*) FROM {table}");
    (schema, connection.query_row(&count, [], |row| row.get(0)).unwrap())
}

// Task 1.9: each group of tables says its format, and another one, or one
// from before the columns of today, is refused without a change.
#[test]
fn tables_in_another_format_are_refused_and_unchanged() {
    type Open = fn(Db) -> Result<(), DbError>;
    let journal: Open = |db| LocalEngine::new(db).map(drop);
    let queue: Open = |db| events(&db, &Arc::default()).map(drop);
    let actors: Open = |db| SqliteBackend::new(db).map(drop);
    let v2 = include_str!("fixtures/workflow-journal-v2.sql");
    let later = "UPDATE _formats SET format = format + 1;";
    for (name, open, table, sql, why) in [
        ("later-journal", journal, "_workflow_steps", format!("{v2}{later}"), "in format 3"),
        (
            "older-journal",
            journal,
            "_workflow_steps",
            include_str!("fixtures/workflow-journal-v1.sql").to_owned(),
            "from before formats were recorded",
        ),
        (
            "later-events",
            queue,
            "_events",
            format!("{}{later}", include_str!("fixtures/events-v1.sql")),
            "in format 2",
        ),
        (
            "older-events",
            queue,
            "_events",
            "CREATE TABLE _events (id TEXT PRIMARY KEY, envelope TEXT NOT NULL);
             INSERT INTO _events (id, envelope) VALUES ('e', '{}');"
                .to_owned(),
            "from before formats were recorded",
        ),
        (
            "later-actors",
            actors,
            "_actor_storage",
            format!("{}{later}", include_str!("fixtures/actors-v1.sql")),
            "in format 2",
        ),
        (
            "older-actors",
            actors,
            "_actor_alarms",
            "CREATE TABLE _actor_alarms (actor TEXT PRIMARY KEY, at INTEGER NOT NULL);
             INSERT INTO _actor_alarms (actor, at) VALUES ('a', 1000);"
                .to_owned(),
            "from before formats were recorded",
        ),
    ] {
        let db = Db::memory(name, 2).unwrap();
        db.blocking_writer().unwrap().execute_batch(&sql).unwrap();
        let before = everything(&db, table);
        let refused = open(db.clone()).unwrap_err().to_string();
        assert!(refused.contains(why), "{name}: {refused}");
        assert_eq!(everything(&db, table), before, "{name}");
    }
}

// Task 1.9: the tables as format 1 wrote them.
#[tokio::test]
async fn events_v1_are_still_handled() {
    let db = Db::memory("writes-events-v1", 2).unwrap();
    db.blocking_writer().unwrap().execute_batch(include_str!("fixtures/events-v1.sql")).unwrap();
    let notes = Arc::new(Notes::default());
    let runner = events(&db, &notes).unwrap().with_clock(Arc::new(AtomicU64::new(2000)));
    assert!(!runner.publish(&event("seen")).await.unwrap(), "a duplicate");
    runner.run_until_idle().await.unwrap();
    assert_eq!(*notes.0.lock().unwrap(), [("waits".to_owned(), 2)]);
    let dead = runner.dead_letters().unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!((dead[0].0.id.as_str(), dead[0].1.as_str()), ("lost", "refused"));
}

#[tokio::test]
async fn actors_v1_still_start_from_their_storage() {
    let db = Db::memory("writes-actors-v1", 2).unwrap();
    db.blocking_writer().unwrap().execute_batch(include_str!("fixtures/actors-v1.sql")).unwrap();
    let clock = Arc::new(AtomicU64::new(2000));
    let system = LocalActorSystem::<Tally>::new(db, Duration::from_secs(60)).unwrap();
    let system = system.with_clock(Arc::clone(&clock));
    assert_eq!(system.ask("a", 1).await, Ok(42));
    assert_eq!(system.fire_alarms().await.unwrap(), 0, "it waits after the one not handled");
    clock.store(3000, Ordering::SeqCst);
    assert_eq!(system.fire_alarms().await.unwrap(), 1);
    assert_eq!(system.ask("a", 0).await, Ok(43));
}
