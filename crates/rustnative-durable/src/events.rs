//! Event handlers: the entry point for work that arrives as events rather
//! than requests, one invocation per batch.
//!
//! - A standard [`EventEnvelope`] (id, source, kind, time, data, attempt),
//!   close to `CloudEvents`.
//! - Batches: a handler takes several events and reports which ones failed
//!   ([`BatchResult`]). The rest are done. A failed event is retried with
//!   backoff. After its last attempt it goes to the dead-letter table with
//!   its error.
//! - Deduplication: an event id is processed once, however often it is
//!   published within the retention window (seven days by default).
//! - Poison: an attempt is counted when an event is claimed, before its
//!   handler runs, so a panicking handler or a runner that dies still uses
//!   up attempts. An event that failed before runs in a batch of its own,
//!   and a row that no longer decodes is dead-lettered at once, so the
//!   events behind them still run.
//! - Each invocation runs in a task scope bounded by the invocation, like a
//!   request's. Work it spawns is cancelled when the invocation ends.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use crate::clock::{WallClock, ms_i64 as ms};
use crate::supervise::unwound;
use rustnative_core::panic::catch_async;
use rustnative_server::RequestScope;
use rustnative_server::db::{Db, DbError, add_missing_columns};
use rustnative_server::jobs::heartbeat_until;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
pub const CLAIM: &str = "SELECT id, envelope, attempts FROM _events
    WHERE status = 'ready' AND next_at <= ?1 ORDER BY next_at LIMIT ?2";

/// A claimed row: its id, its envelope (decoded, or the text that did not
/// decode), and this attempt's number.
type Claimed = (String, Result<EventEnvelope, String>, u32);

