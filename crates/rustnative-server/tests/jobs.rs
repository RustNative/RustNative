//! The job queue with more than one worker, panicking jobs, and cron
//! schedules: L9-F18, L9-F19, Task 2.4 (typed schedule errors), and E7
//! (schedules across daylight-saving changes). The queue conformance suite
//! that also runs against the event queue is
//! `crates/rustnative-durable/tests/queues.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustnative_core::panic::is_cancelling;
use rustnative_core::{
    Background, Component, ComponentContext, ComponentTree, Event, HostExecutor, HostWake,
    ManualClock, Node, Offloaded, Resumed, Scheduler, Services, Theme,
};
use rustnative_server::RequestScope;
use rustnative_server::db::{Db, DbError};
use rustnative_server::jobs::{Job, JobContext, Jobs, LeaseLost, Schedule, heartbeat_until};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

static SLOW_RUNS: AtomicU32 = AtomicU32::new(0);

#[derive(Serialize, Deserialize)]
struct Slow;

#[async_trait::async_trait]
impl Job for Slow {
    const KIND: &'static str = "slow";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        SLOW_RUNS.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(400)).await;
        Ok(())
    }
}

// L9-F18: a second worker starting does not take the job a live worker is
// running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_worker_does_not_rerun_a_running_job() {
    let db = Db::memory("jobs-two-workers", 4).unwrap();
    let first = Jobs::new(db.clone()).unwrap().register::<Slow>();
    first.enqueue(&Slow, None).await.unwrap();
    let running = tokio::spawn(async move {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the run is only driven to idle here; its outcome is asserted after"
        )]
        let _ = first.work_until_idle().await;
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = Jobs::new(db).unwrap().register::<Slow>();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the run is only driven to idle here; its outcome is asserted after"
    )]
    let _ = second.work_until_idle().await;
    running.await.unwrap();
    assert_eq!(SLOW_RUNS.load(Ordering::SeqCst), 1, "each job runs once");
}

static GOOD_RUNS: AtomicU32 = AtomicU32::new(0);

#[derive(Serialize, Deserialize)]
struct Panics;

#[async_trait::async_trait]
impl Job for Panics {
    const KIND: &'static str = "panics";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        panic!("a bug in a job")
    }
}

/// What a panic is raised with, whose own drop panics too.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's own drop");
    }
}

#[derive(Serialize, Deserialize)]
struct Bombs;

#[async_trait::async_trait]
impl Job for Bombs {
    const KIND: &'static str = "bombs";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        std::panic::panic_any(Bomb)
    }
}

#[derive(Serialize, Deserialize)]
struct Good;

#[async_trait::async_trait]
impl Job for Good {
    const KIND: &'static str = "good";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        GOOD_RUNS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

// L9-F18: a panicking job is a failed attempt; the worker carries on. So it
// does when what the job panicked with panics as it is dropped.
#[tokio::test]
async fn a_panicking_job_does_not_stop_the_worker() {
    let db = Db::memory("jobs-panic", 2).unwrap();
    // It stands still: on a slow machine a failed job was due again before the
    // queue was idle.
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let jobs = Jobs::new(db).unwrap().with_clock(clock);
    let jobs = jobs.register::<Panics>().register::<Bombs>().register::<Good>();
    jobs.enqueue(&Panics, None).await.unwrap();
    jobs.enqueue(&Bombs, None).await.unwrap();
    jobs.enqueue(&Good, None).await.unwrap();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the run is only driven to idle here; its outcome is asserted after"
    )]
    let _ = jobs.work_until_idle().await;
    assert_eq!(GOOD_RUNS.load(Ordering::SeqCst), 1);
    for kind in ["panics", "bombs"] {
        let panicked = jobs.inspect().unwrap().into_iter().find(|job| job.kind == kind).unwrap();
        let left = (panicked.status.as_str(), panicked.attempts);
        assert_eq!(left, ("queued", 1), "{kind}: retried later");
        assert!(panicked.last_error.unwrap().contains("panicked"), "{kind}");
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Typed {
    count: u32,
}

#[async_trait::async_trait]
impl Job for Typed {
    const KIND: &'static str = "typed";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        Err(format!("it ran with {}", self.count).into())
    }
}

// U46, after U36 N2: the error, which is kept with the job and shown by the
// admin pages, quoted the payload.
#[tokio::test]
async fn a_payload_that_does_not_decode_is_not_quoted_in_the_jobs_error() {
    let db = Db::memory("jobs-odd-payload", 2).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().register::<Typed>();
    jobs.enqueue(&Typed { count: 1 }, None).await.unwrap();
    db.blocking_writer()
        .unwrap()
        .execute(r#"UPDATE _jobs SET payload = '{"count":"secret"}'"#, [])
        .unwrap();
    jobs.work_until_idle().await.unwrap();
    let error = jobs.inspect().unwrap().remove(0).last_error.unwrap();
    assert!(error.contains("Data error at line 1") && !error.contains("secret"), "{error}");
}

/// Hands out its tree's background work.
struct Lender(Rc<RefCell<Option<Background>>>);

impl Component for Lender {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self(Rc::default())
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        *self.0.borrow_mut() = Some(context.background());
        self.view()
    }
}

/// Work given to an executor that has been shut down.
fn dropped_work() -> Offloaded<u8> {
    let host = Arc::new(HostExecutor::new(Arc::new(ManualClock::new())));
    let wake = HostWake::new(|| {}, || Resumed::Queued);
    let lent = Rc::default();
    let _tree = ComponentTree::with_scheduler(
        Lender(Rc::clone(&lent)),
        Services::default(),
        Theme::default(),
        Scheduler::with_host(host.clone(), wake),
    );
    let background = lent.borrow_mut().take().unwrap();
    host.shutdown();
    background.compute(|| 1)
}

