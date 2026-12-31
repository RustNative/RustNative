//! One queue conformance suite (U30, L9.15, L9.20), run against every
//! durable queue: a poison item followed by a good one, and the good one
//! completes; a retry limit and a dead-letter place; a lease that expires
//! when a worker dies; a claim indexed past finished history; retention.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

#[path = "common/beside.rs"]
mod beside;
mod common;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use beside::{beside_a_reader, beside_a_write};
use common::steady;
use rustnative_durable::{BatchResult, EventEnvelope, EventHandler, EventRunner};
use rustnative_server::RequestScope;
use rustnative_server::db::Db;
use rustnative_server::jobs::{Job, JobContext, Jobs};
use serde_json::json;

/// What an item does when it runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    /// Succeeds.
    Good,
    /// Fails every time.
    Failing,
    /// Panics every time.
    Panics,
    /// Never finishes on its first run (its worker died); then succeeds.
    HangsOnce,
    /// Runs for longer than its lease, healthily, then succeeds.
    Slow,
}

/// A queue under test.
#[async_trait::async_trait]
trait Queue {
    /// Enqueues `item` as `id`.
    async fn push(&self, id: &str, item: Item);
    /// Stores a row under `id` that no longer decodes.
    fn push_undecodable(&self, id: &str);
    /// Runs until idle.
    async fn work(&self);
    /// Makes every waiting retry due.
    async fn expedite(&self);
    /// Whether `id` finished successfully, and what ran, in order.
    fn ran(&self) -> Vec<String>;
    /// Whether `id` is dead, with its error.
    fn dead(&self, id: &str) -> Option<String>;
    /// The claim query, for its plan.
    fn claim(&self) -> &'static str;
    /// Adds `count` finished rows.
    fn fill_history(&self, count: usize);
    /// How many rows the queue table holds.
    fn rows(&self) -> i64;
    /// The database.
    fn db(&self) -> &Db;
}

/// A wall clock that goes with tokio's paused one: `per_second` is the unit
/// it counts in. The queues' leases are read against the first, and renewed
/// by the second.
fn ticking(per_second: u64) -> Arc<AtomicU64> {
    const STEP: u64 = 10;
    let start = 1_000_000_000 * per_second;
    let clock = Arc::new(AtomicU64::new(start));
    let ticks = Arc::clone(&clock);
    tokio::spawn(async move {
        for step in 1..=u64::MAX {
            tokio::time::sleep(Duration::from_millis(STEP)).await;
            ticks.store(start + step * STEP * per_second / 1000, Ordering::SeqCst);
        }
    });
    clock
}

/// Three attempts each, then dead.
const ATTEMPTS: u32 = 3;

async fn drain(queue: &dyn Queue) {
    for _ in 0..=ATTEMPTS {
        queue.work().await;
        queue.expedite().await;
    }
}

async fn a_poison_item_does_not_stop_the_good_one_behind_it(queue: &dyn Queue) {
    queue.push("poison", Item::Panics).await;
    queue.push("good", Item::Good).await;
    drain(queue).await;
    assert!(queue.ran().contains(&"good".to_owned()), "{:?}", queue.ran());
    let why = queue.dead("poison").expect("the poison item is dead");
    assert!(why.contains("panicked"), "{why}");
}

async fn a_failing_item_is_dead_after_its_retry_limit(queue: &dyn Queue) {
    queue.push("failing", Item::Failing).await;
    drain(queue).await;
    drain(queue).await;
    let runs = queue.ran().iter().filter(|id| *id == "failing!").count();
    assert_eq!(runs, ATTEMPTS as usize, "tried exactly its limit");
    assert!(queue.dead("failing").is_some_and(|why| why.contains("refused")));
}

async fn an_undecodable_row_is_dead_lettered_and_the_rest_run(queue: &dyn Queue) {
    queue.push_undecodable("garbage");
    queue.push("good", Item::Good).await;
    drain(queue).await;
    assert!(queue.ran().contains(&"good".to_owned()));
    assert!(queue.dead("garbage").is_some(), "the undecodable row reached the dead letters");
}

