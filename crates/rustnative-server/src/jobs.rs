//! Durable background jobs and scheduled work.
//!
//! Jobs live in the database (`_jobs`), so a queue survives a restart.
//! Each enqueue may carry an idempotency key — enqueueing the same key
//! twice is one job. A failed job is retried with exponential backoff, and
//! after its last attempt it is kept as `dead` with its error. Recurring
//! work is a [`Schedule`] (a cron subset, in UTC or a [`Zone`]).
//! [`Jobs::inspect`] answers the inspection protocol's `Jobs` request
//! (Milestone 44).
//!
//! **Several workers.** Workers may share one database (a rolling deploy,
//! a scale-out). A worker claims a job with a lease before running it and
//! renews the lease while the job runs, so normally one worker at a time runs
//! it. A worker that dies leaves a lease that expires, and another
//! worker runs the job again. The attempt is counted at the claim, before
//! the job runs, and a job that panics is a failed attempt: a job that
//! keeps killing its worker is dead after its last attempt, and the jobs
//! behind it still run. A job whose offloaded work was dropped (its executor
//! was shut down) is cancelled, not panicked: like one whose worker
//! stopped, it runs again when its lease expires.
//!
//! **A job may run again after it began.** A worker that dies, or that
//! cannot renew its lease in time, leaves a job half done, and the next run
//! begins it anew. A worker that stood still (the machine slept, a virtual
//! machine was paused) cannot stop itself meanwhile: the next one may have
//! begun, and the two overlap for a moment when the first wakes. No lease can
//! rule that out, so what a job does has to bear a repeat: give the systems it
//! calls a key that is the same in every run, such as one in its payload.
//!
//! **Kinds.** A worker claims only jobs of the kinds it registered, and
//! enqueues only their schedules: in a rolling deploy, an old worker leaves a
//! new kind's jobs, with all their attempts, to the workers that have it. A
//! kind that no worker has waits as `queued`; [`Jobs::run`] names those it
//! does not have when it starts. A claim walks past the due jobs of such
//! kinds, so a great many of them slow it down: remove those of a kind that
//! is gone.
//!
//! **Retention.** A `done` job's row is deleted a week after it finished
//! ([`Jobs::retain`]); its idempotency key can then be used again. `dead`
//! jobs are kept until a person removes them. The claim query's index
//! holds only queued and running jobs, so history does not slow a claim.
//!
//! **With the application's own rows.** [`Jobs::enqueue_in`] writes a job in
//! a transaction the application began on the same database: an order and
//! the job that ships it are stored together, or neither is.
//!
//! **Migrating** (2026-12, breaking): [`Jobs::enqueue`] is async, since it
//! waits its turn among the database's writers. The tables are in format 2
//! (`_formats`), and [`Jobs::new`] refuses another: a queue from before the
//! columns `lease` and `finished_at` is no longer brought up to date.
//!
//! **Migrating** (layer-solidity U14, breaking): `Schedule::parse`
//! returns a [`ScheduleError`]; [`Jobs::every`] and [`Jobs::work_until_idle`]
//! return a `Result`; [`Jobs::enqueue`] refuses a kind that is not
//! registered; `Jobs::new` no longer re-queues running jobs (their leases
//! do). The `_jobs` table has `lease` and `finished_at`.
//! A schedule is now stored under its kind, expression, zone name, and a
//! digest of its payload: on upgrade it starts from the last minute, so a
//! firing in the minute before the upgrade may run once more, and a firing
//! missed while no worker ran for longer than that before the upgrade is
//! skipped, not caught up. The old `_job_schedules` rows are left unused.
//!
//! ```no_run
//! # async fn example(db: rustnative_server::db::Db) {
//! use rustnative_core::AppError;
//! use rustnative_server::jobs::{Job, JobContext, Jobs};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Serialize, Deserialize)]
//! struct SendWelcome { email: String }
//!
//! #[async_trait::async_trait]
//! impl Job for SendWelcome {
//!     const KIND: &'static str = "send-welcome";
//!     async fn run(&self, _: &JobContext) -> Result<(), AppError> { Ok(()) }
//! }
//!
//! let jobs = Jobs::new(db).unwrap().register::<SendWelcome>();
//! let ada = SendWelcome { email: "ada@example.com".into() };
//! jobs.enqueue(&ada, Some("welcome:ada")).await.unwrap();
//! jobs.work_until_idle().await.unwrap();
//! # }
//! ```

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::OptionalExtension as _;
use rustnative_core::AppError;
use rustnative_core::panic::{catch, catch_async, is_cancellation};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::db::{
    Db, DbError, OwnTables, again_while, again_while_locked, is_locked, still_open,
    transaction_while_locked,
};

/// What a job's run can see.
#[derive(Debug, Clone)]
pub struct JobContext {
    /// The database.
    pub db: Db,
    /// Which attempt this is (1 for the first).
    pub attempt: u32,
}

/// A kind of background work.
#[async_trait::async_trait]
pub trait Job: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// Its stable name in the queue.
    const KIND: &'static str;
    /// How many attempts before it is dead.
    const MAX_ATTEMPTS: u32 = 5;

    /// Does the work.
    ///
    /// # Errors
    ///
    /// Why it failed; it is retried. What the error says is kept with the
    /// job ([`JobRecord::last_error`]).
    async fn run(&self, context: &JobContext) -> Result<(), AppError>;
}

type Runner = Arc<
    dyn Fn(String, JobContext) -> Pin<Box<dyn Future<Output = Result<(), AppError>> + Send>>
        + Send
        + Sync,
>;

/// A job's state, as inspection reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobRecord {
    /// Its id.
    pub id: i64,
    /// Its kind.
    pub kind: String,
    /// `queued`, `running`, `done`, or `dead`.
    pub status: String,
    /// Attempts made.
    pub attempts: u32,
    /// The last error, if any.
    pub last_error: Option<String>,
}

