//! Durable workflows: code that survives restarts.
//!
//! A workflow is an `async fn` over a [`WorkflowContext`]. Every step's
//! result is recorded in a journal (SQLite). After a restart the workflow
//! runs again from the top. Each recorded step returns its recorded result
//! instead of running, so the code resumes exactly where it was.
//!
//! - [`WorkflowContext::step`] runs work once and records its result, a
//!   failure as well as a success. Work with an outside effect gets an
//!   idempotency key to pass on.
//! - [`WorkflowContext::transactional_step`] runs work against the database
//!   in the same transaction as its journal entry. Its effect happens
//!   exactly once, even if the process dies mid-step.
//! - [`WorkflowContext::sleep`] is a durable timer.
//!   [`WorkflowContext::signal`] waits for an outside signal, such as a
//!   person's approval or a webhook.
//! - [`WorkflowContext::compensate`] registers how to undo a step. If the
//!   workflow fails, completed steps are undone newest first, and a
//!   compensation that fails is retried until it succeeds, with the same
//!   idempotency key.
//! - [`WorkflowContext::version`] lets an in-flight execution keep the
//!   behaviour it started with when the code changes.
//!
//! **One runner at a time.** A runner claims an execution with a lease
//! before replaying it, and renews the lease while it runs and while it is
//! undone. Every journal write and status change is conditional on still
//! holding that lease, so two runners (two server instances, or a timer
//! beside a "run now" call) never both run a step or an undo, and a runner
//! that lost its lease stops with
//! [`WorkflowError::Interrupted`] instead of failing the execution. A
//! runner that died leaves a lease that expires, and the next runner
//! carries on from the journal.
//!
//! **Determinism.** Replay only works if the workflow makes the same
//! decisions again. Time, randomness, and I/O are reachable only through
//! the context (`now`, `random`, `step`), and the context exposes no
//! services. If a workflow diverges anyway, it is parked with
//! [`WorkflowError::Divergence`] ([`Status::Parked`]): nothing is undone,
//! and [`LocalEngine::resume`] runs it again once the code is fixed. A
//! workflow diverges when a step's name differs from the one recorded at
//! its position, or when it ends before the last step recorded. One whose stored input, step result or signal the code no
//! longer reads ([`WorkflowError::Unreadable`]) is parked the same way.
//!
//! **What a workflow may handle** is a failed step, and nothing else. Any
//! other error of the context ends the run: every later call answers it
//! without doing anything, and the run is settled by it whatever the
//! workflow returns, a success too, or a panic. So does a step that the
//! workflow stopped waiting for (a time limit around it): whether its work
//! was done is open, which is no failure.
//! `docs/durable.md` gives the `clippy.toml` that forbids the
//! standard library's clock and randomness in workflow modules.
//!
//! **Journal versions.** Version 1 journals (before leases) are migrated in
//! place by [`LocalEngine::new`]: the new columns are added, and recorded
//! steps are successes, which is all version 1 recorded
//! (`tests/fixtures/workflow-journal-v1.sql`).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use crate::clock::{WallClock, ms};
use crate::supervise::unwound;
use rustnative_core::panic::catch_async;
use rustnative_server::db::{Db, DbError, add_missing_columns};
use rustnative_server::jobs::{Jobs, heartbeat};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Why a workflow did not finish (yet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowError {
    /// It is waiting for a timer or a signal; the engine resumes it.
    Suspended,
    /// Its replay disagreed with its journal. The execution is parked.
    Divergence {
        /// The position in the journal.
        position: u64,
        /// What was recorded there.
        recorded: String,
        /// What the code asked for now.
        requested: String,
    },
    /// The engine holds an input, a step's result or a signal for it that
    /// this code cannot read (its type changed while the execution was under
    /// way), or this code answered one that JSON cannot hold. With which and
    /// why. The execution is parked.
    Unreadable(String),
    /// It failed (after compensation).
    Failed(String),
    /// This run stopped without an outcome: another runner holds the
    /// execution, or the journal could not be read or written. Nothing is
    /// recorded as the execution's outcome; it runs again later.
    Interrupted(String),
}

impl std::fmt::Display for WorkflowError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Suspended => formatter.write_str("waiting"),
            Self::Divergence { position, recorded, requested } => write!(
                formatter,
                "the workflow diverged from its journal at step {position}: recorded `{recorded}`, now `{requested}`"
            ),
            Self::Unreadable(what) => formatter.write_str(what),
            Self::Failed(error) => write!(formatter, "failed: {error}"),
            Self::Interrupted(why) => write!(formatter, "interrupted: {why}"),
        }
    }
}

impl std::error::Error for WorkflowError {}

/// A database error is the journal's, not the workflow's: the run is
/// interrupted and retried, never failed and compensated.
impl From<DbError> for WorkflowError {
    fn from(error: DbError) -> Self {
        Self::Interrupted(error.to_string())
    }
}

impl From<rusqlite::Error> for WorkflowError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Interrupted(error.to_string())
    }
}

/// A workflow.
#[async_trait::async_trait]
pub trait Workflow: Send + Sync + 'static {
    /// Its stable name.
    const KIND: &'static str;
    /// Its input.
    type Input: Serialize + DeserializeOwned + Send + Sync;
    /// Its output.
    type Output: Serialize + DeserializeOwned + Send;

    /// The workflow.
    ///
    /// # Errors
    ///
    /// Suspension (the engine resumes it), divergence, or failure.
    async fn run(
        &self,
        context: &mut WorkflowContext,
        input: Self::Input,
    ) -> Result<Self::Output, WorkflowError>;
}