async fn a_dead_workers_lease_expires(queue: &dyn Queue, lease: Duration) {
    steady(queue.db());
    queue.push("hangs", Item::HangsOnce).await;
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test only waits for the work to settle; whether it finished in time is checked after"
    )]
    let _ = tokio::time::timeout(Duration::from_millis(100), queue.work()).await;
    queue.work().await;
    assert!(!queue.ran().contains(&"hangs".to_owned()), "held by the dead worker's lease");
    tokio::time::sleep(lease + Duration::from_millis(1100)).await;
    queue.work().await;
    assert!(queue.ran().contains(&"hangs".to_owned()), "claimed again after the lease");
}

// I4 (U14 review): a live item that runs past its lease keeps it, renewed
// by its worker, so another worker polling meanwhile does not take it.
async fn a_live_item_past_its_lease_is_not_taken(queue: &dyn Queue, runs_for: Duration) {
    steady(queue.db());
    queue.push("slow", Item::Slow).await;
    let other_worker = async {
        for _ in 0..(runs_for.as_millis() + 500) / 50 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            queue.work().await;
        }
    };
    tokio::join!(queue.work(), other_worker);
    let runs = queue.ran().iter().filter(|id| *id == "slow").count();
    assert_eq!(runs, 1, "ran once, by the worker that holds it");
}