/// Why a cron expression was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScheduleError {
    /// It does not have five fields; how many it has.
    FieldCount(usize),
    /// An item of a field is not valid.
    Item {
        /// The field (`minute`, `hour`, `day of month`, `month`, `day of week`).
        field: &'static str,
        /// The item, as written.
        item: String,
        /// What is wrong with it.
        why: &'static str,
    },
    /// The schedule never fires (`0 0 30 2 *`).
    Never,
}

impl std::fmt::Display for ScheduleError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FieldCount(count) => write!(formatter, "five fields expected, found {count}"),
            Self::Item { field, item, why } => write!(formatter, "{field} {item:?}: {why}"),
            Self::Never => formatter.write_str("the schedule never fires"),
        }
    }
}

impl std::error::Error for ScheduleError {}

/// A time zone as a table of UTC offsets: the offset before the first
/// change, then each change's UTC instant and new offset, under a name
/// (its IANA id, such as `Europe/London`). The framework ships no time
/// zone database; build a zone from your own (for example `tzdata`'s
/// transitions for the years you schedule in). The name, not the table,
/// identifies a schedule's zone, so extending the table keeps the schedule.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Zone {
    name: String,
    initial: i64,
    changes: Vec<(i64, i64)>,
}

impl Zone {
    /// UTC.
    #[must_use]
    pub const fn utc() -> Self {
        Self { name: String::new(), initial: 0, changes: Vec::new() }
    }

    /// The zone `name` (its IANA id), `initial` seconds east of UTC,
    /// changing to each `(at, offset)`'s offset at the UTC instant `at`
    /// (seconds since the epoch).
    #[must_use]
    pub fn new(name: impl Into<String>, initial: i32, changes: &[(i64, i32)]) -> Self {
        let mut changes: Vec<(i64, i64)> =
            changes.iter().map(|(at, offset)| (*at, i64::from(*offset))).collect();
        changes.sort_unstable();
        Self { name: name.into(), initial: i64::from(initial), changes }
    }

    /// Its name (`UTC` for UTC).
    #[must_use]
    pub fn name(&self) -> &str {
        if self.name.is_empty() { "UTC" } else { &self.name }
    }

    /// The offset in effect at the UTC instant `utc`.
    #[must_use]
    pub fn offset_at(&self, utc: i64) -> i64 {
        self.changes
            .iter()
            .take_while(|(at, _)| *at <= utc)
            .last()
            .map_or(self.initial, |(_, offset)| *offset)
    }

    /// The first UTC instant whose wall-clock time is `local`. A time that
    /// occurs twice (the clocks went back) is its first occurrence; a time
    /// that does not occur (the clocks went forward over it) is the instant
    /// of the change.
    fn first_instant(&self, local: i64) -> i64 {
        // An offset is at most a day, so the offsets in effect from 14
        // hours before to 14 hours after are the only candidates.
        let valid = [local - 50_400, local, local + 50_400]
            .into_iter()
            .map(|at| local - self.offset_at(at))
            .filter(|utc| utc + self.offset_at(*utc) == local);
        let skipped = self
            .changes
            .iter()
            .filter(|(at, offset)| at + self.offset_at(at - 1) <= local && local < at + offset)
            .map(|(at, _)| *at);
        valid.chain(skipped).min().unwrap_or(local - self.initial)
    }
}

/// A recurring schedule: five cron fields (minute, hour, day of month,
/// month, day of week), each `*`, `*/n`, a number, or a comma list of
/// those. Day of week is 0–7, Sunday being 0 or 7. As in cron, when both
/// the day of month and the day of week are restricted, the schedule fires
/// on a day that matches either.
///
/// The fields are read in UTC, or in the [`Zone`] given to
/// [`Schedule::in_zone`]. In a zone, a firing time the clocks skip fires at
/// the change, and one that occurs twice fires once, the first time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    expression: String,
    fields: [Vec<u32>; 5],
    any_day_of_month: bool,
    any_day_of_week: bool,
    zone: Zone,
}

const RANGES: [(u32, u32); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];
const FIELDS: [&str; 5] = ["minute", "hour", "day of month", "month", "day of week"];

impl Schedule {
    /// Parses a cron expression.
    ///
    /// # Errors
    ///
    /// It is not five valid fields, or it never fires.
    pub fn parse(expression: &str) -> Result<Self, ScheduleError> {
        let parts = expression.split_whitespace().collect::<Vec<_>>();
        if parts.len() != 5 {
            return Err(ScheduleError::FieldCount(parts.len()));
        }
        let mut fields: [Vec<u32>; 5] = Default::default();
        for (index, part) in parts.iter().enumerate() {
            let (low, high) = RANGES[index];
            let refuse = |item: &str, why| ScheduleError::Item {
                field: FIELDS[index],
                item: item.to_owned(),
                why,
            };
            let mut values = Vec::new();
            for item in part.split(',') {
                if item == "*" {
                    values.extend(low..=high);
                } else if let Some(step) = item.strip_prefix("*/") {
                    let step: usize = step.parse().map_err(|_| refuse(item, "not a step"))?;
                    if step == 0 {
                        return Err(refuse(item, "a step of zero"));
                    }
                    values.extend((low..=high).step_by(step));
                } else {
                    let value: u32 = item.parse().map_err(|_| refuse(item, "not a number"))?;
                    if !(low..=high).contains(&value) {
                        return Err(refuse(item, "out of range"));
                    }
                    values.push(value);
                }
            }
            if index == 4 {
                // Sunday is 0 or 7.
                for value in &mut values {
                    *value %= 7;
                }
            }
            values.sort_unstable();
            values.dedup();
            fields[index] = values;
        }
        let schedule = Self {
            expression: expression.to_owned(),
            fields,
            any_day_of_month: parts[2].starts_with('*'),
            any_day_of_week: parts[4].starts_with('*'),
            zone: Zone::utc(),
        };
        if schedule.next_after(0) == u64::MAX {
            return Err(ScheduleError::Never);
        }
        Ok(schedule)
    }