type Compensation =
    Box<dyn FnOnce(String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send>;

/// Everything a workflow may touch.
pub struct WorkflowContext {
    db: Db,
    id: String,
    lease: String,
    position: u64,
    compensations: Vec<(String, Compensation)>,
    now: u64,
    /// Why this run is over, whatever the workflow makes of it.
    over: Option<WorkflowError>,
    /// Whether an earlier run failed and began to undo the steps: this one
    /// only replays up to that failure, so no work may run.
    undoing: bool,
}

fn as_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// A recorded step: its name, its result (JSON) or failure, and whether it
/// succeeded.
type Entry = (String, String, bool);

fn recorded(db: &Db, id: &str, position: u64) -> Result<Option<Entry>, WorkflowError> {
    let connection = db.get()?;
    let row = connection.query_row(
        "SELECT name, result, ok FROM _workflow_steps WHERE workflow = ?1 AND position = ?2",
        rusqlite::params![id, as_i64(position)],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    );
    match row {
        Ok(entry) => Ok(Some(entry)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

const NOT_HELD: &str = "another runner holds this execution";

/// Records a step, if this runner still holds the execution's lease. A
/// position already recorded means another runner recorded it.
fn record(
    connection: &rusqlite::Connection,
    context: &WorkflowContext,
    position: u64,
    name: &str,
    result: &str,
    ok: bool,
) -> Result<(), WorkflowError> {
    let written = connection.execute(
        "INSERT INTO _workflow_steps (workflow, position, name, result, ok)
         SELECT ?1, ?2, ?3, ?4, ?5 WHERE EXISTS (SELECT 1 FROM _workflows WHERE id = ?1 AND lease = ?6)",
        rusqlite::params![context.id, as_i64(position), name, result, ok, context.lease],
    );
    match written {
        Ok(1) => Ok(()),
        Ok(_) => Err(WorkflowError::Interrupted(NOT_HELD.into())),
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            Err(WorkflowError::Interrupted(format!("another runner recorded step {position}")))
        }
        Err(error) => Err(error.into()),
    }
}

/// `text`, which the engine stores for an execution. That it does not decode
/// is a fault between two versions of the application, not a failure of the
/// workflow (`L9-F52`).
fn decode<T: DeserializeOwned>(
    text: &str,
    what: impl FnOnce() -> String,
) -> Result<T, WorkflowError> {
    serde_json::from_str(text).map_err(|error| {
        let why = rustnative_core::log::json_error(&error);
        WorkflowError::Unreadable(format!("this code cannot read {}: {why}", what()))
    })
}

/// `value` as the engine stores it. That it cannot be stored is a fault of
/// the code too: a step's work has run by then, so it did not fail.
fn encode<T: Serialize>(value: &T, what: impl FnOnce() -> String) -> Result<String, WorkflowError> {
    serde_json::to_string(value).map_err(|error| {
        let why = rustnative_core::log::json_error(&error);
        WorkflowError::Unreadable(format!(
            "this code answered what cannot be stored for {}: {why}",
            what()
        ))
    })
}

/// What ends the run when a step's work was begun and did not end: the
/// workflow dropped it, or caught its panic. Nobody knows then whether it was
/// done, so it is not a failure to undo the other steps for (`L9-F52`).
fn unfinished(position: u64, name: &str) -> WorkflowError {
    WorkflowError::Interrupted(format!(
        "the work of step {position}, `{name}`, was stopped before it ended, so whether it was done is unknown"
    ))
}

impl WorkflowContext {
    /// The execution's id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// `result`, noting an error that ends the run. Only a failure is the
    /// workflow's to handle: one that took a journal it cannot follow, or
    /// could not read, for a failure of its own would be undone for a fault
    /// of a deploy or of the database, and one that took a wait for an
    /// answer would complete without it.
    fn noted<T>(&mut self, result: Result<T, WorkflowError>) -> Result<T, WorkflowError> {
        match &result {
            Ok(_) | Err(WorkflowError::Failed(_)) => {}
            Err(error) => {
                self.over.get_or_insert_with(|| error.clone());
            }
        }
        result
    }

    /// The error that ended this run, if one has.
    fn going_on(&self) -> Result<(), WorkflowError> {
        self.over.clone().map_or(Ok(()), Err)
    }

    fn next(&mut self, name: &str) -> Result<(u64, Option<(String, bool)>), WorkflowError> {
        self.going_on()?;
        self.position += 1;
        match recorded(&self.db, &self.id, self.position)? {
            Some((recorded_name, result, ok)) if recorded_name == name => {
                Ok((self.position, Some((result, ok))))
            }
            Some((recorded_name, _, _)) => Err(WorkflowError::Divergence {
                position: self.position,
                recorded: recorded_name,
                requested: name.to_owned(),
            }),
            // It had failed before it came to this.
            None if self.undoing => Err(WorkflowError::Divergence {
                position: self.position,
                recorded: "its failure".into(),
                requested: name.to_owned(),
            }),
            None => Ok((self.position, None)),
        }
    }

    /// An error if the journal goes on where the workflow ended: what was
    /// recorded behind that would be neither in its answer nor undone.
    fn at_its_end(&self) -> Result<(), WorkflowError> {
        let next = self.db.get()?.query_row(
            "SELECT position, name FROM _workflow_steps WHERE workflow = ?1 AND position > ?2
             ORDER BY position LIMIT 1",
            rusqlite::params![self.id, as_i64(self.position)],
            |row| Ok((row.get::<_, i64>(0)?, row.get(1)?)),
        );
        match next {
            Ok((position, recorded)) => Err(WorkflowError::Divergence {
                position: position.unsigned_abs(),
                recorded,
                requested: "the end".into(),
            }),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn replayed<T: DeserializeOwned>(
        &self,
        name: &str,
        (result, ok): (String, bool),
    ) -> Result<T, WorkflowError> {
        if ok {
            decode(&result, || format!("the result of step {}, `{name}`", self.position))
        } else {
            Err(WorkflowError::Failed(result))
        }
    }

    /// Runs `work` once and records its result. On replay, returns the
    /// recorded result instead — a recorded failure too, so a workflow that
    /// handles a failed step takes the same branch on every replay. `work`
    /// gets an idempotency key unique to this step of this execution, to
    /// hand to whatever it calls.
    ///
    /// `work` runs again, with the same key, when it ran and its result was
    /// not recorded: the process died in between, the lease was lost, the
    /// database was busy, or the result cannot be stored. So whatever it
    /// calls must do the work of one key once. Use
    /// [`Self::transactional_step`] where the work is this database's.
    ///
    /// A time limit belongs inside `work`, where running out of it is a
    /// failure like any other. Around the step it stops `work` at a point
    /// nobody knows, so the run is over and starts again later.
    ///
    /// # Errors
    ///
    /// `work` failed (now or when it was recorded): the one error a
    /// workflow may handle. Or the journal disagrees, or was not readable
    /// or writable: whether `work` was done is open then, so the run is over
    /// whatever the workflow answers, and every later call says the same
    /// without running anything.
    pub async fn step<T, F, Fut>(&mut self, name: &str, work: F) -> Result<T, WorkflowError>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<T, String>>,
    {
        let result = self.run_step(name, work).await;
        self.noted(result)
    }

    async fn run_step<T, F, Fut>(&mut self, name: &str, work: F) -> Result<T, WorkflowError>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<T, String>>,
    {
        let (position, entry) = self.next(name)?;
        if let Some(entry) = entry {
            return self.replayed(name, entry);
        }
        // Noted first, and withdrawn by its end: a workflow that drops this
        // future comes back to no other place.
        self.over = Some(unfinished(position, name));
        let ended = work(format!("{}:{position}", self.id)).await;
        self.over = None;
        match ended {
            Ok(value) => {
                let text = encode(&value, || format!("the result of step {position}, `{name}`"))?;
                record(&*self.db.blocking_writer()?, self, position, name, &text, true)?;
                Ok(value)
            }
            Err(error) => {
                record(&*self.db.blocking_writer()?, self, position, name, &error, false)?;
                Err(WorkflowError::Failed(error))
            }
        }
    }

    /// Runs `work` in a database transaction together with its journal
    /// entry. The effect and the record commit together or not at all, so
    /// the step happens exactly once, whatever the process does.
    ///
    /// # Errors
    ///
    /// `work` failed (nothing of it is committed; the failure is recorded),
    /// or the run is over, as for [`Self::step`].
    pub fn transactional_step<T, F>(&mut self, name: &str, work: F) -> Result<T, WorkflowError>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, String>,
    {
        let result = self.run_transactional(name, work);
        self.noted(result)
    }

    fn run_transactional<T, F>(&mut self, name: &str, work: F) -> Result<T, WorkflowError>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, String>,
    {
        let (position, entry) = self.next(name)?;
        if let Some(entry) = entry {
            return self.replayed(name, entry);
        }
        let mut connection = self.db.blocking_writer()?;
        // Immediate: `work` may read before it writes, and would then fail
        // at once if another process wrote in between.
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // As in `run_step`: `work` may panic, and the workflow catch it.
        self.over = Some(unfinished(position, name));
        let ended = work(&transaction);
        self.over = None;
        match ended {
            Ok(value) => {
                let text = encode(&value, || format!("the result of step {position}, `{name}`"))?;
                record(&transaction, self, position, name, &text, true)?;
                transaction.commit()?;
                Ok(value)
            }
            Err(error) => {
                transaction.rollback()?;
                record(&connection, self, position, name, &error, false)?;
                Err(WorkflowError::Failed(error))
            }
        }
    }

    /// Runs a compensation once it succeeds: only a success is recorded,
    /// so a failed compensation runs again on the next attempt.
    async fn compensation(&mut self, name: &str, undo: Compensation) -> Result<(), WorkflowError> {
        let step = format!("compensate:{name}");
        let (position, entry) = self.next(&step)?;
        if entry.is_some() {
            return Ok(());
        }
        // The same key on every attempt, and no step's: theirs end in a number.
        let key = format!("{}:{position}:undo", self.id);
        // Called inside: it may panic before it returns its future.
        let undone = catch_async(async move { undo(key).await }).await;
        let failure = match undone {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error),
            Err(payload) => Some(unwound(&*payload, "it panicked")),
        };
        if let Some(error) = failure {
            return Err(WorkflowError::Failed(format!("`{name}`: {error}")));
        }
        record(&*self.db.blocking_writer()?, self, position, &step, "null", true)
    }

    /// Registers how to undo the step just completed. If the workflow fails,
    /// compensations run newest first, each until it succeeds once. `undo`
    /// gets an idempotency key as [`Self::step`]'s work does: one that
    /// failed, or whose runner stopped before the record, runs again with
    /// the same key.
    pub fn compensate<F, Fut>(&mut self, name: &str, undo: F)
    where
        F: FnOnce(String) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        self.compensations.push((name.to_owned(), Box::new(move |key| Box::pin(undo(key)))));
    }

    /// The time in milliseconds, recorded so it is the same on every replay.
    ///
    /// # Errors
    ///
    /// The journal disagrees.
    pub async fn now(&mut self) -> Result<u64, WorkflowError> {
        let now = self.now;
        self.step("now", |_| async move { Ok(now) }).await
    }

    /// A random number, recorded so it is the same on every replay.
    ///
    /// # Errors
    ///
    /// The journal disagrees.
    pub async fn random(&mut self) -> Result<u64, WorkflowError> {
        use std::hash::{BuildHasher, Hasher};
        let value = std::collections::hash_map::RandomState::new().build_hasher().finish();
        self.step("random", |_| async move { Ok(value) }).await
    }

    /// Waits `duration`, durably. The wake time is recorded, so after a
    /// restart the workflow waits only for the time that is left.
    ///
    /// # Errors
    ///
    /// [`WorkflowError::Suspended`] until the time has come: the run is
    /// over, as for [`Self::step`], and the engine starts the next one then.
    pub async fn sleep(&mut self, duration: Duration) -> Result<(), WorkflowError> {
        let result = self.run_sleep(duration).await;
        self.noted(result)
    }

    async fn run_sleep(&mut self, duration: Duration) -> Result<(), WorkflowError> {
        let now = self.now;
        let length = ms(duration);
        let wake: u64 =
            self.step("sleep", |_| async move { Ok(now.saturating_add(length)) }).await?;
        if self.now < wake {
            let written = self.db.blocking_writer()?.execute(
                "UPDATE _workflows SET wake_at = ?3 WHERE id = ?1 AND lease = ?2",
                rusqlite::params![self.id, self.lease, as_i64(wake)],
            )?;
            if written == 0 {
                return Err(WorkflowError::Interrupted(NOT_HELD.into()));
            }
            return Err(WorkflowError::Suspended);
        }
        Ok(())
    }

    /// Waits for the signal `name`, sent with [`LocalEngine::signal`], and
    /// returns its payload. While it waits, the execution is not replayed:
    /// the signal's arrival makes it due.
    ///
    /// # Errors
    ///
    /// [`WorkflowError::Suspended`] until it arrives: the run is over, as for
    /// [`Self::step`], and the engine starts the next one then. A payload that is not
    /// a `T` is [`WorkflowError::Unreadable`]: the signal is kept, for the
    /// code that reads it.
    #[allow(unknown_lints, reason = "`unused_async_trait_impl` is newer than some clippy versions")]
    #[allow(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "waiting is asynchronous in the engine contract; a hosted engine awaits here"
    )]
    pub async fn signal<T: Serialize + DeserializeOwned>(
        &mut self,
        name: &str,
    ) -> Result<T, WorkflowError> {
        let result = self.receive(name);
        self.noted(result)
    }

    fn receive<T: DeserializeOwned>(&mut self, name: &str) -> Result<T, WorkflowError> {
        let step = format!("signal:{name}");
        let (position, entry) = self.next(&step)?;
        if let Some(entry) = entry {
            return self.replayed(&step, entry);
        }
        let mut connection = self.db.blocking_writer()?;
        // Immediate, so a signal sent meanwhile either is seen here or
        // makes the execution due after this transaction parks it.
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let payload = transaction.query_row(
            "SELECT rowid, payload FROM _workflow_signals WHERE workflow = ?1 AND name = ?2 ORDER BY rowid LIMIT 1",
            rusqlite::params![self.id, name],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        );
        let (rowid, payload) = match payload {
            Ok(found) => found,
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                let parked = transaction.execute(
                    "UPDATE _workflows SET wake_at = ?3 WHERE id = ?1 AND lease = ?2",
                    rusqlite::params![self.id, self.lease, i64::MAX],
                )?;
                transaction.commit()?;
                self.position -= 1;
                return Err(if parked == 0 {
                    WorkflowError::Interrupted(NOT_HELD.into())
                } else {
                    WorkflowError::Suspended
                });
            }
            Err(error) => return Err(error.into()),
        };
        let value = decode(&payload, || format!("the signal `{name}`"))?;
        transaction.execute("DELETE FROM _workflow_signals WHERE rowid = ?1", [rowid])?;
        record(&transaction, self, position, &step, &payload, true)?;
        transaction.commit()?;
        Ok(value)
    }

    /// Which version of a changed behaviour this execution uses. A new
    /// execution gets `newest`. An execution that was already past this
    /// point when the change shipped keeps `oldest`. The answer is
    /// recorded, so it never changes mid-execution.
    ///
    /// # Errors
    ///
    /// The journal is unreadable ([`WorkflowError::Interrupted`]: the run
    /// stops, rather than recording a guess).
    pub fn version(
        &mut self,
        change: &str,
        oldest: u32,
        newest: u32,
    ) -> Result<u32, WorkflowError> {
        let result = self.choose_version(change, oldest, newest);
        self.noted(result)
    }

    fn choose_version(&self, change: &str, oldest: u32, newest: u32) -> Result<u32, WorkflowError> {
        self.going_on()?;
        let connection = self.db.get()?;
        let marker = connection.query_row(
            "SELECT version FROM _workflow_versions WHERE workflow = ?1 AND change = ?2",
            rusqlite::params![self.id, change],
            |row| row.get(0),
        );
        match marker {
            Ok(version) => return Ok(version),
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(error) => return Err(error.into()),
        }
        // Steps recorded beyond this point mean the execution ran this code
        // before the change existed. So did one that failed and is being
        // undone, though nothing may be recorded behind its failure.
        let later: i64 = connection.query_row(
            "SELECT COUNT(*) FROM _workflow_steps WHERE workflow = ?1 AND position > ?2",
            rusqlite::params![self.id, as_i64(self.position)],
            |row| row.get(0),
        )?;
        let version = if later > 0 || self.undoing { oldest } else { newest };
        let written = self.db.blocking_writer()?.execute(
            "INSERT OR IGNORE INTO _workflow_versions (workflow, change, version)
             SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM _workflows WHERE id = ?1 AND lease = ?4)",
            rusqlite::params![self.id, change, version, self.lease],
        )?;
        if written == 0 {
            return Err(WorkflowError::Interrupted(NOT_HELD.into()));
        }
        Ok(version)
    }
}

