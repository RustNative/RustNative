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
//! holding that lease, so of two runners (two server instances, or a timer
//! beside a "run now" call) only one records a step or an undo, and a runner
//! that lost its lease stops with
//! [`WorkflowError::Interrupted`] instead of failing the execution. A
//! runner that died leaves a lease that expires, and the next runner
//! carries on from the journal. The work of a step or an undo that was not
//! recorded runs again, and where a runner stood still (the machine slept, a
//! virtual machine was paused), the two may overlap for a moment when it
//! wakes. No lease can rule that out: pass on the idempotency key.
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
//! **With the application's own rows.** [`LocalEngine::start_in`] starts an
//! execution in a transaction the application began on the same database.
//!
//! **Journal versions.** The journal is in format 2 (`_formats`), and
//! [`LocalEngine::new`] refuses another: a version 1 journal (before leases)
//! is left as it is.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::clock::{WallClock, ms};
use crate::supervise::unwound;
use rusqlite::OptionalExtension as _;
use rusqlite::types::Value;
use rustnative_core::AppError;
use rustnative_core::panic::catch_async;
use rustnative_server::RequestScope;
use rustnative_server::db::{
    Db, DbError, OwnTables, again_while_locked, still_open, transaction_while_locked,
};
use rustnative_server::jobs::{Jobs, heartbeat_until};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::time::Instant;

/// Why a workflow did not finish (yet).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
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
    /// It failed (after compensation), with the step's own error. A replay
    /// has only what that error said, so a workflow that handles a failed
    /// step may ask what the error says, never which type it is: the replay
    /// would take another branch.
    Failed(AppError),
    /// This run stopped without an outcome: another runner holds the
    /// execution, or the journal could not be read or written. Nothing is
    /// recorded as the execution's outcome; it runs again later.
    Interrupted(AppError),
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

impl std::error::Error for WorkflowError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Failed(error) | Self::Interrupted(error) => Some(error.as_error()),
            // Not the error of JSON, which quotes the value.
            Self::Unreadable(_) | Self::Suspended | Self::Divergence { .. } => None,
        }
    }
}

/// A database error is the journal's, not the workflow's: the run is
/// interrupted and retried, never failed and compensated.
impl From<DbError> for WorkflowError {
    fn from(error: DbError) -> Self {
        Self::Interrupted(error.into())
    }
}

impl From<rusqlite::Error> for WorkflowError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Interrupted(error.into())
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
    Box<dyn FnOnce(String) -> Pin<Box<dyn Future<Output = Result<(), AppError>> + Send>> + Send>;

/// Everything a workflow may touch.
pub struct WorkflowContext {
    db: Db,
    id: String,
    lease: String,
    position: u64,
    compensations: Vec<(String, Compensation)>,
    clock: WallClock,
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

/// What `look` reads for a run. An error is asked for again where a thread may
/// wait, for a lock in memory may be gone by then ([`again_while_locked`]); it
/// would end the run. The first look is made here: a replay is many of them.
async fn read<T, F>(db: &Db, look: F) -> Result<T, DbError>
where
    T: Send + 'static,
    F: Fn(&rusqlite::Connection) -> Result<T, DbError> + Send + 'static,
{
    match db.get().and_then(|connection| look(&connection)) {
        Err(DbError::Sqlite(_)) => {
            db.run(move |connection| again_while_locked(|| look(connection))).await
        }
        read => read,
    }
}

async fn recorded(db: &Db, id: &str, position: u64) -> Result<Option<Entry>, DbError> {
    let id = id.to_owned();
    let entry =
        "SELECT name, result, ok FROM _workflow_steps WHERE workflow = ?1 AND position = ?2";
    let look = move |connection: &rusqlite::Connection| {
        let entry = connection.query_row(entry, rusqlite::params![id, as_i64(position)], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        });
        Ok(entry.optional()?)
    };
    read(db, look).await
}

const NOT_HELD: &str = "another runner holds this execution";

/// A step about to be recorded: owned, since the database's own thread
/// writes it.
struct Step {
    workflow: String,
    lease: String,
    position: u64,
    name: String,
}

impl Step {
    /// Records the step, if this runner still holds the execution's lease. A
    /// position already recorded means another runner recorded it. An error of
    /// the database is told apart from those two: that may be tried again.
    fn record(
        &self,
        connection: &rusqlite::Connection,
        result: &str,
        ok: bool,
    ) -> Result<Result<(), WorkflowError>, DbError> {
        let Self { workflow, lease, position, name } = self;
        let written = connection.execute(
            "INSERT INTO _workflow_steps (workflow, position, name, result, ok)
         SELECT ?1, ?2, ?3, ?4, ?5 WHERE EXISTS (SELECT 1 FROM _workflows WHERE id = ?1 AND lease = ?6)",
            rusqlite::params![workflow, as_i64(*position), name, result, ok, lease],
        );
        let why = match written {
            Ok(1) => return Ok(Ok(())),
            Ok(_) => NOT_HELD.into(),
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                format!("another runner recorded step {position}").into()
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Err(WorkflowError::Interrupted(why)))
    }