    /// The same schedule, read in `zone`'s wall-clock time.
    #[must_use]
    pub fn in_zone(mut self, zone: Zone) -> Self {
        self.zone = zone;
        self
    }

    /// The expression it was parsed from.
    #[must_use]
    pub fn expression(&self) -> &str {
        &self.expression
    }

    fn day_matches(&self, month: u32, day: u32, weekday: u32) -> bool {
        let [_, _, days, months, weekdays] = &self.fields;
        if !months.contains(&month) {
            return false;
        }
        let (by_day, by_weekday) = (days.contains(&day), weekdays.contains(&weekday));
        if self.any_day_of_month || self.any_day_of_week {
            by_day && by_weekday
        } else {
            by_day || by_weekday
        }
    }

    /// The first instant after `after` (seconds since the epoch) at which
    /// the schedule fires, or `u64::MAX` if it does not within 28 years.
    #[must_use]
    pub fn next_after(&self, after: u64) -> u64 {
        let after = i64::try_from(after).unwrap_or(i64::MAX);
        let local_after = after.saturating_add(self.zone.offset_at(after));
        // Wall-clock days from the one before, so that a time that maps
        // to an earlier instant (around a change) is not missed. 28 years
        // repeat the calendar's weekdays and leap days.
        let first = local_after.div_euclid(86_400) - 1;
        for day in first..first + 28 * 366 {
            let (month, day_of_month, weekday) = civil(day);
            if !self.day_matches(month, day_of_month, weekday) {
                continue;
            }
            for hour in &self.fields[1] {
                for minute in &self.fields[0] {
                    let local = day * 86_400 + i64::from(hour * 3600 + minute * 60);
                    let instant = self.zone.first_instant(local);
                    if instant > after {
                        return u64::try_from(instant).unwrap_or(0);
                    }
                }
            }
        }
        u64::MAX
    }
}

/// Month, day of month, and weekday (0 = Sunday) of a day number (days
/// since 1970-01-01).
fn civil(days: i64) -> (u32, u32, u32) {
    let weekday = u32::try_from((days + 4).rem_euclid(7)).unwrap_or(0);
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    (month, day, weekday)
}

/// A stable 64-bit FNV-1a digest: the same text gives the same digest in
/// every build, unlike `std`'s hasher.
fn fingerprint(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn system_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// The time a queue goes by: the given clock's, else the system's.
fn clock_now(clock: Option<&Arc<AtomicU64>>) -> u64 {
    clock.map_or_else(system_now, |clock| clock.load(Ordering::SeqCst))
}

fn as_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Its lease ran out before it could be renewed: another worker may now
/// hold the item, so the work was stopped and nothing of its outcome is
/// recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseLost;

impl std::fmt::Display for LeaseLost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the lease ran out before it could be renewed")
    }
}

impl std::error::Error for LeaseLost {}

/// The least that [`heartbeat`] keeps a lease for.
const SHORTEST_HOLD: Duration = Duration::from_millis(4);

/// Runs `work` while keeping its lease, which holds for `hold` after each
/// successful renewal: how a queue keeps an item that a worker is still
/// working on, so that only an item whose worker died is claimed again.
/// It takes the lease to begin now: where the claim was written before, and
/// may have taken long, use [`heartbeat_until`] with the time it was made.
///
/// Every quarter of `hold`, `renew` runs on the blocking pool (never on
/// the task it protects), and retries while the database is busy until
/// shortly before the lease would run out. `renew` answers how many rows
/// it renewed: 0 means the item is no longer this worker's. If the lease
/// cannot be renewed in time, or is gone, `work` is dropped (stopped at
/// its next await) and the answer is [`LeaseLost`]: the worker no longer
/// owns the item and must record nothing for it. The queues renew on
/// [`Db::reserved`], so a busy pool does not delay a renewal; a write
/// transaction held elsewhere for longer than the lease does, and is an
/// application error.
///
/// # Errors
///
/// [`LeaseLost`].
pub async fn heartbeat<T>(
    work: impl Future<Output = T>,
    hold: Duration,
    renew: impl Fn() -> Result<usize, DbError> + Send + Sync + 'static,
) -> Result<T, LeaseLost> {
    // Not less than `heartbeat_until` holds for, or it is over at once.
    let held_until = tokio::time::Instant::now() + hold.max(SHORTEST_HOLD);
    heartbeat_until(work, hold, held_until, renew).await.map(|(output, _)| output)
}