type Outcome = (WorkflowContext, Result<String, WorkflowError>);
type Erased = Arc<
    dyn Fn(WorkflowContext, String) -> Pin<Box<dyn Future<Output = Outcome> + Send>> + Send + Sync,
>;

/// Where an execution is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Running or waiting.
    Running,
    /// It failed, and a compensation has not succeeded yet; it is retried
    /// with backoff. With the failure and the compensation's error.
    Compensating(String),
    /// Finished, with its output (JSON).
    Completed(String),
    /// Failed (and compensated), with why.
    Failed(String),
    /// Stopped without an outcome and without compensation, until a person
    /// acts ([`LocalEngine::resume`]): it diverged from its journal, this
    /// code cannot read what is stored for it, it crashed its runner on every
    /// attempt, or a compensation failed on every attempt. With why.
    Parked(String),
}

/// What any workflow engine offers.
#[async_trait::async_trait]
pub trait WorkflowEngine: Send + Sync {
    /// Starts execution `id` of `kind` with `input` (JSON). Starting an id
    /// again does nothing.
    ///
    /// # Errors
    ///
    /// The engine refused.
    fn start_raw(&self, kind: &str, id: &str, input: &str) -> Result<(), WorkflowError>;

    /// Delivers signal `name` to execution `id`.
    ///
    /// # Errors
    ///
    /// The engine refused.
    fn signal_raw(&self, id: &str, name: &str, payload: &str) -> Result<(), WorkflowError>;