fn a_claim_does_not_scan_finished_history(queue: &dyn Queue) {
    queue.fill_history(10_000);
    let connection = queue.db().get().unwrap();
    let mut statement =
        connection.prepare(&format!("EXPLAIN QUERY PLAN {}", queue.claim())).unwrap();
    let parameters = std::iter::repeat_n(0, statement.parameter_count());
    let plan: Vec<String> = statement
        .query_map(rustnative_server::db::rusqlite::params_from_iter(parameters), |row| row.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let plan = plan.join("; ");
    assert!(plan.contains("USING INDEX") && !plan.contains("TEMP B-TREE"), "{plan}");
}

async fn finished_rows_are_deleted_after_retention(queue: &dyn Queue) {
    queue.push("good", Item::Good).await;
    drain(queue).await;
    assert!(queue.ran().contains(&"good".to_owned()));
    assert_eq!(queue.rows(), 0, "nothing finished is kept past a zero retention");
}

// --- The event queue ----------------------------------------------------------

#[derive(Default)]
struct Recorder {
    ran: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl EventHandler for Recorder {
    async fn handle(&self, batch: &[EventEnvelope], _: &RequestScope) -> BatchResult {
        let mut result = BatchResult::default();
        for event in batch {
            match event.data["item"].as_str() {
                Some("panics") => panic!("a poison event"),
                Some("failing") => {
                    self.ran.lock().unwrap().push(format!("{}!", event.id));
                    result.failed.push((event.id.clone(), "the service refused".into()));
                }
                Some("hangs") if event.attempt == 1 => std::future::pending::<()>().await,
                Some("slow") => {
                    tokio::time::sleep(EVENTS_SLOW).await;
                    self.ran.lock().unwrap().push(event.id.clone());
                }
                _ => self.ran.lock().unwrap().push(event.id.clone()),
            }
        }
        result
    }
}

struct Events {
    runner: EventRunner,
    recorder: Arc<Recorder>,
    db: Db,
}

fn events(name: &str, configure: impl FnOnce(EventRunner) -> EventRunner) -> Events {
    let db = Db::memory(name, 2).unwrap();
    let recorder = Arc::new(Recorder::default());
    let runner = configure(EventRunner::new(db.clone(), recorder.clone(), 10, ATTEMPTS).unwrap());
    Events { runner, recorder, db }
}

#[async_trait::async_trait]
impl Queue for Events {
    async fn push(&self, id: &str, item: Item) {
        let item = match item {
            Item::Good => "good",
            Item::Failing => "failing",
            Item::Panics => "panics",
            Item::HangsOnce => "hangs",
            Item::Slow => "slow",
        };
        let event = EventEnvelope::new(id, "test", "item", json!({ "item": item }));
        assert!(self.runner.publish(&event).await.unwrap());
    }
    fn push_undecodable(&self, id: &str) {
        self.db
            .blocking_writer()
            .unwrap()
            .execute("INSERT INTO _events (id, envelope) VALUES (?1, 'not an envelope')", [id])
            .unwrap();
    }
    async fn work(&self) {
        self.runner.run_until_idle().await.unwrap();
    }
    async fn expedite(&self) {
        self.runner.expedite().await.unwrap();
    }
    fn ran(&self) -> Vec<String> {
        self.recorder.ran.lock().unwrap().clone()
    }
    fn dead(&self, id: &str) -> Option<String> {
        self.runner
            .dead_letters()
            .unwrap()
            .into_iter()
            .find(|(event, _)| event.id == id)
            .map(|(_, why)| why)
    }
    fn claim(&self) -> &'static str {
        rustnative_durable::events::CLAIM
    }
    fn fill_history(&self, count: usize) {
        let connection = self.db.blocking_writer().unwrap();
        for index in 0..count {
            connection
                .execute(
                    "INSERT INTO _events (id, envelope, status) VALUES (?1, '{}', 'done')",
                    [format!("old-{index}")],
                )
                .unwrap();
        }
    }
    fn rows(&self) -> i64 {
        self.db
            .get()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM _events", [], |row| row.get(0))
            .unwrap()
    }
    fn db(&self) -> &Db {
        &self.db
    }
}

#[tokio::test]
async fn events_make_progress_past_a_poison_event() {
    a_poison_item_does_not_stop_the_good_one_behind_it(&events("q-events-poison", |r| r)).await;
}

#[tokio::test]
async fn events_have_a_retry_limit_and_dead_letters() {
    a_failing_item_is_dead_after_its_retry_limit(&events("q-events-limit", |r| r)).await;
}

#[tokio::test]
async fn events_dead_letter_an_undecodable_row() {
    an_undecodable_row_is_dead_lettered_and_the_rest_run(&events("q-events-garbage", |r| r)).await;
}

// U46, after U36 N2: the error quoted the envelope.
#[test]
fn a_dead_letter_that_does_not_decode_is_not_quoted() {
    let queue = events("events-odd-letter", |runner| runner);
    queue
        .db
        .blocking_writer()
        .unwrap()
        .execute(
            "INSERT INTO _dead_letters (id, envelope, error) VALUES ('a', '\"typed\"', '')",
            [],
        )
        .unwrap();
    let error = queue.runner.dead_letters().unwrap_err().to_string();
    assert!(error.contains("Data error at line 1") && !error.contains("typed"), "{error}");
}

#[tokio::test(start_paused = true)]
async fn events_lease_expires_when_the_runner_dies() {
    let lease = Duration::from_secs(1);
    let queue = events("q-events-lease", |r| r.lease(lease).with_clock(ticking(1000)));
    a_dead_workers_lease_expires(&queue, lease).await;
}

#[test]
fn events_claim_is_indexed_past_finished_history() {
    a_claim_does_not_scan_finished_history(&events("q-events-index", |r| r));
}

#[tokio::test]
async fn events_finished_rows_are_deleted_after_retention() {
    finished_rows_are_deleted_after_retention(&events("q-events-retention", |r| {
        r.retain(Duration::ZERO)
    }))
    .await;
}

// --- The job queue ------------------------------------------------------------

/// What every test's jobs ran: the queue's name and the job's id.
static RAN: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

#[derive(serde::Serialize, serde::Deserialize)]
struct Work {
    queue: String,
    id: String,
    item: String,
}

#[async_trait::async_trait]
impl Job for Work {
    const KIND: &'static str = "work";
    const MAX_ATTEMPTS: u32 = ATTEMPTS;

    async fn run(&self, context: &JobContext) -> Result<(), rustnative_core::AppError> {
        let ran = |id: String| RAN.lock().unwrap().push((self.queue.clone(), id));
        match self.item.as_str() {
            "panics" => panic!("a poison job"),
            "failing" => {
                ran(format!("{}!", self.id));
                Err("the service refused".into())
            }
            "hangs" if context.attempt == 1 => std::future::pending().await,
            "slow" => {
                tokio::time::sleep(JOBS_SLOW).await;
                ran(self.id.clone());
                Ok(())
            }
            _ => {
                ran(self.id.clone());
                Ok(())
            }
        }
    }
}

struct JobQueue {
    jobs: Jobs,
    name: String,
    db: Db,
}

fn jobs(name: &str, configure: impl FnOnce(Jobs) -> Jobs) -> JobQueue {
    let db = Db::memory(name, 2).unwrap();
    let jobs = configure(Jobs::new(db.clone()).unwrap().register::<Work>());
    JobQueue { jobs, name: name.to_owned(), db }
}

#[async_trait::async_trait]
impl Queue for JobQueue {
    async fn push(&self, id: &str, item: Item) {
        let item = match item {
            Item::Good => "good",
            Item::Failing => "failing",
            Item::Panics => "panics",
            Item::HangsOnce => "hangs",
            Item::Slow => "slow",
        };
        let work = Work { queue: self.name.clone(), id: id.to_owned(), item: item.to_owned() };
        assert!(self.jobs.enqueue(&work, Some(id)).await.unwrap());
    }
    fn push_undecodable(&self, id: &str) {
        self.db
            .blocking_writer()
            .unwrap()
            .execute(
                "INSERT INTO _jobs (kind, payload, idempotency_key, max_attempts, run_at)
                 VALUES ('work', 'not a job', ?1, 3, 0)",
                [id],
            )
            .unwrap();
    }
    async fn work(&self) {
        self.jobs.work_until_idle().await.unwrap();
    }
    async fn expedite(&self) {
        self.db
            .blocking_writer()
            .unwrap()
            .execute("UPDATE _jobs SET run_at = 0 WHERE status = 'queued'", [])
            .unwrap();
    }
    fn ran(&self) -> Vec<String> {
        RAN.lock()
            .unwrap()
            .iter()
            .filter(|(queue, _)| *queue == self.name)
            .map(|(_, id)| id.clone())
            .collect()
    }
    fn dead(&self, id: &str) -> Option<String> {
        self.db
            .get()
            .unwrap()
            .query_row(
                "SELECT last_error FROM _jobs WHERE idempotency_key = ?1 AND status = 'dead'",
                [id],
                |row| row.get(0),
            )
            .ok()
    }
    fn claim(&self) -> &'static str {
        rustnative_server::jobs::CLAIM
    }
    fn fill_history(&self, count: usize) {
        let connection = self.db.blocking_writer().unwrap();
        for _ in 0..count {
            connection
                .execute(
                    "INSERT INTO _jobs (kind, payload, max_attempts, run_at, status)
                     VALUES ('work', '{}', 3, 0, 'done')",
                    [],
                )
                .unwrap();
        }
    }
    fn rows(&self) -> i64 {
        self.db
            .get()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM _jobs", [], |row| row.get(0))
            .unwrap()
    }
    fn db(&self) -> &Db {
        &self.db
    }
}

