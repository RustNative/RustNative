//! Event handlers: the entry point for work that arrives as events rather
//! than requests, one invocation per batch.
//!
//! - A standard [`EventEnvelope`] (id, source, kind, time, data, attempt),
//!   close to `CloudEvents`.
//! - Batches: a handler takes several events and reports which ones failed
//!   ([`BatchResult`]). The rest are done. A failed event is retried with
//!   backoff. After its last attempt it goes to the dead-letter table with
//!   its error.
//! - Deduplication: an event id is one event, however often it is published
//!   within the retention window (seven days by default). A handler may still
//!   be given it again after it began, by a runner that took over from one that
//!   died, lost its lease or stood still, so what it does has to bear a repeat:
//!   the id is the key to pass on.
//! - Poison: an attempt is counted when an event is handed to its handler,
//!   before that runs, so a panicking handler or a runner that dies still
//!   uses up attempts, but only those of the events it was given: the ones
//!   claimed behind them keep theirs. An event that was given out before runs
//!   in a batch of its own, and a row that no longer decodes is dead-lettered
//!   at once, so the events behind them still run.
//! - With the application's own rows: [`EventRunner::publish_in`] accepts an
//!   event in a transaction the application began on the same database.
//! - Each invocation runs in a task scope bounded by the invocation, like a
//!   request's. Work it spawns is cancelled when the invocation ends.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use crate::clock::{WallClock, ms_i64 as ms};
use crate::supervise::unwound;
use rusqlite::OptionalExtension as _;
use rustnative_core::panic::catch_async;
use rustnative_server::RequestScope;
use rustnative_server::db::{
    Db, DbError, OwnTables, again_while_locked, still_open, transaction_while_locked,
};
use rustnative_server::jobs::heartbeat_until;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;

/// An event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    /// Its unique id (the deduplication key).
    pub id: String,
    /// Who produced it.
    pub source: String,
    /// What happened (`order.placed`).
    pub kind: String,
    /// When, in milliseconds since the epoch.
    pub time: u64,
    /// The payload.
    pub data: Value,
    /// Which delivery attempt this is (1 for the first).
    #[serde(default)]
    pub attempt: u32,
}

impl EventEnvelope {
    /// An event of `kind` from `source`, now.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        source: impl Into<String>,
        kind: impl Into<String>,
        data: Value,
    ) -> Self {
        let time = WallClock::SYSTEM.now();
        Self { id: id.into(), source: source.into(), kind: kind.into(), time, data, attempt: 0 }
    }
}

/// Which events of a batch failed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BatchResult {
    /// The ids of the events that failed, with why.
    pub failed: Vec<(String, String)>,
}

/// Handles batches of events.
#[async_trait::async_trait]
pub trait EventHandler: Send + Sync + 'static {
    /// Handles `batch`. Events not listed as failed are done. `scope` ends
    /// with the invocation.
    async fn handle(&self, batch: &[EventEnvelope], scope: &RequestScope) -> BatchResult;
}

/// The event queue and its runner. Several runners may share one
/// database: each event is claimed by one at a time, under a lease that
/// is renewed while its handler runs and expires if its runner dies.
#[derive(Clone)]
pub struct EventRunner {
    db: Db,
    handler: Arc<dyn EventHandler>,
    batch: usize,
    attempts: u32,
    base_delay: Duration,
    lease: Duration,
    retain: Duration,
    clock: WallClock,
}

/// The claim query: the due events, the longest due first. A claimed
/// event's `next_at` is its lease's expiry, so one held by a runner is not
/// due, and one whose runner died becomes due again. The query's index,
/// `_events_due`, holds only ready events, so finished history does not
/// slow a claim.
#[doc(hidden)]
pub const CLAIM: &str = "SELECT id, envelope FROM _events
    WHERE status = 'ready' AND next_at <= ?1 ORDER BY next_at LIMIT ?2";

/// The queue's tables.
const TABLES: OwnTables = OwnTables {
    name: "events",
    format: 1,
    create: "CREATE TABLE IF NOT EXISTS _events (
            id TEXT PRIMARY KEY, envelope TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
            status TEXT NOT NULL DEFAULT 'ready', next_at INTEGER NOT NULL DEFAULT 0, last_error TEXT,
            lease TEXT, finished_at INTEGER
        );
        CREATE TABLE IF NOT EXISTS _dead_letters (id TEXT PRIMARY KEY, envelope TEXT NOT NULL, error TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS _events_due ON _events (next_at) WHERE status = 'ready';
        CREATE INDEX IF NOT EXISTS _events_finished ON _events (finished_at)
            WHERE status IN ('done', 'dead');",
    deleted: Some("every waiting event and dead letter is lost, and an event that was handled is handled again if it is sent again"),
};