    /// Where execution `id` is, or `None` if there is no such execution.
    ///
    /// # Errors
    ///
    /// The engine could not be read: not the same as "no such execution".
    fn status(&self, id: &str) -> Result<Option<Status>, WorkflowError>;

    /// Runs everything that can run now.
    async fn run_until_idle(&self);
}

/// The local engine: workflows journaled in SQLite and run in this process.
/// [`WorkflowEngine`] is the contract a hosted engine would implement too.
///
/// Clones and other engines on the same database are separate runners:
/// each execution is claimed by one of them at a time.
#[derive(Clone)]
pub struct LocalEngine {
    db: Db,
    workflows: HashMap<&'static str, Erased>,
    clock: WallClock,
    lease: Duration,
    crash_limit: u32,
    retain: Duration,
}

impl LocalEngine {
    /// An engine journaling in `db`. A version 1 journal is migrated in
    /// place.
    ///
    /// # Errors
    ///
    /// The journal tables cannot be created or migrated.
    pub fn new(db: Db) -> Result<Self, DbError> {
        {
            let connection = db.blocking_writer()?;
            connection.execute_batch(
                "CREATE TABLE IF NOT EXISTS _workflows (
                    id TEXT PRIMARY KEY, kind TEXT NOT NULL, input TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'running', output TEXT, wake_at INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE IF NOT EXISTS _workflow_steps (
                    workflow TEXT NOT NULL, position INTEGER NOT NULL, name TEXT NOT NULL, result TEXT NOT NULL,
                    PRIMARY KEY (workflow, position)
                );
                CREATE TABLE IF NOT EXISTS _workflow_signals (workflow TEXT NOT NULL, name TEXT NOT NULL, payload TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS _workflow_versions (
                    workflow TEXT NOT NULL, change TEXT NOT NULL, version INTEGER NOT NULL, PRIMARY KEY (workflow, change)
                );",
            )?;
            // Version 2: leases, crash and retry counts, retention, and
            // journaled failures.
            add_missing_columns(
                &connection,
                "_workflows",
                &[
                    ("lease", "TEXT"),
                    ("lease_until", "INTEGER NOT NULL DEFAULT 0"),
                    ("crashes", "INTEGER NOT NULL DEFAULT 0"),
                    ("retries", "INTEGER NOT NULL DEFAULT 0"),
                    ("last_error", "TEXT"),
                    ("finished_at", "INTEGER"),
                ],
            )?;
            add_missing_columns(
                &connection,
                "_workflow_steps",
                &[("ok", "INTEGER NOT NULL DEFAULT 1")],
            )?;
            connection.execute_batch(
                "CREATE INDEX IF NOT EXISTS _workflows_due ON _workflows (wake_at)
                    WHERE status IN ('running', 'compensating');
                 CREATE INDEX IF NOT EXISTS _workflows_finished ON _workflows (finished_at)
                    WHERE status IN ('completed', 'failed');
                 CREATE INDEX IF NOT EXISTS _workflow_signals_by ON _workflow_signals (workflow, name);",
            )?;
        }
        Ok(Self {
            db,
            workflows: HashMap::new(),
            clock: WallClock::SYSTEM,
            lease: Duration::from_secs(60),
            crash_limit: 5,
            retain: Duration::from_secs(30 * 86_400),
        })
    }

    /// Uses `clock` (milliseconds since the epoch) instead of the system's,
    /// for tests of timers.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<AtomicU64>) -> Self {
        self.clock = WallClock::given(clock);
        self
    }