#[tokio::test]
async fn jobs_make_progress_past_a_poison_job() {
    a_poison_item_does_not_stop_the_good_one_behind_it(&jobs("q-jobs-poison", |j| j)).await;
}

#[tokio::test]
async fn jobs_have_a_retry_limit_and_dead_letters() {
    a_failing_item_is_dead_after_its_retry_limit(&jobs("q-jobs-limit", |j| j)).await;
}

#[tokio::test]
async fn jobs_dead_letter_an_undecodable_row() {
    an_undecodable_row_is_dead_lettered_and_the_rest_run(&jobs("q-jobs-garbage", |j| j)).await;
}

#[tokio::test(start_paused = true)]
async fn jobs_lease_expires_when_the_worker_dies() {
    let lease = Duration::from_secs(6);
    let queue = jobs("q-jobs-lease", |j| j.lease(lease).with_clock(ticking(1)));
    a_dead_workers_lease_expires(&queue, lease).await;
}

#[test]
fn jobs_claim_is_indexed_past_finished_history() {
    a_claim_does_not_scan_finished_history(&jobs("q-jobs-index", |j| j));
}

#[tokio::test]
async fn jobs_finished_rows_are_deleted_after_retention() {
    finished_rows_are_deleted_after_retention(&jobs("q-jobs-retention", |j| {
        j.retain(Duration::ZERO)
    }))
    .await;
}