/// [`heartbeat`] for a lease already held: `held_until` is when it runs
/// out as of now (a queue that runs several items on one lease passes on
/// the expiry the previous item left). Also answers that expiry. When it has
/// run out already, neither `work` nor `renew` is begun.
///
/// # Errors
///
/// [`LeaseLost`].
pub async fn heartbeat_until<T>(
    work: impl Future<Output = T>,
    hold: Duration,
    held_until: tokio::time::Instant,
    renew: impl Fn() -> Result<usize, DbError> + Send + Sync + 'static,
) -> Result<(T, tokio::time::Instant), LeaseLost> {
    let hold = hold.max(SHORTEST_HOLD);
    let mut held_until = held_until;
    // Give up this long before the lease would run out, so a worker never
    // works on past the moment another may claim the item.
    let margin = hold / 8;
    // Asked of the clock: a timer that has passed may not say so at once.
    if tokio::time::Instant::now() >= held_until - margin {
        return Err(LeaseLost);
    }
    let renew = Arc::new(renew);
    let (results, mut renewed) = tokio::sync::mpsc::unbounded_channel();
    let mut work = std::pin::pin!(work);
    let mut ticks = tokio::time::interval(hold / 4);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick is immediate: renew at once when the lease is
    // inherited, and not again when the claim has just set it.
    if held_until + hold / 8 >= tokio::time::Instant::now() + hold {
        ticks.tick().await;
    }
    let mut in_flight = false;
    loop {
        tokio::select! {
            // In this order: a renewal that came in time counts, and past
            // the limit neither the work goes on nor a renewal begins.
            biased;
            Some((started, answer)) = renewed.recv() => {
                in_flight = false;
                match answer {
                    Ok(0) => return Err(LeaseLost),
                    Ok(_) => held_until = started + hold,
                    Err(_) => {}
                }
            }
            () = tokio::time::sleep_until(held_until - margin) => return Err(LeaseLost),
            output = &mut work => return Ok((output, held_until)),
            _ = ticks.tick(), if !in_flight => {
                in_flight = true;
                let (renew, results) = (Arc::clone(&renew), results.clone());
                let (started, deadline) = (tokio::time::Instant::now(), held_until - margin);
                let renewal = move || {
                    // A write transaction elsewhere, also in a file, for
                    // this connection waits a short time only: tried again
                    // until the lease is about to run out. Logged once per
                    // renewal, not once per try.
                    let in_time = || tokio::time::Instant::now() < deadline;
                    let mut logged = false;
                    let answer = again_while(in_time, || {
                        renew().inspect_err(|error| {
                            if !logged && is_locked(error) && in_time() {
                                rustnative_core::log::error(&format!("rustnative-server: renewing a lease: {error}; retrying"));
                                logged = true;
                            }
                        })
                    });
                    if let Err(error) = &answer {
                        rustnative_core::log::error(&format!("rustnative-server: renewing a lease: {error}"));
                    }
                    #[expect(clippy::let_underscore_must_use, reason = "the error was printed above; the receiver may already be gone at shutdown")]
                    let _ = results.send((started, answer));
                };
                tokio::task::spawn_blocking(move || catch(false, renewal));
            }
        }
    }
}

/// The claim query: the first due job. A running job's `run_at` is its
/// lease's expiry, so a job held by a live worker is not due, and one
/// whose worker died becomes due again. Its index, `_jobs_due`, holds only
/// queued and running jobs. `?2` is the kinds the worker has, as a JSON
/// array; due jobs of other kinds are passed over in the index's order.
#[doc(hidden)]
pub const CLAIM: &str = "SELECT id, kind, payload, max_attempts FROM _jobs
    WHERE status IN ('queued', 'running') AND run_at <= ?1
        AND kind IN (SELECT value FROM json_each(?2))
    ORDER BY run_at, id LIMIT 1";

/// A job that may be claimed.
struct Due {
    id: i64,
    kind: String,
    payload: String,
    /// The most attempts it gets.
    max: u32,
}

/// A job that this worker holds.
struct Claimed {
    due: Due,
    lease: String,
    /// When the claim was written: the lease counts from here, however long
    /// the write took.
    began: tokio::time::Instant,
    attempt: u32,
}

/// The queue's tables. (`_jobs` in format 1 had no `lease` and no
/// `finished_at`.)
const TABLES: OwnTables = OwnTables {
    name: "jobs",
    format: 2,
    create: "CREATE TABLE IF NOT EXISTS _jobs (
            id INTEGER PRIMARY KEY,
            kind TEXT NOT NULL,
            payload TEXT NOT NULL,
            idempotency_key TEXT UNIQUE,
            attempts INTEGER NOT NULL DEFAULT 0,
            max_attempts INTEGER NOT NULL,
            run_at INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'queued',
            last_error TEXT,
            lease TEXT,
            finished_at INTEGER
        );
        CREATE TABLE IF NOT EXISTS _job_schedules (name TEXT PRIMARY KEY, next INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS _jobs_due ON _jobs (run_at, id)
            WHERE status IN ('queued', 'running');
        CREATE INDEX IF NOT EXISTS _jobs_finished ON _jobs (finished_at)
            WHERE status = 'done';",
    deleted: Some("every job is lost, and which schedules have run"),
};

/// A job on its way into the queue.
struct Entry {
    kind: &'static str,
    payload: String,
    key: Option<String>,
    max_attempts: u32,
    at: u64,
}

impl Entry {
    /// Whether it was added: not with a key that was used before.
    fn insert(&self, connection: &rusqlite::Connection) -> rusqlite::Result<bool> {
        let added = connection.execute(
            "INSERT OR IGNORE INTO _jobs (kind, payload, idempotency_key, max_attempts, run_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![self.kind, self.payload, self.key, self.max_attempts, as_i64(self.at)],
        )?;
        Ok(added == 1)
    }
}