    /// How long a runner holds an execution it claimed (default a minute,
    /// renewed every quarter of it while it runs or is undone; at least a
    /// second). A runner that dies holds it that long, so a process
    /// restarted after a crash resumes its executions once their leases
    /// expire. A runner that cannot renew in time stops the run (see
    /// [`rustnative_server::jobs::heartbeat`]); a write transaction held
    /// elsewhere for longer than the lease causes that, and is an error.
    #[must_use]
    pub fn with_lease(mut self, lease: Duration) -> Self {
        self.lease = lease.max(Duration::from_secs(1));
        self
    }

    /// Keeps a finished (completed or failed) execution and its journal for
    /// `retain` after it finished (default 30 days); then it is deleted.
    /// Starting its id again within that time does nothing. Parked
    /// executions are kept until a person acts.
    #[must_use]
    pub const fn retain(mut self, retain: Duration) -> Self {
        self.retain = retain;
        self
    }

    /// Registers workflow `W`.
    #[must_use]
    pub fn register<W: Workflow>(mut self, workflow: W) -> Self {
        let workflow = Arc::new(workflow);
        let erased: Erased = Arc::new(move |mut context, input| {
            let workflow = Arc::clone(&workflow);
            Box::pin(async move {
                // Here, where the context outlives a panic: it knows whether
                // the run was over before.
                let ran = catch_async(async {
                    let input = decode::<W::Input>(&input, || "its input".into())?;
                    let output = workflow.run(&mut context, input).await?;
                    encode(&output, || "its output".into())
                });
                let result = ran.await.unwrap_or_else(|_| {
                    // Stopped without an outcome.
                    Err(WorkflowError::Interrupted("it panicked".into()))
                });
                (context, result)
            })
        });
        self.workflows.insert(W::KIND, erased);
        self
    }