/// How long a slow item runs: longer than the queue's lease in its test.
const EVENTS_SLOW: Duration = Duration::from_millis(3000);
const JOBS_SLOW: Duration = Duration::from_millis(9000);

#[tokio::test(start_paused = true)]
async fn events_keep_a_live_events_lease() {
    let queue =
        events("q-events-renewal", |r| r.lease(Duration::from_secs(1)).with_clock(ticking(1000)));
    a_live_item_past_its_lease_is_not_taken(&queue, EVENTS_SLOW).await;
}

#[tokio::test(start_paused = true)]
async fn jobs_keep_a_live_jobs_lease() {
    let queue = jobs("q-jobs-renewal", |j| j.lease(Duration::from_secs(6)).with_clock(ticking(1)));
    a_live_item_past_its_lease_is_not_taken(&queue, JOBS_SLOW).await;
}

/// Records what it handled; event `first` starts, then waits forever.
#[derive(Default)]
struct Stalls {
    handled: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl EventHandler for Stalls {
    async fn handle(&self, batch: &[EventEnvelope], _: &RequestScope) -> BatchResult {
        for event in batch {
            self.handled.lock().unwrap().push(event.id.clone());
            if event.id == "first" {
                std::future::pending::<()>().await;
            }
        }
        BatchResult::default()
    }
}

// U14 review round 4: when a run's lease is lost while one batch is being
// handled, the run stops: no later batch is handled on the lapsed lease.
#[tokio::test(start_paused = true)]
async fn a_lost_lease_ends_the_run_before_the_next_batch() {
    let handler = Arc::new(Stalls::default());
    let db = Db::memory("q-events-lost", 2).unwrap();
    let runner =
        EventRunner::new(db.clone(), handler.clone(), 10, 5).unwrap().lease(Duration::from_secs(1));
    for id in ["first", "second"] {
        runner.publish(&EventEnvelope::new(id, "test", "item", json!({}))).await.unwrap();
    }
    // `first` failed before, so it runs in a batch of its own, ahead of
    // the batch that holds `second`.
    db.blocking_writer()
        .unwrap()
        .execute("UPDATE _events SET attempts = 1 WHERE id = 'first'", [])
        .unwrap();
    let running = tokio::spawn(async move { runner.run_batch().await });
    while handler.handled.lock().unwrap().is_empty() {
        assert!(!running.is_finished(), "the run ended before it handled one");
        tokio::task::yield_now().await;
    }
    // The whole lease passes at once, as for a process that was suspended:
    // no renewal came in time.
    tokio::time::advance(Duration::from_secs(1)).await;
    running.await.unwrap().unwrap();
    assert_eq!(*handler.handled.lock().unwrap(), ["first"], "no batch after the lost lease");
}

/// Notes until when the event it handles is leased.
struct Leased(Db, AtomicU64);

#[async_trait::async_trait]
impl EventHandler for Leased {
    async fn handle(&self, _: &[EventEnvelope], _: &RequestScope) -> BatchResult {
        let until = "SELECT next_at FROM _events";
        let until: i64 = self.0.get().unwrap().query_row(until, [], |row| row.get(0)).unwrap();
        self.1.store(u64::try_from(until).unwrap(), Ordering::SeqCst);
        BatchResult::default()
    }
}

// U51 D2: the clock was read before the wait for the writer, so a long wait
// left a lease that another runner could take over at once.
#[tokio::test]
async fn the_wait_for_the_writer_does_not_come_off_an_events_lease() {
    let db = Db::memory("q-events-late-claim", 4).unwrap();
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let handler = Arc::new(Leased(db.clone(), AtomicU64::new(0)));
    let runner = EventRunner::new(db.clone(), handler.clone(), 10, 5)
        .unwrap()
        .with_clock(Arc::clone(&clock));
    runner.publish(&EventEnvelope::new("late", "test", "item", json!({}))).await.unwrap();
    let held = db.blocking_writer().unwrap();
    let running = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(runner.run_batch()).unwrap()
    });
    while db.writers_waiting() == 0 {
        assert!(!running.is_finished(), "it ended without waiting for the writer");
        std::thread::yield_now();
    }
    clock.fetch_add(50_000, Ordering::SeqCst);
    drop(held);
    assert_eq!(running.join().unwrap(), 1);
    assert_eq!(handler.1.load(Ordering::SeqCst), 1_110_000, "a minute from the claim");
}