/// Its first attempt awaits work that was dropped.
#[derive(Serialize, Deserialize)]
struct Offloads;

#[async_trait::async_trait]
impl Job for Offloads {
    const KIND: &'static str = "offloads";
    async fn run(&self, context: &JobContext) -> Result<(), rustnative_core::AppError> {
        if context.attempt == 1 {
            dropped_work().await;
        }
        Ok(())
    }
}

// U48, with U35's T7: dropped offloaded work cancels the job. As after a lost
// lease, nothing is recorded, and it runs again when its lease expires.
#[tokio::test]
async fn a_job_whose_offloaded_work_was_dropped_runs_again_and_did_not_panic() {
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("jobs-cancelled", 2).unwrap();
    let jobs = Jobs::new(db).unwrap().with_clock(clock.clone()).register::<Offloads>();
    jobs.enqueue(&Offloads, None).await.unwrap();
    jobs.work_until_idle().await.unwrap();
    let job = jobs.inspect().unwrap().remove(0);
    assert_eq!((&*job.status, job.attempts, job.last_error), ("running", 1, None));
    clock.fetch_add(61, Ordering::SeqCst);
    jobs.work_until_idle().await.unwrap();
    let job = jobs.inspect().unwrap().remove(0);
    assert_eq!((&*job.status, job.attempts, job.last_error), ("done", 2, None));
}

/// Notes what a destructor reads while its thread unwinds.
struct Look<'a>(&'a Mutex<Option<bool>>);

impl Drop for Look<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap() = Some(is_cancelling());
    }
}

// U48: the queue ends the cancellation, so the next panic on the worker's
// thread is one, caught by whomever.
#[tokio::test]
async fn a_panic_after_a_cancelled_job_is_still_a_panic() {
    let db = Db::memory("jobs-cancelled-then-panic", 2).unwrap();
    let jobs = Jobs::new(db).unwrap().register::<Offloads>();
    jobs.enqueue(&Offloads, None).await.unwrap();
    jobs.work_until_idle().await.unwrap();
    let seen = Mutex::new(None);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _look = Look(&seen);
        panic!("a mistake");
    }))
    .unwrap_err();
    assert_eq!(*seen.lock().unwrap(), Some(false), "the panic read as a cancellation");
}

/// 2026-11-01 00:00:00 UTC, a Sunday.
const SUNDAY: u64 = 1_793_491_200;

// L9-F19: with both day fields restricted, cron fires on either.
#[test]
fn a_schedule_with_both_day_fields_fires_on_either() {
    let first_or_monday = Schedule::parse("0 0 1 * 1").unwrap();
    assert_eq!(first_or_monday.next_after(SUNDAY), SUNDAY + 86_400, "Monday the 2nd");
    let mondays = Schedule::parse("0 0 * * 1").unwrap();
    assert_eq!(mondays.next_after(SUNDAY), SUNDAY + 86_400);
    let sunday_as_seven = Schedule::parse("0 0 * * 7").unwrap();
    assert_eq!(sunday_as_seven.next_after(SUNDAY), SUNDAY + 7 * 86_400);
}

// L9-F19, Task 2.4: a zero step and a schedule that never fires are
// refused when parsed.
#[test]
fn a_zero_step_and_an_impossible_schedule_are_refused() {
    assert!(Schedule::parse("*/0 * * * *").is_err());
    let started = std::time::Instant::now();
    assert!(Schedule::parse("0 0 30 2 *").is_err(), "30 February");
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert!(Schedule::parse("0 0 29 2 *").is_ok(), "29 February comes every four years");
}

// --- The rest uses the redesigned API -----------------------------------------

use rustnative_server::jobs::{ScheduleError, Zone};

#[test]
fn schedule_errors_say_which_field_and_item() {
    assert_eq!(Schedule::parse("* * *"), Err(ScheduleError::FieldCount(3)));
    assert_eq!(
        Schedule::parse("*/0 * * * *"),
        Err(ScheduleError::Item { field: "minute", item: "*/0".into(), why: "a step of zero" })
    );
    assert_eq!(
        Schedule::parse("0 25 * * *"),
        Err(ScheduleError::Item { field: "hour", item: "25".into(), why: "out of range" })
    );
    assert_eq!(Schedule::parse("0 0 31 4,6 *"), Err(ScheduleError::Never));
}

static TICKS: AtomicU32 = AtomicU32::new(0);

#[derive(Serialize, Deserialize)]
struct Tick;