    /// Starts execution `id` of `W`.
    ///
    /// # Errors
    ///
    /// The engine refused.
    pub fn start<W: Workflow>(&self, id: &str, input: &W::Input) -> Result<(), WorkflowError> {
        let input = encode(input, || "the input".into())?;
        self.start_raw(W::KIND, id, &input)
    }

    /// Sends signal `name` with `payload` to execution `id`.
    ///
    /// # Errors
    ///
    /// The engine refused.
    pub fn signal<T: Serialize>(
        &self,
        id: &str,
        name: &str,
        payload: &T,
    ) -> Result<(), WorkflowError> {
        self.signal_raw(id, name, &encode(payload, || format!("the signal `{name}`"))?)
    }

    /// Runs a parked execution again (after its code is fixed): it replays
    /// from its journal as if it had never stopped. One that was parked
    /// while its steps were undone goes on undoing them: its code has to
    /// come to the same failure, and is parked again if it does not. Returns
    /// whether `id` was parked.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub fn resume(&self, id: &str) -> Result<bool, WorkflowError> {
        let resumed = self.db.blocking_writer()?.execute(
            // One parked by a version that did not note the undoing counted
            // its failed compensations.
            "UPDATE _workflows SET
                status = CASE WHEN status = 'parked-undoing' OR retries > 0
                    THEN 'compensating' ELSE 'running' END,
                output = NULL, crashes = 0, retries = 0, last_error = NULL, wake_at = 0
             WHERE id = ?1 AND status IN ('parked', 'parked-undoing')",
            [id],
        )?;
        Ok(resumed == 1)
    }

    fn now(&self) -> u64 {
        self.clock.now()
    }

    /// Claims `id` with a fresh lease, counting the attempt before it runs.
    /// Returns the lease, the attempt, and whether its steps are being
    /// undone, or `None` if another runner holds it or it is not due.
    fn claim(&self, id: &str) -> Result<Option<(String, u32, bool)>, DbError> {
        let lease = rustnative_server::random_token(16);
        let mut connection = self.db.blocking_writer()?;
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Read once it may write (U51 D2): the wait for that, behind this
        // process's writers and other ones', would come off the lease.
        let now = self.now();
        let claimed = transaction.execute(
            "UPDATE _workflows SET lease = ?2, lease_until = ?4, crashes = crashes + 1
             WHERE id = ?1 AND status IN ('running', 'compensating') AND wake_at <= ?3 AND lease_until <= ?3",
            rusqlite::params![id, lease, as_i64(now), as_i64(now.saturating_add(ms(self.lease)))],
        )?;
        if claimed == 0 {
            return Ok(None);
        }
        let (crashes, undoing) = transaction.query_row(
            "SELECT crashes, status = 'compensating' FROM _workflows WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        transaction.commit()?;
        Ok(Some((lease, crashes, undoing)))
    }

    /// A status change, if the runner still holds the lease (one of the
    /// statements below, with their parameters).
    fn settle(&self, sql: &str, params: impl rusqlite::Params) -> Result<bool, DbError> {
        Ok(self.db.blocking_writer()?.execute(sql, params)? == 1)
    }

    async fn run_one(&self, id: String, kind: String, input: String) -> Result<(), DbError> {
        let Some(workflow) = self.workflows.get(kind.as_str()) else { return Ok(()) };
        let Some((lease, attempt, undoing)) = self.claim(&id)? else { return Ok(()) };
        if attempt > self.crash_limit {
            let noted: Option<String> = self.db.get()?.query_row(
                "SELECT last_error FROM _workflows WHERE id = ?1",
                [&id],
                |row| row.get(0),
            )?;
            let noted =
                noted.map_or_else(String::new, |why| format!("; the last reason noted: {why}"));
            let why = format!("it stopped without an outcome in {} runs{noted}", attempt - 1);
            self.settle(PARK, rusqlite::params![id, lease, why])?;
            return Ok(());
        }
        let context = WorkflowContext {
            db: self.db.clone(),
            id: id.clone(),
            lease: lease.clone(),
            position: 0,
            compensations: Vec::new(),
            now: self.now(),
            over: None,
            undoing,
        };
        // On the reserved connection: the workflow may hold the whole pool.
        let (db, clock, renewing, token, length) =
            (self.db.clone(), self.clock.clone(), id.clone(), lease.clone(), ms(self.lease));
        let renew = move || {
            db.reserved(|connection| {
                let now = clock.now();
                connection.execute(
                    "UPDATE _workflows SET lease_until = ?3 WHERE id = ?1 AND lease = ?2",
                    rusqlite::params![renewing, token, as_i64(now.saturating_add(length))],
                )
            })
            .map_err(DbError::from)
        };
        // The undo too: it calls out as the steps do, and may take as long.
        let run = async {
            let (mut context, result) = workflow(context, input).await;
            let mut result = context.over.take().map_or(result, Err);
            // Before anything is undone or completed. (Behind the failure
            // of one that is being undone are the undos made so far.)
            if !undoing && matches!(result, Ok(_) | Err(WorkflowError::Failed(_))) {
                result = context.at_its_end().and(result);
            }
            match result {
                Err(WorkflowError::Failed(error)) => {
                    self.compensate(&mut context, &error, attempt).await.map(|()| None)
                }
                result => Ok(Some(result)),
            }
        };
        let ended = heartbeat(run, self.lease, renew).await;
        let retry = as_i64(self.now().saturating_add(ms(Jobs::backoff(attempt))));
        // The lease could not be renewed in time: the run was stopped, and
        // whoever holds the execution now decides it (the retry below is
        // compare-and-set on this runner's lease).
        let Ok(ended) = ended else {
            rustnative_core::log::error(&format!(
                "rustnative-durable: workflows: {id}: the lease ran out before it could be renewed; stopped its run"
            ));
            let why = "the lease ran out before it could be renewed";
            self.settle(RETRY, rusqlite::params![id, lease, retry, why])?;
            return Ok(());
        };
        match ended? {
            // Undone, and its status written.
            None => {}
            Some(Ok(output)) => {
                // When it ended, not when it was claimed: its journal is
                // kept from here.
                let now = as_i64(self.now());
                if !self.settle(COMPLETE, rusqlite::params![id, lease, output, now])? {
                    let why = "its replay finished after it had failed";
                    self.settle(PARK, rusqlite::params![id, lease, why])?;
                }
            }
            Some(Err(WorkflowError::Suspended)) => {
                self.settle(RELEASE, rusqlite::params![id, lease])?;
            }
            Some(Err(
                error @ (WorkflowError::Divergence { .. } | WorkflowError::Unreadable(_)),
            )) => {
                self.settle(PARK, rusqlite::params![id, lease, error.to_string()])?;
            }
            // Interrupted, or it panicked (a failure was undone above). The
            // attempt stays counted: an execution that keeps stopping its
            // runner is parked at the limit instead of looping.
            Some(Err(error @ (WorkflowError::Interrupted(_) | WorkflowError::Failed(_)))) => {
                rustnative_core::log::error(&format!(
                    "rustnative-durable: workflows: {id}: {error}; it runs again later"
                ));
                self.settle(RETRY, rusqlite::params![id, lease, retry, error.to_string()])?;
            }
        }
        Ok(())
    }

    /// Undoes a failed execution's completed steps, newest first. A
    /// compensation that fails leaves the execution compensating, retried
    /// with backoff; the failure itself is recorded, so the retry replays
    /// to the same point. Runs while the lease is renewed, as the workflow
    /// did (`L9-F51`).
    async fn compensate(
        &self,
        context: &mut WorkflowContext,
        error: &str,
        attempt: u32,
    ) -> Result<(), DbError> {
        let (id, lease) = (context.id.clone(), context.lease.clone());
        if !self.settle(COMPENSATING, rusqlite::params![id, lease, error])? {
            return Ok(());
        }
        // From here on the undos run, and are recorded.
        context.undoing = false;
        let mut compensations = std::mem::take(&mut context.compensations);
        compensations.reverse();
        for (name, undo) in compensations {
            match context.compensation(&name, undo).await {
                Ok(()) => {}
                Err(WorkflowError::Failed(why)) => {
                    let retries: u32 = self.db.get()?.query_row(
                        "SELECT retries FROM _workflows WHERE id = ?1",
                        [&id],
                        |row| row.get(0),
                    )?;
                    // Bounded: after the limit a person decides (`resume`
                    // runs the compensations again).
                    if retries + 1 >= self.crash_limit {
                        let parked = format!(
                            "{error}; compensation {why}, on each of {} attempts",
                            retries + 1
                        );
                        self.settle(PARK, rusqlite::params![id, lease, parked])?;
                        return Ok(());
                    }
                    let wake = self.now().saturating_add(ms(Jobs::backoff(retries + 1)));
                    self.settle(
                        COMPENSATION_FAILED,
                        rusqlite::params![id, lease, why, as_i64(wake)],
                    )?;
                    return Ok(());
                }
                Err(fault) => return self.undo_stopped(&id, &lease, &fault, attempt),
            }
        }
        if let Err(fault) = context.at_its_end() {
            return self.undo_stopped(&id, &lease, &fault, attempt);
        }
        let now = as_i64(self.now());
        self.settle(FAIL, rusqlite::params![id, lease, error, now])?;
        Ok(())
    }

    /// Leaves an execution that `fault` stopped while it was undone: parked
    /// if its code does not fit its journal, else (the lease was lost, or
    /// the journal failed) to be tried again.
    fn undo_stopped(
        &self,
        id: &str,
        lease: &str,
        fault: &WorkflowError,
        attempt: u32,
    ) -> Result<(), DbError> {
        if matches!(fault, WorkflowError::Divergence { .. } | WorkflowError::Unreadable(_)) {
            self.settle(PARK, rusqlite::params![id, lease, fault.to_string()])?;
        } else {
            let wake = self.now().saturating_add(ms(Jobs::backoff(attempt)));
            self.settle(RETRY, rusqlite::params![id, lease, as_i64(wake), fault.to_string()])?;
        }
        Ok(())
    }

    fn prune(&self) -> Result<(), DbError> {
        let before = as_i64(self.now().saturating_sub(ms(self.retain)));
        let expired = self.db.get()?.query_row(
            "SELECT EXISTS (SELECT 1 FROM _workflows
             WHERE status IN ('completed', 'failed') AND finished_at < ?1)",
            [before],
            |row| row.get::<_, bool>(0),
        )?;
        if !expired {
            return Ok(());
        }
        let mut connection = self.db.blocking_writer()?;
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            for table in ["_workflow_steps", "_workflow_versions", "_workflow_signals"] {
                transaction.execute(
                    &format!(
                        "DELETE FROM {table} WHERE workflow IN (SELECT id FROM _workflows
                         WHERE status IN ('completed', 'failed') AND finished_at < ?1)"
                    ),
                    [before],
                )?;
            }
            transaction.execute(
                "DELETE FROM _workflows WHERE status IN ('completed', 'failed') AND finished_at < ?1",
                [before],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
}