    /// The encoded answer of its work.
    fn encoded<T: Serialize>(&self, value: &T) -> Result<String, WorkflowError> {
        encode(value, || format!("the result of step {}, `{}`", self.position, self.name))
    }
}

/// Runs `work` in a transaction on the database's own thread, in its turn:
/// committed if it succeeds, else nothing of it is. The whole of it is tried
/// again while a table is locked in memory: the run would be over, and what a
/// step did would be done once more.
async fn in_transaction<T, F>(db: &Db, work: F) -> Result<T, WorkflowError>
where
    T: Send + 'static,
    F: Fn(&rusqlite::Transaction<'_>) -> Result<Result<T, WorkflowError>, DbError> + Send + 'static,
{
    db.write(move |connection| {
        again_while_locked(|| {
            let transaction =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let done = work(&transaction)?;
            if done.is_ok() {
                transaction.commit()?;
            }
            Ok(done)
        })
    })
    .await?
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

/// What ends the run when a step was begun and did not end: the workflow
/// dropped it. Nobody knows then whether it was done, or recorded, so it is
/// not a failure to undo the other steps for (`L9-F52`).
fn unfinished(position: u64, name: &str) -> WorkflowError {
    let why = format!(
        "step {position}, `{name}`, was stopped before it ended, so whether it was done is unknown"
    );
    WorkflowError::Interrupted(why.into())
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

    async fn next(&mut self, name: &str) -> Result<(u64, Option<(String, bool)>), WorkflowError> {
        self.going_on()?;
        self.position += 1;
        // It may wait for a lock, and be dropped there.
        self.over = Some(unfinished(self.position, name));
        let entry = recorded(&self.db, &self.id, self.position).await;
        self.over = None;
        match entry? {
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
    async fn at_its_end(&mut self) -> Result<(), WorkflowError> {
        let next =
            "SELECT position, name FROM _workflow_steps WHERE workflow = ?1 AND position > ?2
             ORDER BY position LIMIT 1";
        let (id, end) = (self.id.clone(), as_i64(self.position));
        let look = move |connection: &rusqlite::Connection| {
            let next = connection.query_row(next, rusqlite::params![id, end], |row| {
                Ok((row.get::<_, i64>(0)?, row.get(1)?))
            });
            Ok(next.optional()?)
        };
        match read(&self.db, look).await? {
            Some((position, recorded)) => Err(WorkflowError::Divergence {
                position: position.unsigned_abs(),
                recorded,
                requested: "the end".into(),
            }),
            None => Ok(()),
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
            Err(WorkflowError::Failed(result.into()))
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
        Fut: Future<Output = Result<T, AppError>>,
    {
        let result = self.run_step(name, work).await;
        self.noted(result)
    }

    async fn run_step<T, F, Fut>(&mut self, name: &str, work: F) -> Result<T, WorkflowError>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        let (position, entry) = self.next(name).await?;
        if let Some(entry) = entry {
            return self.replayed(name, entry);
        }
        let step = self.begin(position, name);
        let ended = work(format!("{}:{position}", self.id)).await;
        let (text, answer) = match ended {
            Ok(value) => (step.encoded(&value), Ok(value)),
            Err(error) => (Ok(error.to_string()), Err(WorkflowError::Failed(error))),
        };
        let ok = answer.is_ok();
        let recorded = match text {
            Ok(text) => {
                let record = move |transaction: &rusqlite::Transaction<'_>| {
                    step.record(transaction, &text, ok)
                };
                in_transaction(&self.db, record).await
            }
            Err(error) => Err(error),
        };
        self.over = None;
        recorded.and(answer)
    }

    /// The step at `position`, noted as begun: until `over` is cleared, a
    /// workflow that drops the future it is in comes back to no other place.
    fn begin(&mut self, position: u64, name: &str) -> Step {
        self.over = Some(unfinished(position, name));
        Step {
            workflow: self.id.clone(),
            lease: self.lease.clone(),
            position,
            name: name.to_owned(),
        }
    }

    /// Runs `work` in a database transaction together with its journal
    /// entry. The effect and the record commit together or not at all, so
    /// the step happens exactly once, whatever the process does.
    ///
    /// `work` runs on the database's own thread, in its turn among the
    /// writers, so it owns what it uses: clone what the workflow needs
    /// afterwards. It runs once, and is not tried again: a statement of it
    /// that meets a locked table in a database in memory
    /// ([`Db::memory`]) fails, and the step with it if `work` says so.
    ///
    /// # Errors
    ///
    /// `work` failed (nothing of it is committed; the failure is recorded),
    /// or the run is over, as for [`Self::step`]; so it is if `work` panics, or
    /// succeeds though its transaction is over: SQLite rolls one back by
    /// itself on some errors (a full disk), so pass on the errors of its
    /// statements. The step is not recorded then, and runs again. `work` is
    /// not to end the transaction itself.
    pub async fn transactional_step<T, F>(
        &mut self,
        name: &str,
        work: F,
    ) -> Result<T, WorkflowError>
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, AppError> + Send + 'static,
    {
        let result = self.run_transactional(name, work).await;
        self.noted(result)
    }

    async fn run_transactional<T, F>(&mut self, name: &str, work: F) -> Result<T, WorkflowError>
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, AppError> + Send + 'static,
    {
        let (position, entry) = self.next(name).await?;
        if let Some(entry) = entry {
            return self.replayed(name, entry);
        }
        let step = self.begin(position, name);
        let ran = self.db.write(move |connection| {
            let connection = &*connection;
            // Immediate: `work` may read before it writes, and would then fail
            // at once if another process wrote in between.
            let transaction = again_while_locked(|| {
                let immediate = rusqlite::TransactionBehavior::Immediate;
                Ok(rusqlite::Transaction::new_unchecked(connection, immediate)?)
            })?;
            // What is tried again is what stands around `work`, which can run
            // only once: a statement that a lock refused undoes no other.
            let record = |text: &str, ok| again_while_locked(|| step.record(connection, text, ok));
            Ok(match work(&transaction) {
                Ok(value) => match step.encoded(&value) {
                    Ok(text) => {
                        // Alone, the record would say that what is gone was done.
                        still_open(&transaction)?;
                        let recorded = record(&text, true)?;
                        if recorded.is_ok() {
                            transaction.commit()?;
                        }
                        recorded.map(|()| value)
                    }
                    Err(error) => Err(error),
                },
                Err(error) => {
                    // Unless the error it met has done that already.
                    transaction.finish()?;
                    record(&error.to_string(), false)?.and(Err(WorkflowError::Failed(error)))
                }
            })
        });
        let ran = ran.await;
        self.over = None;
        ran?
    }

    /// Runs a compensation once it succeeds: only a success is recorded,
    /// so a failed compensation runs again on the next attempt.
    async fn compensation(&mut self, name: &str, undo: Compensation) -> Result<(), WorkflowError> {
        let step = format!("compensate:{name}");
        let (position, entry) = self.next(&step).await?;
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
            Err(payload) => Some(unwound(&*payload, "it panicked").into()),
        };
        if let Some(error) = failure {
            return Err(WorkflowError::Failed(format!("`{name}`: {error}").into()));
        }
        let step = self.begin(position, &step);
        let recorded =
            in_transaction(&self.db, move |transaction| step.record(transaction, "null", true));
        let recorded = recorded.await;
        self.over = None;
        recorded
    }

    /// Registers how to undo the step just completed. If the workflow fails,
    /// compensations run newest first, each until it succeeds once. `undo`
    /// gets an idempotency key as [`Self::step`]'s work does: one that
    /// failed, or whose runner stopped before the record, runs again with
    /// the same key.
    pub fn compensate<F, Fut>(&mut self, name: &str, undo: F)
    where
        F: FnOnce(String) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), AppError>> + Send + 'static,
    {
        self.compensations.push((name.to_owned(), Box::new(move |key| Box::pin(undo(key)))));
    }

    /// The time in milliseconds when the execution first comes here,
    /// recorded so it is the same on every replay.
    ///
    /// # Errors
    ///
    /// The journal disagrees.
    pub async fn now(&mut self) -> Result<u64, WorkflowError> {
        // Read here, not when the run began: the steps before this one may
        // have taken long.
        let clock = self.clock.clone();
        self.step("now", |_| async move { Ok(clock.now()) }).await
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

    /// Waits `duration` from when the execution first comes here, durably.
    /// The wake time is recorded, so after a restart the workflow waits only
    /// for the time that is left.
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
        let (clock, length) = (self.clock.clone(), ms(duration));
        let wake: u64 =
            self.step("sleep", |_| async move { Ok(clock.now().saturating_add(length)) }).await?;
        if self.clock.now() < wake {
            let (id, lease) = (self.id.clone(), self.lease.clone());
            let waits = "UPDATE _workflows SET wake_at = ?3 WHERE id = ?1 AND lease = ?2";
            self.over = Some(unfinished(self.position, "sleep"));
            let written = self.db.write(move |connection| {
                again_while_locked(|| {
                    Ok(connection.execute(waits, rusqlite::params![id, lease, as_i64(wake)])?)
                })
            });
            let written = written.await;
            self.over = None;
            let written = written?;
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
    pub async fn signal<T: Serialize + DeserializeOwned + Send + 'static>(
        &mut self,
        name: &str,
    ) -> Result<T, WorkflowError> {
        let result = self.receive(name).await;
        self.noted(result)
    }

    async fn receive<T>(&mut self, name: &str) -> Result<T, WorkflowError>
    where
        T: DeserializeOwned + Send + 'static,
    {
        let step = format!("signal:{name}");
        let (position, entry) = self.next(&step).await?;
        if let Some(entry) = entry {
            return self.replayed(&step, entry);
        }
        let (step, name) = (self.begin(position, &step), name.to_owned());
        // One transaction, so a signal sent meanwhile either is seen here or
        // makes the execution due after this one has it wait.
        let received = in_transaction(&self.db, move |transaction| {
            let found = transaction.query_row(
                "SELECT rowid, payload FROM _workflow_signals WHERE workflow = ?1 AND name = ?2 ORDER BY rowid LIMIT 1",
                [&step.workflow, &name],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            );
            let Some((rowid, payload)) = found.optional()? else {
                let waits = transaction.execute(
                    "UPDATE _workflows SET wake_at = ?3 WHERE id = ?1 AND lease = ?2",
                    rusqlite::params![step.workflow, step.lease, FOR_A_SIGNAL],
                )?;
                return Ok(if waits == 0 {
                    Err(WorkflowError::Interrupted(NOT_HELD.into()))
                } else {
                    Ok(None)
                });
            };
            let value = match decode(&payload, || format!("the signal `{name}`")) {
                Ok(value) => value,
                Err(error) => return Ok(Err(error)),
            };
            transaction.execute("DELETE FROM _workflow_signals WHERE rowid = ?1", [rowid])?;
            Ok(step.record(transaction, &payload, true)?.map(|()| Some(value)))
        });
        let received = received.await;
        self.over = None;
        received?.ok_or(WorkflowError::Suspended)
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
    pub async fn version(
        &mut self,
        change: &str,
        oldest: u32,
        newest: u32,
    ) -> Result<u32, WorkflowError> {
        let result = self.choose_version(change, oldest, newest).await;
        self.noted(result)
    }

    async fn choose_version(
        &mut self,
        change: &str,
        oldest: u32,
        newest: u32,
    ) -> Result<u32, WorkflowError> {
        self.going_on()?;
        let begun = unfinished(self.position, &format!("version:{change}"));
        self.over = Some(begun.clone());
        let known = self.known_version(change).await;
        self.over = None;
        let version = match known? {
            (Some(version), _) => return Ok(version),
            // It ran this code before the change existed. So did one that
            // failed and is being undone, though nothing may be recorded
            // behind its failure.
            (None, later) if later || self.undoing => oldest,
            (None, _) => newest,
        };
        let (id, lease, marker) = (self.id.clone(), self.lease.clone(), change.to_owned());
        self.over = Some(begun);
        let written = self.db.write(move |connection| {
            again_while_locked(|| {
                Ok(connection.execute(
                    "INSERT OR IGNORE INTO _workflow_versions (workflow, change, version)
             SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM _workflows WHERE id = ?1 AND lease = ?4)",
                    rusqlite::params![id, marker, version, lease],
                )?)
            })
        });
        let written = written.await;
        self.over = None;
        if written? == 0 {
            return Err(WorkflowError::Interrupted(NOT_HELD.into()));
        }
        Ok(version)
    }

    /// The version recorded for `change`; without one, whether steps are
    /// recorded beyond this point.
    async fn known_version(&mut self, change: &str) -> Result<(Option<u32>, bool), DbError> {
        let version = "SELECT version FROM _workflow_versions WHERE workflow = ?1 AND change = ?2";
        let later = "SELECT COUNT(*) FROM _workflow_steps WHERE workflow = ?1 AND position > ?2";
        let (id, change, here) = (self.id.clone(), change.to_owned(), as_i64(self.position));
        let look = move |connection: &rusqlite::Connection| {
            let version =
                connection.query_row(version, [&id, &change], |row| row.get(0)).optional()?;
            if version.is_some() {
                return Ok((version, false));
            }
            let later: i64 =
                connection.query_row(later, rusqlite::params![id, here], |row| row.get(0))?;
            Ok((None, later > 0))
        };
        read(&self.db, look).await
    }
}

type Outcome = (WorkflowContext, Result<String, WorkflowError>);
type Erased = Arc<
    dyn Fn(WorkflowContext, String) -> Pin<Box<dyn Future<Output = Outcome> + Send>> + Send + Sync,
>;

/// An execution that this runner holds.
struct Claimed {
    lease: String,
    /// When the claim was written: the lease counts from here, however long
    /// the write took.
    began: Instant,
    /// How many runs it has had without an outcome, with this one.
    attempt: u32,
    /// Whether its steps are being undone.
    undoing: bool,
}

/// Where an execution is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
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

/// What became of a signal.
#[must_use = "a refused signal is not kept: start the execution first, then signal it"]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signalled {
    /// The execution has it, and gets it when it waits for it.
    Taken,
    /// Nobody has it: there is no such execution (yet), it finished, or it
    /// is being undone.
    Refused,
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
    async fn start_raw(&self, kind: &str, id: &str, input: &str) -> Result<(), WorkflowError>;

    /// Delivers signal `name` to execution `id`, if there is one that can
    /// still take it; if not, the signal is not kept.
    ///
    /// # Errors
    ///
    /// The engine refused.
    async fn signal_raw(
        &self,
        id: &str,
        name: &str,
        payload: &str,
    ) -> Result<Signalled, WorkflowError>;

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
    /// The kinds that wait here and are not registered, each said once.
    unknown: Arc<Mutex<BTreeSet<String>>>,
}

/// The journal's tables.
const TABLES: OwnTables = OwnTables {
    name: "workflows",
    format: 2,
    create: "CREATE TABLE IF NOT EXISTS _workflows (
            id TEXT PRIMARY KEY, kind TEXT NOT NULL, input TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'running', output TEXT, wake_at INTEGER NOT NULL DEFAULT 0,
            lease TEXT, lease_until INTEGER NOT NULL DEFAULT 0, crashes INTEGER NOT NULL DEFAULT 0,
            retries INTEGER NOT NULL DEFAULT 0, last_error TEXT, finished_at INTEGER
        );
        CREATE TABLE IF NOT EXISTS _workflow_steps (
            workflow TEXT NOT NULL, position INTEGER NOT NULL, name TEXT NOT NULL, result TEXT NOT NULL,
            ok INTEGER NOT NULL DEFAULT 1,
            PRIMARY KEY (workflow, position)
        );
        CREATE TABLE IF NOT EXISTS _workflow_signals (workflow TEXT NOT NULL, name TEXT NOT NULL, payload TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS _workflow_versions (
            workflow TEXT NOT NULL, change TEXT NOT NULL, version INTEGER NOT NULL, PRIMARY KEY (workflow, change)
        );
        CREATE INDEX IF NOT EXISTS _workflows_due ON _workflows (wake_at)
            WHERE status IN ('running', 'compensating');
        CREATE INDEX IF NOT EXISTS _workflows_finished ON _workflows (finished_at)
            WHERE status IN ('completed', 'failed');
        CREATE INDEX IF NOT EXISTS _workflow_signals_by ON _workflow_signals (workflow, name);",
    // Without them, steps that took effect would run again.
    deleted: None,
};

fn insert(
    connection: &rusqlite::Connection,
    kind: &str,
    id: &str,
    input: &str,
) -> rusqlite::Result<usize> {
    // A version that stored signals for nobody may have left some.
    connection.execute(
        "DELETE FROM _workflow_signals
         WHERE workflow = ?1 AND NOT EXISTS (SELECT 1 FROM _workflows WHERE id = ?1)",
        [id],
    )?;
    connection.execute(
        "INSERT OR IGNORE INTO _workflows (id, kind, input) VALUES (?1, ?2, ?3)",
        [id, kind, input],
    )
}

impl LocalEngine {
    /// An engine journaling in `db`. Call it once, at the start: it waits
    /// for its turn to write on the calling thread.
    ///
    /// # Errors
    ///
    /// The journal's tables cannot be created, or are in another format
    /// ([`DbError::Refused`]; nothing was changed).
    pub fn new(db: Db) -> Result<Self, DbError> {
        {
            let mut connection = db.blocking_writer()?;
            let transaction =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            TABLES.open(&transaction)?;
            transaction.commit()?;
        }
        Ok(Self {
            db,
            workflows: HashMap::new(),
            clock: WallClock::SYSTEM,
            lease: Duration::from_secs(60),
            crash_limit: 5,
            retain: Duration::from_hours(720),
            unknown: Arc::default(),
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

    /// Starts execution `id` of `W`; one that is there already goes on as it
    /// is. A start dropped before its turn to write starts nothing.
    ///
    /// # Errors
    ///
    /// The engine refused.
    pub async fn start<W: Workflow>(
        &self,
        id: &str,
        input: &W::Input,
    ) -> Result<(), WorkflowError> {
        self.start_raw(W::KIND, id, &encode(input, || "the input".into())?).await
    }

    /// [`Self::start`] in the caller's own `transaction`, on this engine's
    /// database: the execution starts with what else the transaction
    /// writes, or not at all, and nothing runs it before the commit.
    ///
    /// # Errors
    ///
    /// As [`Self::start`], or `transaction` is over already: SQLite rolled it
    /// back at an error that was not passed on.
    pub fn start_in<W: Workflow>(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        id: &str,
        input: &W::Input,
    ) -> Result<(), WorkflowError> {
        still_open(transaction)?;
        insert(transaction, W::KIND, id, &encode(input, || "the input".into())?)?;
        Ok(())
    }

    /// Sends signal `name` with `payload` to execution `id`, which has to
    /// have been started: [`Signalled::Refused`], and nothing is kept, when
    /// there is no such execution or it takes no more signals (it finished,
    /// or is being undone). One that is parked gets it once it is resumed.
    ///
    /// # Errors
    ///
    /// The engine refused.
    pub fn signal<T: Serialize>(
        &self,
        id: &str,
        name: &str,
        payload: &T,
    ) -> impl Future<Output = Result<Signalled, WorkflowError>> + Send {
        // Encoded at once: the payload need not be shared among threads.
        let payload = encode(payload, || format!("the signal `{name}`"));
        async move { self.signal_raw(id, name, &payload?).await }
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
    pub async fn resume(&self, id: &str) -> Result<bool, WorkflowError> {
        // One parked by a version that did not note the undoing counted its
        // failed compensations.
        let again = "UPDATE _workflows SET
                status = CASE WHEN status = 'parked-undoing' OR retries > 0
                    THEN 'compensating' ELSE 'running' END,
                output = NULL, crashes = 0, retries = 0, last_error = NULL, wake_at = 0
             WHERE id = ?1 AND status IN ('parked', 'parked-undoing')";
        let id = id.to_owned();
        Ok(self.db.write(move |connection| Ok(connection.execute(again, [id])? == 1)).await?)
    }

    fn now(&self) -> u64 {
        self.clock.now()
    }

    /// Claims `id` with a fresh lease, counting the attempt before it runs.
    /// `None` if another runner holds it or it is not due.
    async fn claim(&self, id: &str) -> Result<Option<Claimed>, DbError> {
        let (id, length, clock) = (id.to_owned(), ms(self.lease), self.clock.clone());
        let claim = move |transaction: &rusqlite::Transaction<'_>| {
            let lease = rustnative_server::random_token(16);
            // Read once it may write (U51 D2): the wait for that, behind this
            // process's writers and other ones', would come off the lease.
            // What the write takes itself does.
            let (began, now) = (Instant::now(), clock.now());
            let claimed = transaction.execute(
                "UPDATE _workflows SET lease = ?2, lease_until = ?4, crashes = crashes + 1
             WHERE id = ?1 AND status IN ('running', 'compensating') AND wake_at <= ?3 AND lease_until <= ?3",
                rusqlite::params![id, lease, as_i64(now), as_i64(now.saturating_add(length))],
            )?;
            if claimed == 0 {
                return Ok(None);
            }
            let (attempt, undoing) = transaction.query_row(
                "SELECT crashes, status = 'compensating' FROM _workflows WHERE id = ?1",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok(Some(Claimed { lease, began, attempt, undoing }))
        };
        let claim = move |connection: &mut rusqlite::Connection| {
            transaction_while_locked(connection, &claim)
        };
        self.db.write(claim).await
    }

    /// A status change, if the runner still holds the lease: one of the
    /// statements below, with its parameters from `?3` on.
    async fn settle<const N: usize>(
        &self,
        (id, lease): (&str, &str),
        sql: &'static str,
        values: [Value; N],
    ) -> Result<bool, DbError> {
        let mut all = vec![Value::from(id.to_owned()), Value::from(lease.to_owned())];
        all.extend(values);
        self.db
            .write(move |connection| {
                again_while_locked(|| {
                    Ok(connection.execute(sql, rusqlite::params_from_iter(&all))? == 1)
                })
            })
            .await
    }

    /// The one value that `sql` reads of execution `id`.
    async fn of_execution<T: rusqlite::types::FromSql + Send + 'static>(
        &self,
        id: &str,
        sql: &'static str,
    ) -> Result<T, DbError> {
        let id = id.to_owned();
        let read = move |connection: &mut rusqlite::Connection| {
            again_while_locked(|| Ok(connection.query_row(sql, [&id], |row| row.get(0))?))
        };
        self.db.run(read).await
    }

    async fn run_one(&self, id: String, kind: String, input: String) -> Result<(), DbError> {
        let Some(workflow) = self.workflows.get(kind.as_str()) else {
            // It may be another server's, newer or older. If it is nobody's,
            // this is the one place that can say so.
            let mut unknown = self.unknown.lock().unwrap_or_else(PoisonError::into_inner);
            if !unknown.contains(&kind) {
                rustnative_core::log::error(&format!(
                    "rustnative-durable: workflows: `{kind}` is not registered here: its executions wait for a server that has it"
                ));
                unknown.insert(kind);
            }
            return Ok(());
        };
        let Some(claimed) = self.claim(&id).await? else { return Ok(()) };
        self.run_claimed(workflow, id, input, claimed).await
    }

    /// Runs a claimed execution for as long as its lease holds, and stores how
    /// the run ended.
    async fn run_claimed(
        &self,
        workflow: &Erased,
        id: String,
        input: String,
        Claimed { lease, began, attempt, undoing }: Claimed,
    ) -> Result<(), DbError> {
        let held = (id.as_str(), lease.as_str());
        if attempt > self.crash_limit {
            let last = "SELECT last_error FROM _workflows WHERE id = ?1";
            let noted: Option<String> = self.of_execution(&id, last).await?;
            let noted =
                noted.map_or_else(String::new, |why| format!("; the last reason noted: {why}"));
            let why = format!("it stopped without an outcome in {} runs{noted}", attempt - 1);
            self.settle(held, PARK, [why.into()]).await?;
            return Ok(());
        }
        let context = WorkflowContext {
            db: self.db.clone(),
            id: id.clone(),
            lease: lease.clone(),
            position: 0,
            compensations: Vec::new(),
            clock: self.clock.clone(),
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
                result = context.at_its_end().await.and(result);
            }
            match result {
                Err(WorkflowError::Failed(error)) => {
                    self.compensate(&mut context, &error.to_string(), attempt).await.map(|()| None)
                }
                result => Ok(Some(result)),
            }
        };
        let ended = heartbeat_until(run, self.lease, began + self.lease, renew).await;
        let retry = Value::from(as_i64(self.now().saturating_add(ms(Jobs::backoff(attempt)))));
        // The lease could not be renewed in time: the run was stopped, and
        // whoever holds the execution now decides it (the retry below is
        // compare-and-set on this runner's lease).
        let Ok((ended, _)) = ended else {
            rustnative_core::log::error(&format!(
                "rustnative-durable: workflows: {id}: the lease ran out before it could be renewed; stopped its run"
            ));
            let why = "the lease ran out before it could be renewed";
            self.settle(held, RETRY, [retry, why.to_owned().into()]).await?;
            return Ok(());
        };
        match ended? {
            // Undone, and its status written.
            None => {}
            Some(Ok(output)) => {
                // When it ended, not when it was claimed: its journal is
                // kept from here.
                let now = as_i64(self.now());
                if !self.settle(held, COMPLETE, [output.into(), now.into()]).await? {
                    let why = "its replay finished after it had failed".to_owned();
                    self.settle(held, PARK, [why.into()]).await?;
                }
            }
            Some(Err(WorkflowError::Suspended)) => {
                self.settle(held, RELEASE, []).await?;
            }
            Some(Err(
                error @ (WorkflowError::Divergence { .. } | WorkflowError::Unreadable(_)),
            )) => {
                self.settle(held, PARK, [error.to_string().into()]).await?;
            }
            // Interrupted, or it panicked (a failure was undone above). The
            // attempt stays counted: an execution that keeps stopping its
            // runner is parked at the limit instead of looping.
            Some(Err(error @ (WorkflowError::Interrupted(_) | WorkflowError::Failed(_)))) => {
                rustnative_core::log::error(&format!(
                    "rustnative-durable: workflows: {id}: {error}; it runs again later"
                ));
                self.settle(held, RETRY, [retry, error.to_string().into()]).await?;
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
        let held = (id.as_str(), lease.as_str());
        if !self.settle(held, COMPENSATING, [error.to_owned().into()]).await? {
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
                    let retries = "SELECT retries FROM _workflows WHERE id = ?1";
                    let retries: u32 = self.of_execution(&id, retries).await?;
                    // Bounded: after the limit a person decides (`resume`
                    // runs the compensations again).
                    if retries + 1 >= self.crash_limit {
                        let parked = format!(
                            "{error}; compensation {why}, on each of {} attempts",
                            retries + 1
                        );
                        self.settle(held, PARK, [parked.into()]).await?;
                        return Ok(());
                    }
                    let wake = self.now().saturating_add(ms(Jobs::backoff(retries + 1)));
                    let wake = as_i64(wake);
                    self.settle(held, COMPENSATION_FAILED, [why.to_string().into(), wake.into()])
                        .await?;
                    return Ok(());
                }
                Err(fault) => return self.undo_stopped(held, &fault, attempt).await,
            }
        }
        if let Err(fault) = context.at_its_end().await {
            return self.undo_stopped(held, &fault, attempt).await;
        }
        let now = as_i64(self.now());
        self.settle(held, FAIL, [error.to_owned().into(), now.into()]).await?;
        Ok(())
    }

    /// Leaves an execution that `fault` stopped while it was undone: parked
    /// if its code does not fit its journal, else (the lease was lost, or
    /// the journal failed) to be tried again.
    async fn undo_stopped(
        &self,
        held: (&str, &str),
        fault: &WorkflowError,
        attempt: u32,
    ) -> Result<(), DbError> {
        if matches!(fault, WorkflowError::Divergence { .. } | WorkflowError::Unreadable(_)) {
            self.settle(held, PARK, [fault.to_string().into()]).await?;
        } else {
            let wake = self.now().saturating_add(ms(Jobs::backoff(attempt)));
            self.settle(held, RETRY, [as_i64(wake).into(), fault.to_string().into()]).await?;
        }
        Ok(())
    }

    async fn prune(&self) -> Result<(), DbError> {
        let before = as_i64(self.now().saturating_sub(ms(self.retain)));
        let expired = "SELECT EXISTS (SELECT 1 FROM _workflows
             WHERE status IN ('completed', 'failed') AND finished_at < ?1)";
        let look = move |connection: &mut rusqlite::Connection| {
            again_while_locked(|| {
                Ok(connection.query_row(expired, [before], |row| row.get::<_, bool>(0))?)
            })
        };
        if !self.db.run(look).await? {
            return Ok(());
        }
        let delete = move |transaction: &rusqlite::Transaction<'_>| {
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
            Ok(())
        };
        let delete = move |connection: &mut rusqlite::Connection| {
            transaction_while_locked(connection, delete)
        };
        self.db.write(delete).await
    }
}

/// The `wake_at` of an execution that waits for a signal and for no time.
const FOR_A_SIGNAL: i64 = i64::MAX;

// The status changes. Each holds only while the runner holds the lease
// (`?1` the id, `?2` the lease).
const COMPLETE: &str = "UPDATE _workflows SET status = 'completed', output = ?3, finished_at = ?4,
    last_error = NULL, lease = NULL, lease_until = 0, crashes = 0 WHERE id = ?1 AND lease = ?2 AND status = 'running'";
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
    async fn start_raw(&self, kind: &str, id: &str, input: &str) -> Result<(), WorkflowError> {
        let (kind, id, input) = (kind.to_owned(), id.to_owned(), input.to_owned());
        let start = move |connection: &mut rusqlite::Connection| {
            insert(connection, &kind, &id, &input)?;
            Ok(())
        };
        Ok(self.db.write(start).await?)
    }

    async fn signal_raw(
        &self,
        id: &str,
        name: &str,
        payload: &str,
    ) -> Result<Signalled, WorkflowError> {
        let (id, name, payload) = (id.to_owned(), name.to_owned(), payload.to_owned());
        let send = move |transaction: &rusqlite::Transaction<'_>| {
            let sent = transaction.execute(
                "INSERT INTO _workflow_signals (workflow, name, payload) SELECT ?1, ?2, ?3
                 WHERE EXISTS (SELECT 1 FROM _workflows WHERE id = ?1 AND status IN ('running', 'parked'))",
                [&id, &name, &payload],
            )?;
            // Only what waits for a signal has no time of its own. The rest is
            // not the signal's to change: a sleep, or the wait for the next try
            // of a run or an undo that failed.
            transaction.execute(
                "UPDATE _workflows SET wake_at = 0 WHERE id = ?1 AND wake_at = ?2",
                rusqlite::params![id, FOR_A_SIGNAL],
            )?;
            Ok(if sent == 1 { Signalled::Taken } else { Signalled::Refused })
        };
        Ok(self.db.transaction(&RequestScope::default(), send).await?)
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
        let runnable = self.db.run(move |connection| {
            let runnable = "SELECT id, kind, input FROM _workflows
                 WHERE status IN ('running', 'compensating') AND wake_at <= ?1 AND lease_until <= ?1";
            again_while_locked(|| {
                let mut statement = connection.prepare(runnable)?;
                let rows =
                    statement.query_map([now], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                Ok(rows.collect::<rusqlite::Result<Vec<(String, String, String)>>>()?)
            })
        });
        let runnable = match runnable.await {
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
        if let Err(error) = self.prune().await {
            rustnative_core::log::error(&format!("rustnative-durable: workflows: {error}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Counts its runs, and takes that many seconds.
    struct Takes(Arc<AtomicU32>);

    #[async_trait::async_trait]
    impl Workflow for Takes {
        const KIND: &'static str = "takes";
        type Input = u64;
        type Output = ();

        async fn run(&self, _: &mut WorkflowContext, seconds: u64) -> Result<(), WorkflowError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            Ok(())
        }
    }

    /// An engine with the execution `it`, its clock, and the runs begun.
    async fn engine(name: &str, seconds: u64) -> (LocalEngine, Arc<AtomicU64>, Arc<AtomicU32>) {
        let (clock, begun) = (Arc::new(AtomicU64::new(1_000_000)), Arc::default());
        let engine = LocalEngine::new(Db::memory(name, 2).unwrap())
            .unwrap()
            .with_clock(Arc::clone(&clock))
            .register(Takes(Arc::clone(&begun)));
        engine.start::<Takes>("it", &seconds).await.unwrap();
        (engine, clock, begun)
    }

    /// Claims `it`, and runs it when the claim has taken `late` to come back.
    async fn run_late(engine: &LocalEngine, seconds: u64, late: Duration) {
        let claimed = engine.claim("it").await.unwrap().unwrap();
        tokio::time::advance(late).await;
        let workflow = &engine.workflows["takes"];
        engine.run_claimed(workflow, "it".into(), seconds.to_string(), claimed).await.unwrap();
    }

    // The lease was counted from when the claim had come back, and the table
    // has it from when it was written: with a disk that stalls, another runner
    // had the execution at the same time.
    #[tokio::test(start_paused = true)]
    async fn a_claim_that_comes_back_after_its_lease_begins_no_run() {
        let (engine, clock, begun) = engine("workflow-claim-over", 0).await;
        run_late(&engine, 0, engine.lease).await;
        assert_eq!(begun.load(Ordering::SeqCst), 0, "another runner may have it by now");

        clock.fetch_add(60_000, Ordering::SeqCst);
        engine.run_until_idle().await;
        assert_eq!(begun.load(Ordering::SeqCst), 1, "the next one runs it");
        assert_eq!(engine.status("it").unwrap(), Some(Status::Completed("null".into())));
    }

    #[tokio::test(start_paused = true)]
    async fn a_claim_that_comes_back_late_has_what_is_left_of_its_lease() {
        let (engine, _, begun) = engine("workflow-rest-of-lease", 300).await;
        let refuse = "CREATE TRIGGER refuse BEFORE UPDATE OF lease_until ON _workflows
            WHEN NEW.lease = OLD.lease BEGIN SELECT RAISE(ABORT, 'no renewal'); END";
        engine.db.blocking_writer().unwrap().execute_batch(refuse).unwrap();
        let before = Instant::now();
        run_late(&engine, 300, engine.lease / 2).await;
        assert_eq!(begun.load(Ordering::SeqCst), 1);
        assert!(before.elapsed() < engine.lease, "{:?}", before.elapsed());
    }
}