/// Stores an event; `false` when its id was seen before.
fn insert(connection: &rusqlite::Connection, id: &str, envelope: &str) -> rusqlite::Result<bool> {
    let added = connection
        .execute("INSERT OR IGNORE INTO _events (id, envelope) VALUES (?1, ?2)", [id, envelope])?;
    Ok(added == 1)
}

fn encoded(event: &EventEnvelope) -> Result<String, DbError> {
    serde_json::to_string(event).map_err(|error| DbError::Task(error.to_string()))
}

/// A claimed row: its id, its envelope (decoded, or the text that did not
/// decode), and the number its next attempt has.
type Claimed = (String, Result<EventEnvelope, String>, u32);

/// What became of a claimed event.
enum Outcome {
    Done,
    /// It failed, with why, and is handled again after a wait.
    Again(String),
    /// It is a dead letter, with why.
    Dead(String),
}

impl EventRunner {
    /// A runner for `handler`, taking batches of `batch` and trying each
    /// event `attempts` times. Call it once, at the start: it waits for its
    /// turn to write on the calling thread.
    ///
    /// # Errors
    ///
    /// The tables cannot be created, or are in another format
    /// ([`DbError::Refused`]; nothing was changed).
    pub fn new(
        db: Db,
        handler: Arc<dyn EventHandler>,
        batch: usize,
        attempts: u32,
    ) -> Result<Self, DbError> {
        {
            let mut connection = db.blocking_writer()?;
            let transaction =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            TABLES.open(&transaction)?;
            transaction.commit()?;
        }
        Ok(Self {
            db,
            handler,
            batch: batch.max(1),
            attempts: attempts.max(1),
            base_delay: Duration::from_secs(1),
            lease: Duration::from_secs(60),
            retain: Duration::from_hours(168),
            clock: WallClock::SYSTEM,
        })
    }