// The status changes. Each holds only while the runner holds the lease
// (`?1` the id, `?2` the lease).
const COMPLETE: &str = "UPDATE _workflows SET status = 'completed', output = ?3, finished_at = ?4,
    lease = NULL, lease_until = 0, crashes = 0 WHERE id = ?1 AND lease = ?2 AND status = 'running'";
// `last_error` is why the last run stopped, and once the execution is undone,
// why the last compensation failed.
const COMPENSATING: &str = "UPDATE _workflows SET status = 'compensating', output = ?3,
    last_error = CASE status WHEN 'running' THEN NULL ELSE last_error END
    WHERE id = ?1 AND lease = ?2 AND status IN ('running', 'compensating')";
const COMPENSATION_FAILED: &str = "UPDATE _workflows SET lease = NULL, lease_until = 0,
    crashes = 0, retries = retries + 1, last_error = ?3, wake_at = ?4 WHERE id = ?1 AND lease = ?2";
const FAIL: &str = "UPDATE _workflows SET status = 'failed', output = ?3, finished_at = ?4,
    last_error = NULL, lease = NULL, lease_until = 0, crashes = 0, retries = 0
    WHERE id = ?1 AND lease = ?2 AND status = 'compensating'";
// One parked while it was undone says so: `resume` must go on undoing it.
const PARK: &str = "UPDATE _workflows SET
    status = CASE status WHEN 'compensating' THEN 'parked-undoing' ELSE 'parked' END,
    output = ?3, lease = NULL, lease_until = 0 WHERE id = ?1 AND lease = ?2";