#[async_trait::async_trait]
impl Job for Tick {
    const KIND: &'static str = "tick";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        TICKS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

// L9-F19: a firing that passes while the worker is busy for longer than a
// minute still runs, once; missed firings are coalesced.
#[tokio::test]
async fn a_firing_missed_while_busy_runs_once() {
    let clock = Arc::new(AtomicU64::new(SUNDAY + 30));
    let db = Db::memory("jobs-missed-firing", 2).unwrap();
    let jobs = Jobs::new(db)
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register::<Tick>()
        .every(Schedule::parse("*/5 * * * *").unwrap(), &Tick)
        .unwrap();
    jobs.work_until_idle().await.unwrap();
    assert_eq!(TICKS.load(Ordering::SeqCst), 1, "00:00 had just passed");
    clock.fetch_add(20 * 60, Ordering::SeqCst);
    jobs.work_until_idle().await.unwrap();
    assert_eq!(TICKS.load(Ordering::SeqCst), 2, "00:05 to 00:20, coalesced into one");
    let other = jobs.clone();
    jobs.work_until_idle().await.unwrap();
    other.work_until_idle().await.unwrap();
    assert_eq!(TICKS.load(Ordering::SeqCst), 2, "nothing more is due");
    clock.fetch_add(5 * 60, Ordering::SeqCst);
    jobs.work_until_idle().await.unwrap();
    other.work_until_idle().await.unwrap();
    assert_eq!(TICKS.load(Ordering::SeqCst), 3, "two workers enqueue a firing once");
}

/// What the workers of the three tests below ran, by the queue's name.
static WORKED: Mutex<Vec<(String, &'static str)>> = Mutex::new(Vec::new());

fn worked(queue: &str) -> Vec<&'static str> {
    let worked = WORKED.lock().unwrap();
    worked.iter().filter(|(name, _)| name == queue).map(|(_, kind)| *kind).collect()
}

#[derive(Serialize, Deserialize)]
struct Old(String);

#[async_trait::async_trait]
impl Job for Old {
    const KIND: &'static str = "old";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        WORKED.lock().unwrap().push((self.0.clone(), "old"));
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct New(String);

#[async_trait::async_trait]
impl Job for New {
    const KIND: &'static str = "new";
    const MAX_ATTEMPTS: u32 = 2;
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        WORKED.lock().unwrap().push((self.0.clone(), "new"));
        Ok(())
    }
}

fn every_five_minutes() -> Schedule {
    Schedule::parse("*/5 * * * *").unwrap()
}

// L9-F18: a schedule for a kind that nobody registered was an error before
// any job was claimed, on every pass, and the whole queue stood still.
#[tokio::test]
async fn a_schedule_without_its_kind_stops_no_other_work() {
    let queue = || "schedule-without-kind".to_owned();
    let clock = Arc::new(AtomicU64::new(SUNDAY + 30));
    let jobs = Jobs::new(Db::memory("jobs-schedule-without-kind", 2).unwrap())
        .unwrap()
        .with_clock(clock)
        .register::<Old>()
        .every(every_five_minutes(), &New(queue()))
        .unwrap()
        .every(every_five_minutes(), &Old(queue()))
        .unwrap();
    jobs.enqueue(&Old(queue()), None).await.unwrap();
    jobs.work_until_idle().await.unwrap();
    assert_eq!(worked(&queue()), ["old", "old"], "the one that waited, and the scheduled one");
}

// L9-F18: nor does one whose stored firing cannot be read.
#[tokio::test]
async fn a_schedule_that_cannot_be_read_stops_no_other_work() {
    let queue = || "schedule-unreadable".to_owned();
    let clock = Arc::new(AtomicU64::new(SUNDAY + 30));
    let db = Db::memory("jobs-schedule-unreadable", 2).unwrap();
    let jobs = Jobs::new(db.clone())
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register::<Old>()
        .register::<New>()
        .every(every_five_minutes(), &New(queue()))
        .unwrap()
        .every(every_five_minutes(), &Old(queue()))
        .unwrap();
    jobs.work_until_idle().await.unwrap();
    assert_eq!(worked(&queue()), ["new", "old"]);
    let broken = "UPDATE _job_schedules SET next = 'soon' WHERE name LIKE 'new %'";
    assert_eq!(db.blocking_writer().unwrap().execute(broken, []).unwrap(), 1);
    clock.fetch_add(5 * 60, Ordering::SeqCst);
    jobs.work_until_idle().await.unwrap();
    assert_eq!(worked(&queue()), ["new", "old", "old"]);
}

// L9-F18: in a rolling deploy, the old workers failed a new kind's jobs, up
// to their last attempt.
#[tokio::test]
async fn a_worker_leaves_a_kind_it_does_not_have_to_the_others() {
    let queue = || "rolling-deploy".to_owned();
    let clock = Arc::new(AtomicU64::new(SUNDAY));
    let db = Db::memory("jobs-rolling-deploy", 2).unwrap();
    let worker = || Jobs::new(db.clone()).unwrap().with_clock(Arc::clone(&clock)).register::<Old>();
    let (before, after) = (worker(), worker().register::<New>());
    after.enqueue(&New(queue()), None).await.unwrap();
    after.enqueue(&Old(queue()), None).await.unwrap();
    for _ in 0..3 {
        before.work_until_idle().await.unwrap();
        clock.fetch_add(3600, Ordering::SeqCst);
    }
    assert_eq!(worked(&queue()), ["old"], "the job behind it is run");
    let left = after.inspect().unwrap().into_iter().find(|job| job.kind == "new").unwrap();
    assert_eq!((left.status.as_str(), left.attempts), ("queued", 0), "{left:?}");
    after.work_until_idle().await.unwrap();
    assert_eq!(worked(&queue()), ["old", "new"]);
}

// --- E7: schedules across daylight-saving changes, in three zones -------------

/// A zone's name, the zone, and its offset table.
type Fixture = (&'static str, Zone, Vec<(i64, i32)>);

/// A fixed offset table (2026), from the tz database: `America/New_York`,
/// `Europe/London`, `Australia/Sydney`.
fn zones() -> Vec<Fixture> {
    let new_york = (-5 * 3600, vec![(1_772_953_200, -4 * 3600), (1_793_512_800, -5 * 3600)]);
    let london = (0, vec![(1_774_746_000, 3600), (1_792_890_000, 0)]);
    let sydney = (11 * 3600, vec![(1_775_318_400, 10 * 3600), (1_791_043_200, 11 * 3600)]);
    [("New York", new_york), ("London", london), ("Sydney", sydney)]
        .into_iter()
        .map(|(name, (initial, changes))| {
            let mut table = vec![(i64::MIN, initial)];
            table.extend(changes.iter().copied());
            (name, Zone::new(name, initial, &changes), table)
        })
        .collect()
}

fn offset(table: &[(i64, i32)], utc: i64) -> i64 {
    i64::from(table.iter().take_while(|(at, _)| *at <= utc).last().unwrap().1)
}

/// The oracle: every wall-clock time `wanted` accepts, mapped to its first
/// instant by scanning every minute; a skipped time maps to the change.
fn expected(table: &[(i64, i32)], from: i64, to: i64, wanted: impl Fn(i64) -> bool) -> Vec<i64> {
    let mut firings = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut minute = from - from.rem_euclid(60);
    while minute <= to {
        let (before, now) = (offset(table, minute - 60), offset(table, minute));
        let local = minute + now;
        // The clocks went forward at this minute: the times they skipped
        // fire now.
        let skipped = now > before
            && (minute + before..minute + now)
                .step_by(60)
                .any(|time| wanted(time) && seen.insert(time));
        let occurs = wanted(local) && seen.insert(local);
        if occurs || skipped {
            firings.push(minute);
        }
        minute += 60;
    }
    firings
}

#[test]
fn schedules_fire_once_per_wall_clock_time_across_daylight_saving_changes() {
    type Wanted = (&'static str, fn(i64) -> bool);
    let expressions: [Wanted; 4] = [
        ("30 2 * * *", |local| local.rem_euclid(86_400) == 2 * 3600 + 30 * 60),
        ("30 1 * * *", |local| local.rem_euclid(86_400) == 3600 + 30 * 60),
        ("15 * * * *", |local| local.rem_euclid(3600) == 15 * 60),
        ("*/20 * * * *", |local| local.rem_euclid(1200) == 0),
    ];
    for (zone_name, zone, table) in zones() {
        for change in table.iter().skip(1).map(|(at, _)| *at) {
            let (from, to) = (change - 3 * 86_400, change + 3 * 86_400);
            for (expression, wanted) in &expressions {
                let schedule = Schedule::parse(expression).unwrap().in_zone(zone.clone());
                let mut firings = Vec::new();
                let mut at = u64::try_from(from - 1).unwrap();
                loop {
                    at = schedule.next_after(at);
                    if i64::try_from(at).unwrap() > to {
                        break;
                    }
                    firings.push(i64::try_from(at).unwrap());
                }
                assert_eq!(
                    firings,
                    expected(&table, from, to, wanted),
                    "{expression} in {zone_name} around {change}"
                );
            }
        }
    }
}

// E7: a daily job runs exactly once on each day around the changes.
#[test]
fn a_daily_schedule_runs_once_each_day_through_the_changes() {
    for (zone_name, zone, table) in zones() {
        let schedule = Schedule::parse("30 2 * * *").unwrap().in_zone(zone);
        let days = Mutex::new(std::collections::BTreeMap::<i64, u32>::new());
        let mut at = u64::try_from(table[1].0 - 10 * 86_400).unwrap();
        for _ in 0..20 {
            at = schedule.next_after(at);
            let utc = i64::try_from(at).unwrap();
            let day = (utc + offset(&table, utc)).div_euclid(86_400);
            *days.lock().unwrap().entry(day).or_default() += 1;
        }
        let days = days.into_inner().unwrap();
        assert!(days.values().all(|count| *count == 1), "{zone_name}: {days:?}");
        let (first, last) = (days.keys().next().unwrap(), days.keys().last().unwrap());
        assert_eq!(last - first + 1, 20, "{zone_name}: no day skipped");
    }
}

static HOLDER_RUNS: AtomicU32 = AtomicU32::new(0);

#[derive(Serialize, Deserialize)]
struct HoldsTheConnection;

#[async_trait::async_trait]
impl Job for HoldsTheConnection {
    const KIND: &'static str = "holds-the-connection";
    async fn run(&self, context: &JobContext) -> Result<(), rustnative_core::AppError> {
        HOLDER_RUNS.fetch_add(1, Ordering::SeqCst);
        let connection = context.db.get().unwrap();
        tokio::time::sleep(Duration::from_secs(10)).await;
        drop(connection);
        Ok(())
    }
}

// I4 (U14 review rounds 1 and 2): a job holding its pool's only connection
// across an await, past its lease, neither hangs its worker nor loses its
// lease: renewals use the connection reserved beside the pool, so a second
// worker (another process, with its own pool) polling all the while never
// takes the job.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_holding_the_whole_pool_past_its_lease_keeps_it() {
    // A file, as two processes would share it.
    let path =
        std::env::temp_dir().join(format!("rustnative-whole-pool-{}.db", std::process::id()));
    let path = path.to_str().unwrap().to_owned();
    for suffix in ["", "-wal", "-shm"] {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
    let first = Jobs::new(Db::open(&path, 1).unwrap())
        .unwrap()
        .lease(Duration::from_secs(6))
        .register::<HoldsTheConnection>();
    first.enqueue(&HoldsTheConnection, None).await.unwrap();
    let second = Jobs::new(Db::open(&path, 1).unwrap())
        .unwrap()
        .lease(Duration::from_secs(6))
        .register::<HoldsTheConnection>();
    let polling = tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
        while tokio::time::Instant::now() < deadline {
            second.work_until_idle().await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    tokio::time::timeout(Duration::from_secs(30), first.work_until_idle())
        .await
        .expect("the worker did not hang")
        .unwrap();
    polling.await.unwrap();
    assert_eq!(HOLDER_RUNS.load(Ordering::SeqCst), 1, "the second worker never took it");
    drop(first);
    for suffix in ["", "-wal", "-shm"] {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}

/// A fresh database file for a test, and a way to remove it.
fn file_database(name: &str) -> (String, impl Fn()) {
    let path = std::env::temp_dir().join(format!("rustnative-{name}-{}.db", std::process::id()));
    let path = path.to_str().unwrap().to_owned();
    let clean = {
        let path = path.clone();
        move || {
            for suffix in ["", "-wal", "-shm"] {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "best-effort cleanup: the path may already be gone"
                )]
                let _ = std::fs::remove_file(format!("{path}{suffix}"));
            }
        }
    };
    clean();
    (path, clean)
}

/// Holds a write transaction on `path` for `length`, from another
/// connection, as a long transaction elsewhere in the application would.
fn hold_a_write_transaction(path: &str, length: Duration) -> tokio::task::JoinHandle<()> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let connection = rustnative_server::db::rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch("BEGIN IMMEDIATE; UPDATE _jobs SET kind = kind WHERE 0;").unwrap();
        std::thread::sleep(length);
        connection.execute_batch("COMMIT").unwrap();
    })
}