/// A scheduled job: its schedule's name, kind, schedule, and payload.
type Scheduled = (String, &'static str, Schedule, String);

/// The queue.
#[derive(Clone)]
pub struct Jobs {
    db: Db,
    runners: HashMap<&'static str, (Runner, u32)>,
    schedules: Vec<Scheduled>,
    clock: Option<Arc<AtomicU64>>,
    lease: Duration,
    retain: Duration,
}

impl Jobs {
    /// The queue in `db`: call it once, at the start (it waits for its turn
    /// to write on the calling thread). The running jobs of a worker that is
    /// gone run again once their leases expire.
    ///
    /// # Errors
    ///
    /// The tables cannot be created, or are in another format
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
            runners: HashMap::new(),
            schedules: Vec::new(),
            clock: None,
            lease: Duration::from_secs(60),
            retain: Duration::from_hours(168),
        })
    }

    /// Uses `clock` (seconds since the epoch) instead of the system's, for
    /// tests of schedules and backoff.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<AtomicU64>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// How long a claimed job is held for its worker (default a minute,
    /// renewed while it runs). At least six seconds: the queue keeps whole
    /// seconds, so a renewal holds the job for at least the lease less one
    /// second (5 s at the floor), and renewals come every quarter of that
    /// (1.25 s at the floor), each retried while the database is busy. A
    /// worker that cannot renew in time stops the job (see [`heartbeat`]).
    /// A write transaction held for longer than the lease blocks renewals:
    /// keep transactions short. The lease is read against the system clock,
    /// which is all that workers in different processes share: a clock
    /// stepped forward by more than what is left of it lets another worker
    /// take the job early, so leave seconds to spare on a machine that
    /// corrects its clock in steps.
    #[must_use]
    pub fn lease(mut self, lease: Duration) -> Self {
        self.lease = lease.max(Duration::from_secs(6));
        self
    }

    /// Keeps a `done` job's row for `retain` after it finished (default
    /// seven days).
    #[must_use]
    pub const fn retain(mut self, retain: Duration) -> Self {
        self.retain = retain;
        self
    }

    fn now(&self) -> u64 {
        clock_now(self.clock.as_ref())
    }

    /// Registers the job kind `J`.
    #[must_use]
    pub fn register<J: Job>(mut self) -> Self {
        let runner: Runner = Arc::new(|payload, context| {
            Box::pin(async move {
                let job: J = serde_json::from_str(&payload)
                    .map_err(|error| rustnative_core::log::json_error(&error))?;
                job.run(&context).await
            })
        });
        self.runners.insert(J::KIND, (runner, J::MAX_ATTEMPTS));
        self
    }

    /// Runs `job` on `schedule`: each time the schedule fires, one instance
    /// is enqueued, once however many workers there are. Firings missed
    /// while no worker ran are coalesced into one. A worker that has not
    /// registered `J` leaves the schedule to the others.
    ///
    /// # Errors
    ///
    /// `job` does not serialize.
    pub fn every<J: Job>(mut self, schedule: Schedule, job: &J) -> Result<Self, DbError> {
        let payload =
            serde_json::to_string(job).map_err(|error| DbError::Task(error.to_string()))?;
        // Two `every` calls differ by their kind, expression, zone, or
        // payload; each has its own stored next firing.
        let name = format!(
            "{} {} {} {:016x}",
            J::KIND,
            schedule.expression(),
            schedule.zone.name(),
            fingerprint(&payload)
        );
        self.schedules.push((name, J::KIND, schedule, payload));
        Ok(self)
    }

    /// Enqueues `job`; with an `idempotency_key` already used, does
    /// nothing. Returns whether a job was added. It waits its turn among the
    /// database's writers, as [`Db::write`] does, without holding a thread: a
    /// caller dropped before its turn has enqueued nothing. A job that
    /// belongs to rows of the application goes with them, by
    /// [`Self::enqueue_in`].
    ///
    /// # Errors
    ///
    /// SQLite refused, `job` does not serialize, or its kind is not
    /// registered.
    pub async fn enqueue<J: Job>(
        &self,
        job: &J,
        idempotency_key: Option<&str>,
    ) -> Result<bool, DbError> {
        let entry = self.entry(job, idempotency_key)?;
        self.db.write(move |connection| Ok(entry.insert(connection)?)).await
    }

    /// [`Self::enqueue`] in the caller's own `transaction`, on this queue's
    /// database: the job is stored with what else the transaction writes, or
    /// not at all, and no worker sees it before the commit.
    ///
    /// ```
    /// # use rustnative_server::db::{Db, DbError};
    /// # use rustnative_server::jobs::{Job, JobContext, Jobs};
    /// # use rustnative_server::RequestScope;
    /// # #[derive(serde::Serialize, serde::Deserialize)]
    /// # struct Ship { order: i64 }
    /// # #[async_trait::async_trait]
    /// # impl Job for Ship {
    /// #     const KIND: &'static str = "ship";
    /// #     async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> { Ok(()) }
    /// # }
    /// # async fn order(db: Db, jobs: Jobs, scope: RequestScope) -> Result<(), DbError> {
    /// db.transaction(&scope, move |transaction| {
    ///     transaction.execute("INSERT INTO orders (item) VALUES ('tea')", [])?;
    ///     let order = transaction.last_insert_rowid();
    ///     jobs.enqueue_in(transaction, &Ship { order }, None)
    /// })
    /// .await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Self::enqueue`], or `transaction` is over already: SQLite rolled
    /// it back at an error that was not passed on.
    pub fn enqueue_in<J: Job>(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        job: &J,
        idempotency_key: Option<&str>,
    ) -> Result<bool, DbError> {
        still_open(transaction)?;
        Ok(self.entry(job, idempotency_key)?.insert(transaction)?)
    }

    fn entry<J: Job>(&self, job: &J, key: Option<&str>) -> Result<Entry, DbError> {
        let payload =
            serde_json::to_string(job).map_err(|error| DbError::Task(error.to_string()))?;
        Ok(Entry {
            kind: J::KIND,
            payload,
            key: key.map(str::to_owned),
            max_attempts: self.max_attempts(J::KIND)?,
            at: self.now(),
        })
    }

    fn max_attempts(&self, kind: &str) -> Result<u32, DbError> {
        let unknown = || DbError::Task(format!("no job kind {kind:?} is registered"));
        self.runners.get(kind).map(|(_, max)| *max).ok_or_else(unknown)
    }

    /// Enqueues any scheduled work that is due. A schedule that cannot be is
    /// reported, and stops neither the others nor the jobs that wait
    /// (`L9-F18`).
    async fn enqueue_scheduled(&self) {
        for scheduled in &self.schedules {
            let (name, kind, ..) = scheduled;
            if !self.runners.contains_key(kind) {
                continue;
            }
            if let Err(error) = self.enqueue_due(scheduled).await {
                rustnative_core::log::error(&format!(
                    "rustnative-server: jobs: the schedule {name}: {error}"
                ));
            }
        }
    }

    /// Enqueues a schedule's job if it is due. Its next firing is stored,
    /// and advanced with a compare-and-set, so two workers enqueue a firing
    /// once and a busy worker skips none.
    async fn enqueue_due(&self, scheduled: &Scheduled) -> Result<(), DbError> {
        let (name, kind, schedule, payload) = scheduled.clone();
        let known = name.clone();
        let next = self.db.run(move |connection| {
            let next = "SELECT next FROM _job_schedules WHERE name = ?1";
            again_while_locked(|| {
                Ok(connection.query_row(next, [&known], |row| row.get::<_, i64>(0)).optional()?)
            })
        });
        // Not due: it does not wait among the writers.
        if next.await?.is_some_and(|next| next > as_i64(self.now())) {
            return Ok(());
        }
        // Due, or new: the advance and the firing's job commit together,
        // so a crash between them loses no firing, and two workers
        // enqueue it once.
        let (max_attempts, clock) = (self.max_attempts(kind)?, self.clock.clone());
        let enqueue = move |connection: &mut rusqlite::Connection| {
            transaction_while_locked(connection, |transaction| {
                // Read once it may write: it may have waited for that.
                let now = clock_now(clock.as_ref());
                transaction.execute(
                    "INSERT OR IGNORE INTO _job_schedules (name, next) VALUES (?1, ?2)",
                    rusqlite::params![name, as_i64(schedule.next_after(now.saturating_sub(60)))],
                )?;
                let due: i64 = transaction.query_row(
                    "SELECT next FROM _job_schedules WHERE name = ?1",
                    [&name],
                    |row| row.get(0),
                )?;
                if due <= as_i64(now) {
                    let following = as_i64(schedule.next_after(now));
                    transaction.execute(
                        "UPDATE _job_schedules SET next = ?2 WHERE name = ?1",
                        rusqlite::params![name, following],
                    )?;
                    let key = Some(format!("schedule:{name}:{due}"));
                    let at = u64::try_from(due).unwrap_or(0);
                    let payload = payload.clone();
                    Entry { kind, payload, key, max_attempts, at }.insert(transaction)?;
                }
                Ok(())
            })
        };
        self.db.write(enqueue).await
    }

    /// The kinds that are scheduled here, or wait in the queue, and that this
    /// worker has not registered.
    async fn unregistered(&self) -> Result<BTreeSet<String>, DbError> {
        // It reads the whole queue: not on the thread of other tasks.
        let waiting = self.db.run(|connection| {
            let kinds = "SELECT DISTINCT kind FROM _jobs WHERE status IN ('queued', 'running')";
            again_while_locked(|| {
                let mut statement = connection.prepare(kinds)?;
                let kinds = statement.query_map([], |row| row.get::<_, String>(0))?;
                Ok(kinds.collect::<rusqlite::Result<Vec<_>>>()?)
            })
        });
        let waiting = waiting.await?;
        let scheduled = self.schedules.iter().map(|(_, kind, ..)| (*kind).to_owned());
        Ok(waiting
            .into_iter()
            .chain(scheduled)
            .filter(|kind| !self.runners.contains_key(kind.as_str()))
            .collect())
    }

    /// Claims and runs one due job of a kind registered here; `false` when
    /// none was due.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub async fn work_one(&self) -> Result<bool, DbError> {
        self.enqueue_scheduled().await;
        let Some(due) = self.due().await? else { return Ok(false) };
        // Where another worker took it first, something is still due.
        if let Some(claimed) = self.claim(due).await? {
            self.run_claimed(claimed).await?;
        }
        Ok(true)
    }

    /// The first job that is due and of a kind registered here.
    async fn due(&self) -> Result<Option<Due>, DbError> {
        let kinds = serde_json::to_string(&self.runners.keys().collect::<Vec<_>>())
            .map_err(|error| DbError::Task(error.to_string()))?;
        let now = as_i64(self.now());
        // It passes over what is due and not registered here, which may be
        // much: not on the thread of other tasks.
        let due = self.db.run(move |connection| {
            again_while_locked(|| {
                let due = connection.query_row(CLAIM, rusqlite::params![now, kinds], |row| {
                    Ok(Due {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        payload: row.get(2)?,
                        max: row.get(3)?,
                    })
                });
                Ok(due.optional()?)
            })
        });
        due.await
    }

    /// Takes the lease of `due`, counting the attempt before it runs. `None`
    /// when another worker has it.
    async fn claim(&self, due: Due) -> Result<Option<Claimed>, DbError> {
        let lease = crate::random_token(16);
        let (id, lease_secs) = (due.id, self.lease_secs());
        let (token, clock) = (lease.clone(), self.clock.clone());
        let claim = move |connection: &mut rusqlite::Connection| {
            transaction_while_locked(connection, |transaction| {
                // Read once it may write (U51 D2): the wait for that, behind this
                // process's writers and other ones', would come off the lease.
                // What the write takes itself does.
                let (began, now) = (tokio::time::Instant::now(), clock_now(clock.as_ref()));
                let claimed = transaction.query_row(
                    "UPDATE _jobs SET status = 'running', attempts = attempts + 1, run_at = ?3, lease = ?4
                     WHERE id = ?1 AND status IN ('queued', 'running') AND run_at <= ?2 RETURNING attempts",
                    rusqlite::params![id, as_i64(now), as_i64(now + lease_secs), token],
                    |row| Ok((row.get::<_, u32>(0)?, began)),
                );
                Ok(claimed.optional()?)
            })
        };
        let claimed = self.db.write(claim).await?;
        Ok(claimed.map(|(attempt, began)| Claimed { due, lease, began, attempt }))
    }

    /// The length of a lease, in the whole seconds that the queue keeps.
    fn lease_secs(&self) -> u64 {
        self.lease.as_secs().max(1)
    }

    /// Runs a claimed job for as long as its lease holds, and stores how it
    /// ended.
    async fn run_claimed(&self, claimed: Claimed) -> Result<(), DbError> {
        let Claimed { due: Due { id, kind, payload, max }, lease, began, attempt } = claimed;
        let lease_secs = self.lease_secs();
        let result = if attempt > max {
            Err("its worker stopped without an outcome on every attempt".into())
        } else {
            match self.runners.get(kind.as_str()) {
                Some((runner, _)) => {
                    let run =
                        catch_async(runner(payload, JobContext { db: self.db.clone(), attempt }));
                    let (db, clock, token) = (self.db.clone(), self.clock.clone(), lease.clone());
                    let renew = move || {
                        db.reserved(|connection| {
                            let now = clock_now(clock.as_ref());
                            connection.execute(
                                "UPDATE _jobs SET run_at = ?3 WHERE id = ?1 AND lease = ?2",
                                rusqlite::params![id, token, as_i64(now + lease_secs)],
                            )
                        })
                        .map_err(DbError::from)
                    };
                    // Whole seconds: a renewal at r holds until floor(r) +
                    // lease_secs, at least lease_secs - 1 s of real time.
                    let hold = Duration::from_secs(lease_secs - 1);
                    let Ok((result, _)) = heartbeat_until(run, hold, began + hold, renew).await
                    else {
                        rustnative_core::log::error(&format!(
                            "rustnative-server: jobs: job {id}: the lease ran out before it could be renewed; stopped it"
                        ));
                        return Ok(());
                    };
                    match result {
                        Ok(result) => result,
                        Err(payload) if is_cancellation(&*payload) => {
                            rustnative_core::log::error(&format!(
                                "rustnative-server: jobs: job {id}: its offloaded work was dropped; it runs again when its lease expires"
                            ));
                            return Ok(());
                        }
                        Err(_) => Err("the job panicked".into()),
                    }
                }
                None => Err(format!("no job kind {kind:?} is registered").into()),
            }
        };
        let clock = self.clock.clone();
        // What is not stored here is run again, though it was done.
        let settle = move |connection: &rusqlite::Connection| -> Result<usize, DbError> {
            let now = as_i64(clock_now(clock.as_ref()));
            Ok(match &result {
                Ok(()) => connection.execute(
                    "UPDATE _jobs SET status = 'done', last_error = NULL, lease = NULL, finished_at = ?3
                     WHERE id = ?1 AND lease = ?2",
                    rusqlite::params![id, lease, now],
                ),
                Err(error) if attempt >= max => connection.execute(
                    "UPDATE _jobs SET status = 'dead', last_error = ?3, lease = NULL, finished_at = ?4
                     WHERE id = ?1 AND lease = ?2",
                    rusqlite::params![id, lease, error.to_string(), now],
                ),
                Err(error) => {
                    let backoff = as_i64(Self::backoff(attempt).as_secs());
                    connection.execute(
                        "UPDATE _jobs SET status = 'queued', last_error = ?3, lease = NULL, run_at = ?4
                         WHERE id = ?1 AND lease = ?2",
                        rusqlite::params![id, lease, error.to_string(), now.saturating_add(backoff)],
                    )
                }
            }?)
        };
        self.db.write(move |connection| again_while_locked(|| settle(connection))).await?;
        Ok(())
    }

    /// The wait before attempt `attempt + 1`: 2, 4, 8, … seconds, capped at
    /// an hour.
    #[must_use]
    pub fn backoff(attempt: u32) -> Duration {
        Duration::from_secs(2u64.saturating_pow(attempt).min(3600))
    }

    /// Runs due jobs until none is due, then deletes the `done` rows past
    /// the retention window.
    ///
    /// # Errors
    ///
    /// SQLite refused; the job being run is retried once its lease expires.
    pub async fn work_until_idle(&self) -> Result<(), DbError> {
        while self.work_one().await? {}
        self.forget_done().await
    }

    /// Deletes the `done` rows past the retention window.
    async fn forget_done(&self) -> Result<(), DbError> {
        let before = as_i64(self.now().saturating_sub(self.retain.as_secs()));
        let expired = "DELETE FROM _jobs WHERE status = 'done' AND finished_at <= ?1";
        let forget = move |connection: &mut rusqlite::Connection| {
            again_while_locked(|| Ok(connection.execute(expired, [before])?))
        };
        self.db.write(forget).await?;
        Ok(())
    }

    /// Works until `shutdown`, polling every `interval` when idle. The job
    /// that runs at `shutdown` is finished; those still due stay queued
    /// (migration, 2026-12: it went on until none was due). `done` rows past
    /// the retention window are deleted at every poll, and while there is
    /// always a job due, once every `interval` and at most once a second. A
    /// database error is reported on standard error, and the worker tries
    /// again after `interval`. Kinds of work that wait or are scheduled, and
    /// that this worker did not register, are named there once, at the start.
    pub async fn run(&self, interval: Duration, shutdown: impl Future<Output = ()>) {
        match self.unregistered().await {
            Ok(kinds) if kinds.is_empty() => {}
            Ok(kinds) => {
                let kinds = kinds.into_iter().collect::<Vec<_>>().join(", ");
                rustnative_core::log::error(&format!(
                    "rustnative-server: jobs: this worker has not registered {kinds}: it leaves that work, scheduled or waiting, to a worker that has"
                ));
            }
            Err(error) => {
                rustnative_core::log::error(&format!("rustnative-server: jobs: {error}"));
            }
        }
        let mut shutdown = std::pin::pin!(shutdown);
        let report = |error: DbError| {
            rustnative_core::log::error(&format!("rustnative-server: jobs: {error}"));
        };
        let mut idle = true;
        let mut forgot = Instant::now();
        loop {
            // Between two jobs, never in the middle of one. The task that
            // sends the shutdown has its turn while a job is looked for.
            tokio::select! {
                biased;
                () = &mut shutdown => return,
                () = std::future::ready(()) => {}
            }
            if idle || forgot.elapsed() >= interval.max(Duration::from_secs(1)) {
                forgot = Instant::now();
                self.forget_done().await.unwrap_or_else(report);
            }
            idle = !self.work_one().await.unwrap_or_else(|error| {
                report(error);
                false
            });
            if !idle {
                continue;
            }
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                () = &mut shutdown => return,
            }
        }
    }

    /// Every job, newest first: what the inspection protocol's `Jobs`
    /// request returns.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub fn inspect(&self) -> Result<Vec<JobRecord>, DbError> {
        let connection = self.db.get()?;
        let mut statement = connection.prepare(
            "SELECT id, kind, status, attempts, last_error FROM _jobs ORDER BY id DESC LIMIT 500",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(JobRecord {
                id: row.get(0)?,
                kind: row.get(1)?,
                status: row.get(2)?,
                attempts: row.get(3)?,
                last_error: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

/// Answers one inspection request (Milestone 44's protocol) for a server:
/// `Jobs` with the queue, the rest with why a server does not answer them.
#[must_use]
pub fn answer(
    jobs: &Jobs,
    request: &rustnative_core::inspect::Request,
) -> rustnative_core::inspect::Reply {
    use rustnative_core::inspect::{Reply, Request};
    match request {
        Request::Jobs => match jobs.inspect() {
            Ok(records) => serde_json::to_value(records)
                .map_or_else(|error| Reply::Error(error.to_string()), Reply::Ok),
            Err(error) => Reply::Error(error.to_string()),
        },
        _ => Reply::Error("a server answers `jobs`; ask the application for the rest".into()),
    }
}

impl crate::ServerApp {
    /// Serves the inspection protocol at `POST /__inspect`, to principals
    /// `Pol` allows: a request as JSON in, the reply as JSON out.
    #[must_use]
    pub fn inspection<P, Pol>(self, jobs: Jobs) -> Self
    where
        P: Clone + Send + Sync + 'static,
        Pol: crate::auth::Policy<P>,
    {
        let handler =
            move |crate::Json(request): crate::Json<rustnative_core::inspect::Request>| {
                let jobs = jobs.clone();
                async move { crate::Json(answer(&jobs, &request)) }
            };
        self.route("/__inspect", crate::post(handler).authorized::<P, Pol>())
    }
}

#[cfg(test)]
mod tests {
    use super::{Due, Job, JobContext, Jobs};
    use crate::db::Db;
    use rustnative_core::AppError;
    use serde::{Deserialize, Serialize};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;
    use tokio::time::Instant;

    /// Notes that it began, and takes that many seconds.
    #[derive(Serialize, Deserialize)]
    struct Takes(u64);

    #[async_trait::async_trait]
    impl Job for Takes {
        const KIND: &'static str = "takes";

        async fn run(&self, context: &JobContext) -> Result<(), AppError> {
            // Without an await: the paused clock would run on to the end of the
            // lease while the write waits for its turn, and drop it.
            context.db.blocking_writer()?.execute("INSERT INTO begun VALUES (1)", [])?;
            tokio::time::sleep(Duration::from_secs(self.0)).await;
            Ok(())
        }
    }

    /// A queue with one job, its first look at it, and its clock.
    async fn queue(name: &str, seconds: u64) -> (Db, Jobs, Due, Arc<AtomicU64>) {
        let db = Db::memory(name, 2).unwrap();
        db.blocking_writer().unwrap().execute_batch("CREATE TABLE begun (it INTEGER)").unwrap();
        let clock = Arc::new(AtomicU64::new(1_000_000));
        let jobs = Jobs::new(db.clone())
            .unwrap()
            .with_clock(Arc::clone(&clock))
            .lease(Duration::from_secs(6))
            .register::<Takes>();
        jobs.enqueue(&Takes(seconds), None).await.unwrap();
        let due = jobs.due().await.unwrap().unwrap();
        (db, jobs, due, clock)
    }

    fn begun(db: &Db) -> u32 {
        let count = "SELECT count(*) FROM begun";
        db.get().unwrap().query_row(count, [], |row| row.get(0)).unwrap()
    }

    // The lease was counted from when the claim had come back, and the table
    // has it from when it was written: with a disk that stalls, another worker
    // ran the job at the same time.
    #[tokio::test(start_paused = true)]
    async fn a_claim_that_comes_back_after_its_lease_begins_nothing() {
        let (db, jobs, due, clock) = queue("jobs-late-claim", 0).await;
        let claimed = jobs.claim(due).await.unwrap().unwrap();
        tokio::time::advance(Duration::from_secs(5)).await;
        jobs.run_claimed(claimed).await.unwrap();
        assert_eq!(begun(&db), 0, "another worker may have it by now");

        clock.fetch_add(6, Ordering::SeqCst);
        jobs.work_until_idle().await.unwrap();
        assert_eq!(begun(&db), 1, "the next one does it");
        let ended = "SELECT status, attempts FROM _jobs";
        let ended: (String, u32) =
            db.get().unwrap().query_row(ended, [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!(ended, ("done".into(), 2));
    }

    #[tokio::test(start_paused = true)]
    async fn a_claim_that_comes_back_late_has_what_is_left_of_its_lease() {
        let (db, jobs, due, _) = queue("jobs-rest-of-lease", 60).await;
        let refuse = "CREATE TRIGGER refuse BEFORE UPDATE OF run_at ON _jobs
            WHEN NEW.lease = OLD.lease BEGIN SELECT RAISE(ABORT, 'no renewal'); END";
        db.blocking_writer().unwrap().execute_batch(refuse).unwrap();
        let claimed = jobs.claim(due).await.unwrap().unwrap();
        let written = Instant::now();
        tokio::time::advance(Duration::from_secs(3)).await;
        jobs.run_claimed(claimed).await.unwrap();
        assert_eq!(begun(&db), 1);
        assert!(written.elapsed() < Duration::from_secs(5), "{:?}", written.elapsed());
    }
}