const RELEASE: &str =
    "UPDATE _workflows SET lease = NULL, lease_until = 0, crashes = 0,
    last_error = CASE status WHEN 'running' THEN NULL ELSE last_error END WHERE id = ?1 AND lease = ?2";
const RETRY: &str = "UPDATE _workflows SET lease = NULL, lease_until = 0, wake_at = ?3,
    last_error = CASE status WHEN 'running' THEN ?4 ELSE last_error END
    WHERE id = ?1 AND lease = ?2";

#[async_trait::async_trait]
impl WorkflowEngine for LocalEngine {
    fn start_raw(&self, kind: &str, id: &str, input: &str) -> Result<(), WorkflowError> {
        self.db.blocking_writer()?.execute(
            "INSERT OR IGNORE INTO _workflows (id, kind, input) VALUES (?1, ?2, ?3)",
            rusqlite::params![id, kind, input],
        )?;
        Ok(())
    }

    fn signal_raw(&self, id: &str, name: &str, payload: &str) -> Result<(), WorkflowError> {
        let mut connection = self.db.blocking_writer()?;
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO _workflow_signals (workflow, name, payload) VALUES (?1, ?2, ?3)",
            rusqlite::params![id, name, payload],
        )?;
        transaction.execute("UPDATE _workflows SET wake_at = 0 WHERE id = ?1", [id])?;
        transaction.commit()?;
        Ok(())
    }

    fn status(&self, id: &str) -> Result<Option<Status>, WorkflowError> {
        let row = self.db.get()?.query_row(
            "SELECT status, output, last_error FROM _workflows WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        );
        let (status, output, last_error) = match row {
            Ok(row) => row,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        Ok(Some({
            let output = output.unwrap_or_default();
            match status.as_str() {
                "completed" => Status::Completed(output),
                "failed" => Status::Failed(output),
                "parked" | "parked-undoing" => Status::Parked(output),
                "compensating" => Status::Compensating(match last_error {
                    Some(error) => format!("{output}; compensation {error}"),
                    None => output,
                }),
                _ => Status::Running,
            }
        }))
    }

    async fn run_until_idle(&self) {
        let now = as_i64(self.now());
        let runnable: Result<Vec<(String, String, String)>, DbError> = (|| {
            let connection = self.db.get()?;
            let mut statement = connection.prepare(
                "SELECT id, kind, input FROM _workflows
                 WHERE status IN ('running', 'compensating') AND wake_at <= ?1 AND lease_until <= ?1",
            )?;
            let rows =
                statement.query_map([now], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })();
        let runnable = match runnable {
            Ok(runnable) => runnable,
            Err(error) => {
                rustnative_core::log::error(&format!("rustnative-durable: workflows: {error}"));
                return;
            }
        };
        for (id, kind, input) in runnable {
            // A database error interrupts this execution's run; its lease
            // expires and a later tick runs it again.
            if let Err(error) = self.run_one(id, kind, input).await {
                rustnative_core::log::error(&format!("rustnative-durable: workflows: {error}"));
            }
        }
        if let Err(error) = self.prune() {
            rustnative_core::log::error(&format!("rustnative-durable: workflows: {error}"));
        }
    }
}