    /// Uses `clock` (milliseconds since the epoch) instead of the system's,
    /// for tests of backoff, leases and retention.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<AtomicU64>) -> Self {
        self.clock = WallClock::given(clock);
        self
    }

    /// Retries after `delay`, doubling with each attempt (default one second).
    #[must_use]
    pub const fn backoff(mut self, delay: Duration) -> Self {
        self.base_delay = delay;
        self
    }

    /// How long a claimed event is held for its runner (default a minute,
    /// renewed every quarter of it while the handler runs; at least a
    /// second, so a renewal that waits out a busy database still ends in
    /// time). An event whose runner died is claimed again once its lease
    /// expires.
    #[must_use]
    pub fn lease(mut self, lease: Duration) -> Self {
        self.lease = lease.max(Duration::from_secs(1));
        self
    }

    /// Keeps a finished event's row for `retain` (default seven days), then
    /// deletes it. An id is deduplicated while its row is kept. Dead
    /// letters are kept until a person removes them.
    #[must_use]
    pub const fn retain(mut self, retain: Duration) -> Self {
        self.retain = retain;
        self
    }

    /// Accepts an event. An id seen before (within the retention window)
    /// is ignored. Returns whether the event was new. It waits its turn
    /// among the database's writers, as [`Db::write`] does: a caller dropped
    /// before that has published nothing.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub async fn publish(&self, event: &EventEnvelope) -> Result<bool, DbError> {
        let (id, envelope) = (event.id.clone(), encoded(event)?);
        self.db.write(move |connection| Ok(insert(connection, &id, &envelope)?)).await
    }

    /// [`Self::publish`] in the caller's own `transaction`, on this queue's
    /// database: the event is accepted with what else the transaction
    /// writes, or not at all, and no runner sees it before the commit.
    ///
    /// # Errors
    ///
    /// SQLite refused, or `transaction` is over already: SQLite rolled it back
    /// at an error that was not passed on.
    pub fn publish_in(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        event: &EventEnvelope,
    ) -> Result<bool, DbError> {
        still_open(transaction)?;
        Ok(insert(transaction, &event.id, &encoded(event)?)?)
    }

    /// Claims up to a batch of due events under `lease`. Also answers when
    /// that runs out.
    async fn claim(&self, lease: &str) -> Result<(Vec<Claimed>, Instant), DbError> {
        let due = self.due().await?;
        // Nothing is due: it does not wait among the writers.
        if due.is_empty() {
            return Ok((Vec::new(), Instant::now()));
        }
        let (lease, whole, clock) = (lease.to_owned(), self.lease, self.clock.clone());
        let claim = move |connection: &mut rusqlite::Connection| {
            transaction_while_locked(connection, |transaction| {
                // Read once it may write (U51 D2): the wait for that, behind this
                // process's writers and other ones', would come off the lease.
                let (now, held_until) = (clock.now_i64(), Instant::now() + whole);
                let mut claimed = Vec::new();
                for (id, envelope) in &due {
                    // Its attempts as they are now: another runner may have
                    // had it while this one waited.
                    let attempts: Option<u32> = transaction
                        .query_row(
                            "UPDATE _events SET next_at = ?3, lease = ?4
                 WHERE id = ?1 AND status = 'ready' AND next_at <= ?2 RETURNING attempts",
                            rusqlite::params![id, now, now.saturating_add(ms(whole)), lease],
                            |row| row.get(0),
                        )
                        .optional()?;
                    let Some(attempts) = attempts else { continue };
                    let decoded = serde_json::from_str::<EventEnvelope>(envelope)
                        .map(|mut event| {
                            event.attempt = attempts + 1;
                            event
                        })
                        .map_err(|_| envelope.clone());
                    claimed.push((id.clone(), decoded, attempts + 1));
                }
                Ok((claimed, held_until))
            })
        };
        self.db.write(claim).await
    }

    /// The next batch of due events: ids and envelopes.
    async fn due(&self) -> Result<Vec<(String, String)>, DbError> {
        let (now, batch) = (self.clock.now_i64(), i64::try_from(self.batch).unwrap_or(i64::MAX));
        let look = move |connection: &mut rusqlite::Connection| {
            again_while_locked(|| {
                let mut due = connection.prepare(CLAIM)?;
                let due = due.query_map([now, batch], |row| Ok((row.get(0)?, row.get(1)?)))?;
                Ok(due.collect::<rusqlite::Result<_>>()?)
            })
        };
        self.db.run(look).await
    }

    /// Runs one batch of ready events. Returns how many it took.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub async fn run_batch(&self) -> Result<usize, DbError> {
        let lease = rustnative_server::random_token(16);
        // One lease for the whole run: each batch carries on the expiry the
        // last one left, and a lost lease ends the run, so no batch is
        // handled after another runner may have reclaimed the events.
        let (claimed, mut held_until) = self.claim(&lease).await?;
        let taken = claimed.len();
        let mut lost = Vec::new();
        let mut fresh = Vec::new();
        let mut batches = Vec::new();
        for (id, decoded, attempt) in claimed {
            match decoded {
                Err(text) => {
                    let event = EventEnvelope {
                        id,
                        source: "rustnative-durable".into(),
                        kind: "undecodable".into(),
                        time: 0,
                        data: Value::String(text),
                        attempt,
                    };
                    lost.push((event, Outcome::Dead("the stored envelope does not decode".into())));
                }
                // Each earlier attempt ended without an outcome: its
                // handler or runner died.
                Ok(event) if attempt > self.attempts => {
                    lost.push((
                        event,
                        Outcome::Dead("its handler stopped without an outcome".into()),
                    ));
                }
                Ok(event) if attempt > 1 => batches.push(vec![event]),
                Ok(event) => fresh.push(event),
            }
        }
        if !fresh.is_empty() {
            batches.push(fresh);
        }
        self.settle(lost, &lease).await?;
        // Every event claimed here stays leased while any batch runs, not
        // only the batch being handled.
        let held: Vec<String> = batches.iter().flatten().map(|event| event.id.clone()).collect();
        for batch in batches {
            if !self.count_attempt(&batch, &lease, held_until).await? {
                rustnative_core::log::error(
                    "rustnative-durable: events: the run's lease ran out, or another runner holds its events; stopped",
                );
                break;
            }
            match self.handle(&batch, &held, &lease, held_until).await? {
                Some(until) => held_until = until,
                None => break,
            }
        }
        Ok(taken)
    }

    /// Counts an attempt for each event of `batch`, which is about to be
    /// handled: here and not at the claim, since a handler that takes the
    /// process along would cost every event claimed behind it an attempt
    /// (`L9-F31`). `false`, counting none, when `lease` no longer holds one,
    /// or has run out as `heartbeat_until` sees it, which then begins no
    /// handler.
    async fn count_attempt(
        &self,
        batch: &[EventEnvelope],
        lease: &str,
        held_until: Instant,
    ) -> Result<bool, DbError> {
        let ids: Vec<String> = batch.iter().map(|event| event.id.clone()).collect();
        let (lease, latest) = (lease.to_owned(), held_until - self.lease / 8);
        // Not `transaction_while_locked`, which commits every answer: `false`
        // counts none.
        self.db
            .write(move |connection| {
                again_while_locked(|| {
                    let transaction = connection
                        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    // Asked once it may write: the wait for that comes off the lease.
                    if Instant::now() >= latest {
                        return Ok(false);
                    }
                    for id in &ids {
                        let counted = transaction.execute(
                            "UPDATE _events SET attempts = attempts + 1
                 WHERE id = ?1 AND lease = ?2 AND status = 'ready'",
                            [id, &lease],
                        )?;
                        if counted == 0 {
                            return Ok(false);
                        }
                    }
                    transaction.commit()?;
                    Ok(true)
                })
            })
            .await
    }

    async fn handle(
        &self,
        batch: &[EventEnvelope],
        held: &[String],
        lease: &str,
        held_until: Instant,
    ) -> Result<Option<Instant>, DbError> {
        let scope = RequestScope::default();
        // On the reserved connection: the handler may hold the whole pool.
        // Every event claimed in this run is renewed; the answer counts
        // those still held, which include this batch's.
        let (db, token, length, ids) =
            (self.db.clone(), lease.to_owned(), ms(self.lease), held.to_vec());
        let clock = self.clock.clone();
        let renew = move || {
            db.reserved(|connection| {
                let until = clock.now_i64().saturating_add(length);
                let mut renewed: usize = 0;
                for id in &ids {
                    renewed += connection.execute(
                        "UPDATE _events SET next_at = ?3 WHERE id = ?1 AND lease = ?2 AND status = 'ready'",
                        rusqlite::params![id, token, until],
                    )?;
                }
                Ok::<_, rusqlite::Error>(renewed)
            })
            .map_err(DbError::from)
        };
        let handled = catch_async(self.handler.handle(batch, &scope));
        let result = heartbeat_until(handled, self.lease, held_until, renew).await;
        scope.cancel();
        // The lease could not be renewed in time: the handler was stopped,
        // and the events are another runner's to settle.
        let Ok((result, held_until)) = result else {
            rustnative_core::log::error(
                "rustnative-durable: events: the run's lease ran out; stopped its handler",
            );
            return Ok(None);
        };
        let failed = match result {
            Ok(result) => result.failed,
            Err(payload) => batch
                .iter()
                .map(|event| (event.id.clone(), unwound(&*payload, "the handler panicked")))
                .collect(),
        };
        let outcome = |event: &EventEnvelope| match failed.iter().find(|(id, _)| id == &event.id) {
            None => Outcome::Done,
            Some((_, error)) if event.attempt >= self.attempts => Outcome::Dead(error.clone()),
            Some((_, error)) => Outcome::Again(error.clone()),
        };
        self.settle(batch.iter().map(|event| (event.clone(), outcome(event))).collect(), lease)
            .await?;
        Ok(Some(held_until))
    }

    /// Stores what became of `events`, those that `lease` still holds: all in
    /// one transaction, so that they wait for their turn once, and no part
    /// of a batch is handled again because the rest took the lease's time.
    async fn settle(
        &self,
        events: Vec<(EventEnvelope, Outcome)>,
        lease: &str,
    ) -> Result<(), DbError> {
        if events.is_empty() {
            return Ok(());
        }
        let (lease, clock, base) = (lease.to_owned(), self.clock.clone(), self.base_delay);
        // What is not stored here is handled again, though it was done.
        let store = move |connection: &mut rusqlite::Connection| {
            transaction_while_locked(connection, |transaction| {
                let now = clock.now_i64();
                for (event, outcome) in &events {
                    let id = &event.id;
                    match outcome {
                        Outcome::Done => {
                            transaction.execute(
                                "UPDATE _events SET status = 'done', lease = NULL, finished_at = ?3
                         WHERE id = ?1 AND lease = ?2",
                                rusqlite::params![id, lease, now],
                            )?;
                        }
                        Outcome::Again(error) => {
                            let factor = 2u32.saturating_pow(event.attempt.saturating_sub(1));
                            let next = now.saturating_add(ms(base.saturating_mul(factor)));
                            transaction.execute(
                                "UPDATE _events SET lease = NULL, last_error = ?3, next_at = ?4
                         WHERE id = ?1 AND lease = ?2",
                                rusqlite::params![id, lease, error, next],
                            )?;
                        }
                        Outcome::Dead(error) => {
                            let moved = transaction.execute(
                                "UPDATE _events SET status = 'dead', lease = NULL, last_error = ?3, finished_at = ?4
                         WHERE id = ?1 AND lease = ?2",
                                rusqlite::params![id, lease, error, now],
                            )?;
                            if moved == 1 {
                                transaction.execute(
                                    "INSERT OR REPLACE INTO _dead_letters (id, envelope, error) VALUES (?1, ?2, ?3)",
                                    [id, &encoded(event)?, error],
                                )?;
                            }
                        }
                    }
                }
                Ok(())
            })
        };
        self.db.write(store).await
    }

    /// Runs batches until none is ready, then deletes the finished rows
    /// past the retention window.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub async fn run_until_idle(&self) -> Result<(), DbError> {
        while self.run_batch().await? > 0 {}
        let before = self.clock.now_i64().saturating_sub(ms(self.retain));
        let expired = "DELETE FROM _events WHERE status IN ('done', 'dead') AND finished_at <= ?1";
        let forget = move |connection: &mut rusqlite::Connection| {
            again_while_locked(|| Ok(connection.execute(expired, [before])?))
        };
        self.db.write(forget).await?;
        Ok(())
    }

    /// The dead letters: events that failed every attempt, each with its
    /// last error. A row that did not decode is an event of kind
    /// `undecodable` whose data is the stored text.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub fn dead_letters(&self) -> Result<Vec<(EventEnvelope, String)>, DbError> {
        let connection = self.db.get()?;
        let mut statement =
            connection.prepare("SELECT envelope, error FROM _dead_letters ORDER BY rowid")?;
        let rows = statement
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        // U20: an unreadable row is an error, not a dead letter that
        // silently is not there.
        rows.map(|row| {
            let (envelope, error) = row?;
            let event = serde_json::from_str(&envelope).map_err(|error| {
                DbError::Task(format!(
                    "a dead letter: {}",
                    rustnative_core::log::json_error(&error)
                ))
            })?;
            Ok((event, error))
        })
        .collect()
    }

    /// Makes every waiting retry due now (a way for tests to skip the
    /// backoff). Events held by a runner keep their lease.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub async fn expedite(&self) -> Result<(), DbError> {
        let waiting = "UPDATE _events SET next_at = 0 WHERE status = 'ready' AND lease IS NULL";
        self.db.write(move |connection| Ok(connection.execute(waiting, [])?)).await?;
        Ok(())
    }
}