/// The time in whole seconds, kept by the runtime's timer: a machine whose
/// wall clock is stepped (a virtual machine's, every half minute) would
/// otherwise cut a lease of a few seconds short.
fn steady_clock() -> Arc<AtomicU64> {
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let ticking = Arc::downgrade(&clock);
    tokio::spawn(async move {
        let mut second = tokio::time::interval(Duration::from_secs(1));
        second.tick().await; // The first is at once.
        loop {
            second.tick().await;
            let Some(clock) = ticking.upgrade() else { break };
            clock.fetch_add(1, Ordering::SeqCst);
        }
    });
    clock
}

static PATIENT_RUNS: AtomicU32 = AtomicU32::new(0);

/// One permit for every time a renewal was told that the database is busy.
static RENEWAL_BUSY: Semaphore = Semaphore::const_new(0);

#[derive(Serialize, Deserialize)]
struct Patient;

#[async_trait::async_trait]
impl Job for Patient {
    const KIND: &'static str = "patient";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        PATIENT_RUNS.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(8)).await;
        Ok(())
    }
}

// I4 (U14 review round 3): a write transaction held elsewhere across
// several renewal periods, but for less than the lease, only delays the
// renewal (retried while the database is busy); the job is not taken by a
// second worker polling meanwhile.
//
// The runtime's clock is paused: left alone, it moves only when nothing
// runs, a renewal on the blocking pool included, so a disk that stalls costs
// the lease nothing. The lock is released once a renewal has met it.
#[tokio::test(start_paused = true)]
async fn a_renewal_waits_out_a_write_transaction_shorter_than_the_lease() {
    let (path, clean) = file_database("busy-renewal");
    let clock = steady_clock();
    let db = Db::open(&path, 2).unwrap();
    let told_busy = |_: i32| {
        RENEWAL_BUSY.add_permits(1);
        false // Not waited for here: the renewal is to try again.
    };
    db.reserved(|renewals| renewals.busy_handler(Some(told_busy))).unwrap();
    let first = Jobs::new(db)
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .lease(Duration::from_secs(6))
        .register::<Patient>();
    first.enqueue(&Patient, None).await.unwrap();
    let second = Jobs::new(Db::open(&path, 2).unwrap())
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .lease(Duration::from_secs(6))
        .register::<Patient>();
    let began = tokio::time::Instant::now();
    let working = tokio::spawn(async move { first.work_until_idle().await });
    while PATIENT_RUNS.load(Ordering::SeqCst) == 0 && !working.is_finished() {
        tokio::task::yield_now().await;
    }
    let elsewhere = rustnative_server::db::rusqlite::Connection::open(&path).unwrap();
    elsewhere.execute_batch("BEGIN IMMEDIATE; UPDATE _jobs SET kind = kind WHERE 0;").unwrap();
    // The first renewal is due after 1.25 s, the second after 2.5 s.
    RENEWAL_BUSY.acquire_many(3).await.unwrap().forget();
    let met = began.elapsed();
    assert!(met < Duration::from_secs(2), "one renewal tries until it is let in: {met:?}");
    // Across the next two periods, and short of the 4.375 s at which the
    // worker would give the job up.
    tokio::time::advance(Duration::from_millis(2750)).await;
    assert!(!second.work_one().await.unwrap(), "the job is still the first worker's");
    elsewhere.execute_batch("COMMIT").unwrap();
    // Past the 6 s that the claim alone holds for, and the job's 8 s.
    while began.elapsed() < Duration::from_secs(10) {
        second.work_until_idle().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    working.await.unwrap().unwrap();
    assert_eq!(PATIENT_RUNS.load(Ordering::SeqCst), 1, "the second worker never took it");
    clean();
}

// U14 review, minor: an inherited lease that had run out was renewed, or its
// work begun, when the runtime happened to look at that first: another worker
// may hold the item by then.
#[tokio::test(start_paused = true)]
async fn a_lease_that_ran_out_already_begins_neither_the_work_nor_a_renewal() {
    let hold = Duration::from_secs(8);
    let renewals = Arc::new(AtomicU32::new(0));
    // Which of them it looks at first was left to chance.
    for _ in 0..64 {
        let count = Arc::clone(&renewals);
        let renew = move || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(1)
        };
        let ended = tokio::time::Instant::now();
        let ran = heartbeat_until(async { "ran" }, hold, ended, renew).await;
        assert_eq!(ran.map(|(output, _)| output), Err(LeaseLost));
    }
    // The clock moves only once no renewal runs.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(renewals.load(Ordering::SeqCst), 0);
}