/// Handles every event but `killer`, at which the test stops its runner.
#[derive(Default)]
struct Killed {
    handled: Mutex<Vec<String>>,
    dying: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl EventHandler for Killed {
    async fn handle(&self, batch: &[EventEnvelope], _: &RequestScope) -> BatchResult {
        if batch.iter().any(|event| event.id == "killer") {
            self.dying.notify_one();
            std::future::pending::<()>().await;
        }
        let ids = batch.iter().map(|event| format!("{}#{}", event.id, event.attempt));
        self.handled.lock().unwrap().extend(ids);
        BatchResult::default()
    }
}

// L9-F31: a handler that takes the process along cost the events claimed
// behind it an attempt each time, until they were dead letters, "its handler
// stopped", and none had been handled.
#[tokio::test]
async fn events_behind_one_that_kills_its_runner_keep_their_attempts() {
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let handler = Arc::new(Killed::default());
    let runner =
        EventRunner::new(Db::memory("q-events-killer", 2).unwrap(), handler.clone(), 10, 3)
            .unwrap()
            .with_clock(Arc::clone(&clock));
    let mut deaths = 0;
    for id in ["killer", "a", "b"] {
        runner.publish(&EventEnvelope::new(id, "test", "item", json!({}))).await.unwrap();
    }
    loop {
        tokio::select! {
            ran = runner.run_until_idle() => break ran.unwrap(),
            // The process is gone, with everything it held.
            () = handler.dying.notified() => deaths += 1,
        }
        assert!(deaths < 10, "its attempts are counted");
        clock.fetch_add(3_600_000, Ordering::SeqCst);
    }
    assert_eq!(deaths, 3, "the killer's own attempts");
    let dead = runner.dead_letters().unwrap();
    let dead: Vec<_> = dead.iter().map(|(event, why)| (event.id.as_str(), why.as_str())).collect();
    assert_eq!(dead, [("killer", "its handler stopped without an outcome")]);
    // Their first was in the killer's batch.
    assert_eq!(*handler.handled.lock().unwrap(), ["a#2", "b#2"]);
}

/// Counts what it handles, says so, and ends when the test lets it.
#[derive(Default)]
struct Halts {
    handled: AtomicU64,
    began: tokio::sync::Notify,
    end: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl EventHandler for Halts {
    async fn handle(&self, _: &[EventEnvelope], _: &RequestScope) -> BatchResult {
        self.handled.fetch_add(1, Ordering::SeqCst);
        self.began.notify_one();
        self.end.notified().await;
        BatchResult::default()
    }
}

// A lock in memory ended the run, and a batch whose end was not stored was
// handled again.
#[tokio::test]
async fn events_are_handled_once_though_a_table_is_locked_in_memory() {
    for locked in ["looked for", "claimed", "ended"] {
        let db = Db::memory(&format!("events-locked-{}", locked.len()), 4).unwrap();
        let halts = Arc::new(Halts::default());
        let runner = Arc::new(EventRunner::new(db.clone(), halts.clone(), 10, 3).unwrap());
        runner.publish(&EventEnvelope::new("e", "shop", "placed", json!({}))).await.unwrap();
        let this = Arc::clone(&runner);
        let runs = tokio::spawn(async move { this.run_until_idle().await });
        if locked == "ended" {
            halts.began.notified().await;
        }
        halts.end.notify_one();
        let ran = if locked == "looked for" {
            beside_a_write(&db, "UPDATE _events SET attempts = attempts", runs).await
        } else {
            beside_a_reader(&db, "_events", runs).await
        };
        ran.unwrap().unwrap();
        assert_eq!(halts.handled.load(Ordering::SeqCst), 1, "{locked}");
        let row = "SELECT status, attempts FROM _events";
        let row = db.get().unwrap().query_row(row, [], |row| Ok((row.get(0)?, row.get(1)?)));
        assert_eq!(row.unwrap(), ("done".to_owned(), 1), "{locked}");
    }
}