impl EventRunner {
    /// A runner for `handler`, taking batches of `batch` and trying each
    /// event `attempts` times. A queue written by an earlier version is
    /// migrated in place.
    ///
    /// # Errors
    ///
    /// The tables cannot be created.
    pub fn new(
        db: Db,
        handler: Arc<dyn EventHandler>,
        batch: usize,
        attempts: u32,
    ) -> Result<Self, DbError> {
        {
            let connection = db.writer()?;
            connection.execute_batch(
                "CREATE TABLE IF NOT EXISTS _events (
                    id TEXT PRIMARY KEY, envelope TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
                    status TEXT NOT NULL DEFAULT 'ready', next_at INTEGER NOT NULL DEFAULT 0, last_error TEXT
                );
                CREATE TABLE IF NOT EXISTS _dead_letters (id TEXT PRIMARY KEY, envelope TEXT NOT NULL, error TEXT NOT NULL);",
            )?;
            add_missing_columns(
                &connection,
                "_events",
                &[("lease", "TEXT"), ("finished_at", "INTEGER")],
            )?;
            connection.execute_batch(
                "CREATE INDEX IF NOT EXISTS _events_due ON _events (next_at) WHERE status = 'ready';
                 CREATE INDEX IF NOT EXISTS _events_finished ON _events (finished_at)
                    WHERE status IN ('done', 'dead');",
            )?;
        }
        Ok(Self {
            db,
            handler,
            batch: batch.max(1),
            attempts: attempts.max(1),
            base_delay: Duration::from_secs(1),
            lease: Duration::from_secs(60),
            retain: Duration::from_secs(7 * 86_400),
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
    /// is ignored. Returns whether the event was new.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub fn publish(&self, event: &EventEnvelope) -> Result<bool, DbError> {
        let envelope =
            serde_json::to_string(event).map_err(|error| DbError::Task(error.to_string()))?;
        let added = self.db.writer()?.execute(
            "INSERT OR IGNORE INTO _events (id, envelope) VALUES (?1, ?2)",
            rusqlite::params![event.id, envelope],
        )?;
        Ok(added == 1)
    }

    /// Claims up to a batch of due events under `lease`, counting each
    /// attempt before anything runs.
    fn claim(&self, lease: &str) -> Result<Vec<Claimed>, DbError> {
        let connection = self.db.get()?;
        let now = self.clock.now_i64();
        let due: Vec<(String, String, u32)> = connection
            .prepare(CLAIM)?
            .query_map(
                rusqlite::params![now, i64::try_from(self.batch).unwrap_or(i64::MAX)],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?
            .collect::<rusqlite::Result<_>>()?;
        drop(connection);
        let mut claimed = Vec::new();
        // Nothing is due: it does not wait among the writers.
        if due.is_empty() {
            return Ok(claimed);
        }
        let mut connection = self.db.writer()?;
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Read once it may write (U51 D2): the wait for that, behind this
        // process's writers and other ones', would come off the lease.
        let now = self.clock.now_i64();
        for (id, envelope, attempts) in due {
            let taken = transaction.execute(
                "UPDATE _events SET attempts = attempts + 1, next_at = ?3, lease = ?4
                 WHERE id = ?1 AND status = 'ready' AND next_at <= ?2",
                rusqlite::params![id, now, now.saturating_add(ms(self.lease)), lease],
            )?;
            if taken == 1 {
                let decoded = serde_json::from_str::<EventEnvelope>(&envelope)
                    .map(|mut event| {
                        event.attempt = attempts + 1;
                        event
                    })
                    .map_err(|_| envelope);
                claimed.push((id, decoded, attempts + 1));
            }
        }
        transaction.commit()?;
        Ok(claimed)
    }

    /// Runs one batch of ready events. Returns how many it took.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub async fn run_batch(&self) -> Result<usize, DbError> {
        let lease = rustnative_server::random_token(16);
        let claimed = self.claim(&lease)?;
        let taken = claimed.len();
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
                    self.dead(&event, &lease, "the stored envelope does not decode")?;
                }
                // Each earlier attempt ended without an outcome: its
                // handler or runner died.
                Ok(event) if attempt > self.attempts => {
                    self.dead(&event, &lease, "its handler stopped without an outcome")?;
                }
                Ok(event) if attempt > 1 => batches.push(vec![event]),
                Ok(event) => fresh.push(event),
            }
        }
        if !fresh.is_empty() {
            batches.push(fresh);
        }
        // Every event claimed here stays leased while any batch runs, not
        // only the batch being handled.
        let held: Vec<String> = batches.iter().flatten().map(|event| event.id.clone()).collect();
        // One lease for the whole run: each batch carries on the expiry the
        // last one left, and a lost lease ends the run, so no batch is
        // handled after another runner may have reclaimed the events.
        let mut held_until = tokio::time::Instant::now() + self.lease;
        for batch in batches {
            match self.handle(&batch, &held, &lease, held_until).await? {
                Some(until) => held_until = until,
                None => break,
            }
        }
        Ok(taken)
    }

    async fn handle(
        &self,
        batch: &[EventEnvelope],
        held: &[String],
        lease: &str,
        held_until: tokio::time::Instant,
    ) -> Result<Option<tokio::time::Instant>, DbError> {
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
        for event in batch {
            let failure = failed.iter().find(|(id, _)| id == &event.id).map(|(_, error)| error);
            match failure {
                None => {
                    let connection = self.db.writer()?;
                    let now = self.clock.now_i64();
                    connection.execute(
                        "UPDATE _events SET status = 'done', lease = NULL, finished_at = ?3
                         WHERE id = ?1 AND lease = ?2",
                        rusqlite::params![event.id, lease, now],
                    )?;
                }
                Some(error) if event.attempt >= self.attempts => self.dead(event, lease, error)?,
                Some(error) => {
                    let factor = 2u32.saturating_pow(event.attempt.saturating_sub(1));
                    let delay = ms(self.base_delay.saturating_mul(factor));
                    let connection = self.db.writer()?;
                    let now = self.clock.now_i64();
                    connection.execute(
                        "UPDATE _events SET lease = NULL, last_error = ?3, next_at = ?4
                         WHERE id = ?1 AND lease = ?2",
                        rusqlite::params![event.id, lease, error, now.saturating_add(delay)],
                    )?;
                }
            }
        }
        Ok(Some(held_until))
    }

    /// Moves `event` to the dead letters, if `lease` still holds it.
    fn dead(&self, event: &EventEnvelope, lease: &str, error: &str) -> Result<(), DbError> {
        let mut connection = self.db.writer()?;
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let moved = transaction.execute(
            "UPDATE _events SET status = 'dead', lease = NULL, last_error = ?3, finished_at = ?4
             WHERE id = ?1 AND lease = ?2",
            rusqlite::params![event.id, lease, error, self.clock.now_i64()],
        )?;
        if moved == 1 {
            let envelope =
                serde_json::to_string(event).map_err(|error| DbError::Task(error.to_string()))?;
            transaction.execute(
                "INSERT OR REPLACE INTO _dead_letters (id, envelope, error) VALUES (?1, ?2, ?3)",
                rusqlite::params![event.id, envelope, error],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Runs batches until none is ready, then deletes the finished rows
    /// past the retention window.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub async fn run_until_idle(&self) -> Result<(), DbError> {
        while self.run_batch().await? > 0 {}
        self.db.writer()?.execute(
            "DELETE FROM _events WHERE status IN ('done', 'dead') AND finished_at <= ?1",
            [self.clock.now_i64().saturating_sub(ms(self.retain))],
        )?;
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
    pub fn expedite(&self) -> Result<(), DbError> {
        self.db.writer()?.execute(
            "UPDATE _events SET next_at = 0 WHERE status = 'ready' AND lease IS NULL",
            [],
        )?;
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
/// a failure of that event fails each of them. The invocation's scope ends
/// with the batch.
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
        let failures: Vec<Value> = result
            .failed
            .iter()
            .flat_map(|(id, _)| message_ids.iter().filter(move |(event, _)| event == id))
            .map(|(_, message)| serde_json::json!({ "itemIdentifier": message }))
            .collect();
        serde_json::json!({ "batchItemFailures": failures })
    })
}