static STUCK_FINISHED: AtomicU32 = AtomicU32::new(0);
static STUCK_STOPPED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
static STUCK_STARTED: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// Notes when its run is stopped.
struct StoppedAt;

impl Drop for StoppedAt {
    fn drop(&mut self) {
        *STUCK_STOPPED.lock().unwrap() = Some(std::time::Instant::now());
    }
}

#[derive(Serialize, Deserialize)]
struct Stuck;

#[async_trait::async_trait]
impl Job for Stuck {
    const KIND: &'static str = "stuck";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        *STUCK_STARTED.lock().unwrap() = Some(std::time::Instant::now());
        let guard = StoppedAt;
        tokio::time::sleep(Duration::from_secs(12)).await;
        STUCK_FINISHED.fetch_add(1, Ordering::SeqCst);
        drop(guard);
        Ok(())
    }
}

// I4 (U14 review round 3): when a write transaction held elsewhere outlasts
// the lease, the holder cannot renew; it learns so before the lease runs
// out, and stops the job rather than working on as if it still owned it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_cannot_renew_stops_the_job_before_its_lease_runs_out() {
    let (path, clean) = file_database("lost-lease");
    let jobs = Jobs::new(Db::open(&path, 2).unwrap())
        .unwrap()
        .with_clock(steady_clock())
        .lease(Duration::from_secs(6))
        .register::<Stuck>();
    jobs.enqueue(&Stuck, None).await.unwrap();
    let working = tokio::spawn(async move { jobs.work_until_idle().await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let blocking = hold_a_write_transaction(&path, Duration::from_secs(9));
    let stopped = async {
        while STUCK_STOPPED.lock().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), stopped).await.expect("the job was stopped");
    // The worker ends here: once the transaction does, the job is due again,
    // and a worker still polling would rightly start its second run.
    working.abort();
    blocking.await.unwrap();
    assert_eq!(STUCK_FINISHED.load(Ordering::SeqCst), 0, "the job was stopped");
    let started = STUCK_STARTED.lock().unwrap().unwrap();
    let stopped = STUCK_STOPPED.lock().unwrap().expect("the job was stopped");
    assert!(
        stopped - started < Duration::from_secs(5),
        "stopped before the lease (5 s of whole seconds) could run out: {:?}",
        stopped - started
    );
    clean();
}