/// Event handlers as a function's entry point (`C44-1`, Web milestone K):
/// an SQS-shaped batch (`{"Records": [...]}`) handed to `handler` as
/// envelopes, answered with the batch's partial failures
/// (`{"batchItemFailures": [{"itemIdentifier": ...}]}`), so the queue
/// redelivers only those — and, after its own retry limit, dead-letters
/// them. A record whose body is an [`EventEnvelope`] is taken as it is;
/// any other body is the data of a `sqs.message` event whose id is the
/// message id. Records that carry one event id are handed over once, and
/// a failure of that event fails each of them, and is logged with the
/// event's id and the error, which the answer has no place for. The
/// invocation's scope ends with the batch.
///
/// Pass it to [`rustnative_server::serverless::lambda::run`].
#[must_use = "the hook does nothing until it is passed to `lambda::run`"]
pub fn sqs_batch(
    handler: Arc<dyn EventHandler>,
) -> rustnative_server::serverless::lambda::EventHook {
    Box::new(move |event: Value, _remaining: Duration| {
        let records = event["Records"].as_array().cloned().unwrap_or_default();
        let mut message_ids: Vec<(String, String)> = Vec::new();
        let mut batch: Vec<EventEnvelope> = Vec::new();
        for record in &records {
            let message_id = record["messageId"].as_str().unwrap_or_default().to_owned();
            let body = record["body"].as_str().unwrap_or_default();
            let attempt = record["attributes"]["ApproximateReceiveCount"]
                .as_str()
                .and_then(|count| count.parse().ok())
                .unwrap_or(1);
            let mut envelope = serde_json::from_str::<EventEnvelope>(body).unwrap_or_else(|_| {
                let data =
                    serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.to_owned()));
                let source = record["eventSourceARN"].as_str().unwrap_or("sqs");
                EventEnvelope::new(message_id.clone(), source, "sqs.message", data)
            });
            envelope.attempt = attempt;
            message_ids.push((envelope.id.clone(), message_id));
            if !batch.iter().any(|seen| seen.id == envelope.id) {
                batch.push(envelope);
            }
        }
        let scope = RequestScope::default();
        let result = rustnative_server::serverless::block_on(handler.handle(&batch, &scope));
        drop(scope);
        // The queue is told which, and not why: the function's log is where
        // its operator reads that.
        for (id, error) in &result.failed {
            rustnative_core::log::error(&format!("rustnative-durable: events: {id}: {error}"));
        }
        let failures: Vec<Value> = result
            .failed
            .iter()
            .flat_map(|(id, _)| message_ids.iter().filter(move |(event, _)| event == id))
            .map(|(_, message)| serde_json::json!({ "itemIdentifier": message }))
            .collect();
        serde_json::json!({ "batchItemFailures": failures })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Idle;

    #[async_trait::async_trait]
    impl EventHandler for Idle {
        async fn handle(&self, _: &[EventEnvelope], _: &RequestScope) -> BatchResult {
            BatchResult::default()
        }
    }

    // L9-F31: a run whose lease ran out while it waited to write counted an
    // attempt, and then handled nothing.
    #[tokio::test(start_paused = true)]
    async fn an_attempt_is_counted_only_while_the_lease_holds() {
        let db = Db::memory("events-late-count", 2).unwrap();
        let runner = EventRunner::new(db.clone(), Arc::new(Idle), 10, 3).unwrap();
        let event = EventEnvelope::new("e", "test", "tick", Value::Null);
        assert!(runner.publish(&event).await.unwrap());
        assert_eq!(runner.claim("held").await.unwrap().0.len(), 1);
        let (now, lease) = (Instant::now(), runner.lease);
        for (held_until, counts, attempts) in
            [(now, false, 0), (now + lease / 8, false, 0), (now + lease, true, 1)]
        {
            let batch = std::slice::from_ref(&event);
            assert_eq!(runner.count_attempt(batch, "held", held_until).await.unwrap(), counts);
            let sql = "SELECT attempts FROM _events";
            let counted: u32 = db.get().unwrap().query_row(sql, [], |row| row.get(0)).unwrap();
            assert_eq!(counted, attempts);
        }
    }

    // The handler was not begun, and the run was over.
    #[tokio::test]
    async fn an_attempt_is_counted_once_nobody_reads_the_events() {
        let db = Db::memory("events-locked-count", 2).unwrap();
        let runner = EventRunner::new(db.clone(), Arc::new(Idle), 10, 3).unwrap();
        let event = EventEnvelope::new("e", "test", "tick", Value::Null);
        assert!(runner.publish(&event).await.unwrap());
        let (_, held_until) = runner.claim("held").await.unwrap();
        let batch = std::slice::from_ref(&event);
        let reader = db.get().unwrap();
        let mut attempts = reader.prepare("SELECT attempts FROM _events").unwrap();
        let mut rows = attempts.query([]).unwrap();
        assert!(rows.next().unwrap().is_some());
        let mut counts = std::pin::pin!(runner.count_attempt(batch, "held", held_until));
        tokio::select! {
            biased;
            counted = &mut counts => panic!("it did not wait: {counted:?}"),
            () = tokio::time::sleep(Duration::from_millis(30)) => {}
        }
        drop(rows);
        assert!(counts.await.unwrap());
        assert_eq!(attempts.query_row([], |row| row.get::<_, u32>(0)).unwrap(), 1);
    }
}