#[derive(Serialize, Deserialize)]
struct Leased;

static LEASED_UNTIL: AtomicU64 = AtomicU64::new(0);

#[async_trait::async_trait]
impl Job for Leased {
    const KIND: &'static str = "leased";
    async fn run(&self, context: &JobContext) -> Result<(), rustnative_core::AppError> {
        let db = context.db.get().map_err(|error| error.to_string())?;
        let until = db.query_row("SELECT run_at FROM _jobs", [], |row| row.get::<_, i64>(0));
        LEASED_UNTIL.store(u64::try_from(until.unwrap()).unwrap(), Ordering::SeqCst);
        Ok(())
    }
}

// U51 D2: the clock was read before the wait for the writer, so a long wait
// left a lease that another worker could take over at once.
#[tokio::test]
async fn the_wait_for_the_writer_does_not_come_off_a_jobs_lease() {
    let db = Db::memory("jobs-late-claim", 4).unwrap();
    let clock = Arc::new(AtomicU64::new(1_000));
    let jobs = Jobs::new(db.clone())
        .unwrap()
        .register::<Leased>()
        .lease(Duration::from_secs(30))
        .with_clock(Arc::clone(&clock));
    jobs.enqueue(&Leased, None).await.unwrap();
    let held = db.blocking_writer().unwrap();
    let worker = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(jobs.work_one()).unwrap()
    });
    while db.writers_waiting() == 0 {
        assert!(!worker.is_finished(), "it ended without waiting for the writer");
        std::thread::yield_now();
    }
    clock.store(1_050, Ordering::SeqCst);
    drop(held);
    assert!(worker.join().unwrap());
    assert_eq!(LEASED_UNTIL.load(Ordering::SeqCst), 1_080, "a lease of 30 s from the claim");
}

#[derive(Serialize, Deserialize)]
struct Ships {
    order: i64,
}

#[async_trait::async_trait]
impl Job for Ships {
    const KIND: &'static str = "ships";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        Ok(())
    }
}

/// Holds the database's writer on a thread of its own until it is dropped.
struct Held(Option<std::sync::mpsc::Sender<&'static str>>, Option<std::thread::JoinHandle<()>>);

fn hold_the_writer(db: &Db) -> Held {
    let (release, released) = std::sync::mpsc::channel::<&str>();
    let (say, holds) = std::sync::mpsc::channel();
    let db = db.clone();
    let thread = std::thread::spawn(move || {
        let held = db.blocking_writer().unwrap();
        say.send(()).unwrap();
        for sql in released {
            held.execute_batch(sql).unwrap();
        }
    });
    holds.recv().unwrap();
    Held(Some(release), Some(thread))
}

impl Held {
    /// Writes with it, before it is dropped. The test's own thread must not hold
    /// the writer it has another task of that thread wait for: `Db` refuses that.
    fn write(&self, sql: &'static str) {
        self.0.as_ref().unwrap().send(sql).unwrap();
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        drop(self.0.take());
        self.1.take().unwrap().join().unwrap();
    }
}

/// Until so many writers wait, `last` being the one that comes last.
async fn waits_to_write<T>(db: &Db, writers: usize, last: &tokio::task::JoinHandle<T>) {
    while db.writers_waiting() < writers {
        assert!(!last.is_finished(), "it ended without waiting for the writer");
        tokio::task::yield_now().await;
    }
    assert_eq!(db.writers_waiting(), writers);
}

fn orders_shipped(db: &Db) -> Vec<String> {
    let connection = db.get().unwrap();
    let mut statement = connection.prepare("SELECT payload FROM _jobs ORDER BY id").unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

// L9-F40: `enqueue` waited for the writer on the runtime's thread, and every
// other request of that thread with it.
#[tokio::test]
async fn an_enqueue_that_waits_to_write_holds_up_no_other_task() {
    let db = Db::memory("jobs-waits-aside", 2).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().register::<Ships>();
    let held = hold_the_writer(&db);
    let queue = jobs.clone();
    let enqueued = tokio::spawn(async move { queue.enqueue(&Ships { order: 1 }, None).await });
    // This task is on the same thread, and goes on.
    waits_to_write(&db, 1, &enqueued).await;
    assert!(!enqueued.is_finished());
    drop(held);
    assert!(enqueued.await.unwrap().unwrap());
}

// L9-F40: a caller that is gone before its turn has enqueued nothing, and
// those behind it keep theirs.
#[tokio::test]
async fn an_enqueue_dropped_as_it_waits_adds_nothing_and_loses_nobodys_turn() {
    let db = Db::memory("jobs-dropped-wait", 2).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().register::<Ships>();
    let held = hold_the_writer(&db);
    let mut waiting = Vec::new();
    for order in 1..=3 {
        let queue = jobs.clone();
        let enqueue = async move { queue.enqueue(&Ships { order }, None).await };
        waiting.push(tokio::spawn(enqueue));
        waits_to_write(&db, waiting.len(), waiting.last().unwrap()).await;
    }
    let second = waiting.remove(1);
    second.abort();
    assert!(second.await.unwrap_err().is_cancelled());
    drop(held);
    for enqueued in waiting {
        assert!(enqueued.await.unwrap().unwrap());
    }
    assert_eq!(orders_shipped(&db), [r#"{"order":1}"#, r#"{"order":3}"#]);
}

/// Says which attempt it is.
#[derive(Serialize, Deserialize)]
struct Counted;

static COUNTED: AtomicU32 = AtomicU32::new(0);

#[async_trait::async_trait]
impl Job for Counted {
    const KIND: &'static str = "counted";
    async fn run(&self, context: &JobContext) -> Result<(), rustnative_core::AppError> {
        COUNTED.store(context.attempt, Ordering::SeqCst);
        Ok(())
    }
}

// L9-F40: its attempts were read before the wait for the writer, and what
// another worker used up meanwhile was left out.
#[tokio::test]
async fn a_job_has_the_attempts_its_row_has_when_it_is_claimed() {
    let db = Db::memory("jobs-attempts", 2).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().register::<Counted>();
    jobs.enqueue(&Counted, None).await.unwrap();
    let held = hold_the_writer(&db);
    let working = tokio::spawn(async move { jobs.work_one().await });
    waits_to_write(&db, 1, &working).await;
    held.write("UPDATE _jobs SET attempts = 1");
    drop(held);
    assert!(working.await.unwrap().unwrap());
    assert_eq!(COUNTED.load(Ordering::SeqCst), 2);
}

// L9-F40: a job stored by itself is lost when the process ends after the
// order's commit, or ships an order that was rolled back.
#[tokio::test]
async fn an_order_and_its_job_are_stored_together_or_not_at_all() {
    let db = Db::memory("jobs-outbox", 2).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().register::<Ships>();
    let table = "CREATE TABLE orders (id INTEGER PRIMARY KEY, item TEXT NOT NULL)";
    db.write(move |connection| Ok(connection.execute_batch(table)?)).await.unwrap();
    let scope = RequestScope::default();
    let place = |item: &'static str, in_stock: bool| {
        let jobs = jobs.clone();
        db.transaction(&scope, move |transaction| {
            transaction.execute("INSERT INTO orders (item) VALUES (?1)", [item])?;
            let order = transaction.last_insert_rowid();
            assert!(jobs.enqueue_in(transaction, &Ships { order }, None)?);
            if in_stock { Ok(()) } else { Err(DbError::Refused("sold out".into())) }
        })
    };
    let stored = || {
        let count = "SELECT COUNT(*) FROM orders";
        let orders: i64 = db.get().unwrap().query_row(count, [], |row| row.get(0)).unwrap();
        (orders, orders_shipped(&db))
    };
    assert!(place("coffee", false).await.is_err());
    assert_eq!(stored(), (0, Vec::new()));
    place("tea", true).await.unwrap();
    assert_eq!(stored(), (1, vec![r#"{"order":1}"#.to_owned()]));
}

// The order was rolled back, and its job was stored alone.
#[tokio::test]
async fn a_job_is_not_stored_once_its_orders_transaction_is_over() {
    let db = Db::memory("jobs-outbox-over", 2).unwrap();
    let jobs = Jobs::new(db.clone()).unwrap().register::<Ships>();
    let scope = RequestScope::default();
    let placed = db.transaction(&scope, move |transaction| {
        transaction.execute_batch("ROLLBACK")?;
        assert!(jobs.enqueue_in(transaction, &Ships { order: 1 }, None).is_err());
        Ok(())
    });
    assert!(placed.await.is_err());
    assert_eq!(orders_shipped(&db), Vec::<String>::new());
}

static BUSY_RUNS: AtomicU32 = AtomicU32::new(0);
static BUSY_ENOUGH: Semaphore = Semaphore::const_new(0);

/// One of a queue that does not empty.
#[derive(Serialize, Deserialize)]
struct Busy;

#[async_trait::async_trait]
impl Job for Busy {
    const KIND: &'static str = "busy";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if BUSY_RUNS.fetch_add(1, Ordering::SeqCst) == 74 {
            BUSY_ENOUGH.add_permits(1);
        }
        Ok(())
    }
}

// Review of server and sync, 15: `run` heard of `shutdown`, and deleted done
// rows, only when no job was due.
#[tokio::test]
async fn a_worker_with_jobs_due_stops_at_shutdown_and_forgets_what_is_done() {
    let db = Db::memory("jobs-busy", 2).unwrap();
    let jobs = Jobs::new(db).unwrap().retain(Duration::ZERO).register::<Busy>();
    for _ in 0..200 {
        jobs.enqueue(&Busy, None).await.unwrap();
    }
    jobs.run(Duration::from_millis(5), async {
        BUSY_ENOUGH.acquire().await.unwrap().forget();
    })
    .await;
    assert_eq!(BUSY_RUNS.load(Ordering::SeqCst), 75, "the running job was finished, no other");
    let left = jobs.inspect().unwrap();
    let of = |status: &str| left.iter().filter(|job| job.status == status).count();
    assert_eq!(of("queued"), 125, "the rest is still due");
    // 75 jobs of 20 ms take over a second, so the rows were swept once.
    assert!(of("done") < 75, "{} done rows kept", of("done"));
}

static QUICK_RUNS: AtomicU32 = AtomicU32::new(0);

/// Waits for nothing.
#[derive(Serialize, Deserialize)]
struct Quick;

#[async_trait::async_trait]
impl Job for Quick {
    const KIND: &'static str = "quick";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        QUICK_RUNS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn jobs_that_wait_for_nothing_leave_a_turn_to_who_sends_the_shutdown() {
    let jobs = Jobs::new(Db::memory("jobs-quick", 2).unwrap()).unwrap().register::<Quick>();
    for _ in 0..50 {
        jobs.enqueue(&Quick, None).await.unwrap();
    }
    let (tell, told) = tokio::sync::oneshot::channel();
    // On this thread's runtime, which has no other.
    let sender = tokio::spawn(async move { tell.send(()) });
    jobs.run(Duration::from_millis(5), async { told.await.unwrap() }).await;
    sender.await.unwrap().unwrap();
    let ran = QUICK_RUNS.load(Ordering::SeqCst);
    assert!(ran < 50, "it heard of it only when no job was left");
}

// Review of server and sync, 20: both read the queue on the thread that
// answers requests, for as long as it takes to pass over what others left.
#[tokio::test]
async fn what_reads_the_whole_queue_holds_up_no_other_task() {
    for starts in [false, true] {
        // The one place for work that blocks is taken, so whoever asks for it
        // waits; and the task that gives it back runs on this thread.
        let db = Db::memory(&format!("jobs-reads-{starts}"), 1).unwrap();
        let jobs = Jobs::new(db.clone()).unwrap().register::<Quick>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let (say, began) = tokio::sync::oneshot::channel();
        let taken = tokio::spawn(async move {
            db.run(move |_| {
                say.send(()).unwrap();
                released.recv().unwrap();
                Ok(())
            })
            .await
        });
        began.await.unwrap();
        let other = tokio::spawn(async move { release.send(()) });
        if starts {
            jobs.run(Duration::from_secs(60), std::future::ready(())).await;
        } else {
            assert!(!jobs.work_one().await.unwrap());
        }
        assert!(other.is_finished(), "starts: {starts}: it held the thread");
        taken.await.unwrap().unwrap();
    }
}

static HALTS_BEGAN: Semaphore = Semaphore::const_new(0);
static HALTS_END: Semaphore = Semaphore::const_new(0);

/// Says that it runs, and ends when the test lets it.
#[derive(Serialize, Deserialize)]
struct Halts;

#[async_trait::async_trait]
impl Job for Halts {
    const KIND: &'static str = "halts";
    async fn run(&self, _: &JobContext) -> Result<(), rustnative_core::AppError> {
        HALTS_BEGAN.add_permits(1);
        HALTS_END.acquire().await?.forget();
        Ok(())
    }
}

// SQLite refuses at once what is locked in a database in memory. A worker
// reports it and goes on after a while; a job whose end was not stored ran
// again, though it was done.
#[tokio::test]
async fn a_worker_goes_on_once_a_lock_in_memory_is_gone() {
    for locked in ["looked for", "claimed", "ended"] {
        let db = Db::memory(&format!("jobs-locked-{}", locked.len()), 4).unwrap();
        let jobs = Jobs::new(db.clone()).unwrap().register::<Halts>();
        jobs.enqueue(&Halts, None).await.unwrap();
        let worker = jobs.clone();
        let mut works = tokio::spawn(async move { worker.work_one().await });
        if locked == "ended" {
            HALTS_BEGAN.acquire().await.unwrap().forget();
        }
        // The worker has not begun yet otherwise: it is of this thread.
        let reader = db.get().unwrap();
        let mut statement = reader.prepare("SELECT id FROM _jobs").unwrap();
        let (mut rows, mut writer) = (None, None);
        if locked == "looked for" {
            let written = "BEGIN; UPDATE _jobs SET attempts = attempts";
            writer.insert(db.blocking_writer().unwrap()).execute_batch(written).unwrap();
        } else {
            assert!(rows.insert(statement.query([]).unwrap()).next().unwrap().is_some());
        }
        HALTS_END.add_permits(1);
        tokio::select! {
            biased;
            done = &mut works => panic!("{locked}: it did not wait: {done:?}"),
            () = tokio::time::sleep(Duration::from_millis(30)) => {}
        }
        drop(rows);
        if let Some(writer) = writer {
            writer.execute_batch("COMMIT").unwrap();
        }
        assert!(works.await.unwrap().unwrap(), "{locked}");
        if locked != "ended" {
            HALTS_BEGAN.acquire().await.unwrap().forget();
        }
        let row = "SELECT status, attempts FROM _jobs";
        let row = db.get().unwrap().query_row(row, [], |row| Ok((row.get(0)?, row.get(1)?)));
        assert_eq!(row.unwrap(), ("done".to_owned(), 1), "{locked}");
    }
}
