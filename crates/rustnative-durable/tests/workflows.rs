//! Workflow executions under contention, failure, and waiting: leases and
//! compare-and-set status changes (L9-F51, Task 0.31), journaled step
//! failures (L9-F52), signal waits (L9-F53), and retried compensations
//! (L9-F39).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

#[path = "common/beside.rs"]
mod beside;
mod common;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use beside::{beside_a_reader, beside_a_write};
use common::steady;
use rustnative_core::AppError;
use rustnative_durable::{
    LocalEngine, Signalled, Status, Workflow, WorkflowContext, WorkflowEngine, WorkflowError,
};
use rustnative_server::db::{Db, rusqlite};

#[derive(Clone, Default)]
struct Counters {
    shipped: Arc<AtomicU32>,
    refunded: Arc<AtomicU32>,
    runs: Arc<AtomicU32>,
}

/// Ships slowly, so two runners overlap inside the step.
struct Ship(Counters);

#[async_trait::async_trait]
impl Workflow for Ship {
    const KIND: &'static str = "ship";
    type Input = ();
    type Output = String;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<String, WorkflowError> {
        let shipped = Arc::clone(&self.0.shipped);
        context
            .step("ship", |_| async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                shipped.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await?;
        let refunded = Arc::clone(&self.0.refunded);
        context.compensate("refund", move |_| async move {
            refunded.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        Ok("shipped".into())
    }
}

// L9-F51: two runners of one engine claim the execution once between them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_runners_run_each_step_once_and_agree_on_the_outcome() {
    let counters = Counters::default();
    let db = Db::memory("workflow-two-runners", 4).unwrap();
    let engine = LocalEngine::new(db).unwrap().register(Ship(counters.clone()));
    engine.start::<Ship>("order", &()).await.unwrap();
    let other = engine.clone();
    tokio::join!(engine.run_until_idle(), other.run_until_idle());
    assert_eq!(counters.shipped.load(Ordering::SeqCst), 1, "shipped once");
    assert_eq!(counters.refunded.load(Ordering::SeqCst), 0, "nothing was undone");
    assert_eq!(engine.status("order").unwrap(), Some(Status::Completed("\"shipped\"".into())));
}

/// Charges; when the charge is declined, waits an hour and says so.
struct Charge(Arc<AtomicU32>);

#[async_trait::async_trait]
impl Workflow for Charge {
    const KIND: &'static str = "charge";
    type Input = ();
    type Output = String;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<String, WorkflowError> {
        let attempts = Arc::clone(&self.0);
        let charged = context
            .step("charge", |_| async move {
                if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(std::io::Error::other("declined").into())
                } else {
                    Ok(())
                }
            })
            .await;
        match charged {
            Ok(()) => {
                context.step("ship", |_| async { Ok(()) }).await?;
                Ok("shipped".into())
            }
            Err(WorkflowError::Failed(why)) => {
                context.sleep(Duration::from_secs(3600)).await?;
                Ok(format!("told the customer: {why}"))
            }
            Err(other) => Err(other),
        }
    }
}

/// A workflow that keeps the failure of its step for the test.
struct KeepsFailure(Arc<Mutex<Vec<AppError>>>);

#[async_trait::async_trait]
impl Workflow for KeepsFailure {
    const KIND: &'static str = "keeps-failure";
    type Input = ();
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let written = context.step("write", |_| async { Err::<(), _>(denied.into()) }).await;
        let Err(WorkflowError::Failed(why)) = written else { panic!("{written:?}") };
        self.0.lock().unwrap().push(why);
        context.sleep(Duration::from_secs(1)).await
    }
}

// ERR-1: the step's own error when it fails, and what it said on a replay.
#[tokio::test]
async fn a_failed_step_answers_with_its_own_error() {
    let failures = Arc::default();
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let engine = LocalEngine::new(Db::memory("workflows-own-error", 2).unwrap())
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(KeepsFailure(Arc::clone(&failures)));
    engine.start::<KeepsFailure>("r", &()).await.unwrap();
    engine.run_until_idle().await;
    clock.fetch_add(2_000, Ordering::SeqCst);
    engine.run_until_idle().await;
    let failures = failures.lock().unwrap();
    let [first, replayed] = failures.as_slice() else { panic!("{failures:?}") };
    let kind = first.as_error().downcast_ref().map(std::io::Error::kind);
    assert_eq!(kind, Some(std::io::ErrorKind::PermissionDenied), "{first:?}");
    assert!(!replayed.as_error().is::<std::io::Error>(), "the journal holds text");
    assert_eq!(first, replayed, "which says the same");
}

// L9-F52: a failed step is journaled, so a replay takes the same branch.
#[tokio::test]
async fn a_handled_step_failure_is_replayed_not_rerun() {
    let attempts = Arc::new(AtomicU32::new(0));
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-step-failure", 2).unwrap();
    let engine = LocalEngine::new(db)
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(Charge(Arc::clone(&attempts)));
    engine.start::<Charge>("c", &()).await.unwrap();
    engine.run_until_idle().await;
    assert_eq!(engine.status("c").unwrap(), Some(Status::Running), "sleeping after the decline");
    clock.fetch_add(3_600_000, Ordering::SeqCst);
    engine.run_until_idle().await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1, "the charge ran once");
    assert_eq!(
        engine.status("c").unwrap(),
        Some(Status::Completed("\"told the customer: declined\"".into()))
    );
}

/// Waits for an approval, counting how often it runs.
struct Approve(Counters);

#[async_trait::async_trait]
impl Workflow for Approve {
    const KIND: &'static str = "approve";
    type Input = ();
    type Output = bool;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<bool, WorkflowError> {
        self.0.runs.fetch_add(1, Ordering::SeqCst);
        for index in 0..20 {
            context.step(&format!("prepare {index}"), |_| async { Ok(()) }).await?;
        }
        context.signal("approve").await
    }
}

// L9-F53: a workflow waiting for a signal does no work until it arrives.
#[tokio::test]
async fn a_workflow_waiting_for_a_signal_is_not_replayed_each_tick() {
    let counters = Counters::default();
    let db = Db::memory("workflow-signal-wait", 2).unwrap();
    let engine = LocalEngine::new(db).unwrap().register(Approve(counters.clone()));
    engine.start::<Approve>("a", &()).await.unwrap();
    for _ in 0..10 {
        engine.run_until_idle().await;
    }
    assert_eq!(counters.runs.load(Ordering::SeqCst), 1, "one run, then waiting");
    assert_eq!(engine.signal("a", "approve", &true).await.unwrap(), Signalled::Taken);
    engine.run_until_idle().await;
    assert_eq!(counters.runs.load(Ordering::SeqCst), 2);
    assert_eq!(engine.status("a").unwrap(), Some(Status::Completed("true".into())));
}

// U46, after U36 N2: the failure, which is stored and shown, quoted what the
// signal and the input held.
#[tokio::test]
async fn a_signal_that_does_not_decode_is_not_quoted_in_the_failure() {
    let db = Db::memory("workflow-odd-signal", 2).unwrap();
    let engine = LocalEngine::new(db).unwrap().register(Approve(Counters::default()));
    engine.start::<Approve>("a", &()).await.unwrap();
    assert_eq!(engine.signal("a", "approve", &"typed").await.unwrap(), Signalled::Taken);
    engine.run_until_idle().await;
    let status = engine.status("a").unwrap();
    assert!(matches!(&status, Some(Status::Parked(why)) if why.contains("Data error at line 1")));
    assert!(!format!("{status:?}").contains("typed"), "{status:?}");
}

#[tokio::test]
async fn an_input_that_does_not_decode_is_not_quoted_in_the_failure() {
    let db = Db::memory("workflow-odd-input", 2).unwrap();
    let engine = LocalEngine::new(db).unwrap().register(Approve(Counters::default()));
    engine.start_raw(Approve::KIND, "a", r#""typed""#).await.unwrap();
    engine.run_until_idle().await;
    let status = engine.status("a").unwrap();
    assert!(matches!(&status, Some(Status::Parked(why)) if why.contains("Data error at line 1")));
    assert!(!format!("{status:?}").contains("typed"), "{status:?}");
}

/// Charges, then fails to ship; the refund fails once before it works.
struct Saga(Counters);

#[async_trait::async_trait]
impl Workflow for Saga {
    const KIND: &'static str = "saga";
    type Input = ();
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        context.step("charge", |_| async { Ok(()) }).await?;
        let refunded = Arc::clone(&self.0.refunded);
        context.compensate("refund", move |_| async move {
            if refunded.fetch_add(1, Ordering::SeqCst) == 0 {
                Err("the bank is down".into())
            } else {
                Ok(())
            }
        });
        context.step("ship", |_| async { Err::<(), _>("the courier refused".into()) }).await?;
        Ok(())
    }
}

// L9-F39: a compensation that fails is retried until it succeeds.
#[tokio::test]
async fn a_failed_compensation_is_retried() {
    let counters = Counters::default();
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-compensation-retry", 2).unwrap();
    let engine = LocalEngine::new(db)
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(Saga(counters.clone()));
    engine.start::<Saga>("s", &()).await.unwrap();
    engine.run_until_idle().await;
    assert!(
        matches!(engine.status("s").unwrap(), Some(Status::Compensating(ref why)) if why.contains("bank")),
        "not finished while a compensation is owed: {:?}",
        engine.status("s").unwrap()
    );
    clock.fetch_add(3_600_000, Ordering::SeqCst);
    engine.run_until_idle().await;
    assert_eq!(counters.refunded.load(Ordering::SeqCst), 2, "retried once, then done");
    let Some(Status::Failed(why)) = engine.status("s").unwrap() else {
        panic!("{:?}", engine.status("s").unwrap())
    };
    assert!(why.contains("courier"), "{why}");
}

/// Panics on every run.
struct Crashes(Arc<AtomicU32>);

/// What a panic is raised with, whose own drop panics too.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's own drop");
    }
}

#[async_trait::async_trait]
impl Workflow for Crashes {
    const KIND: &'static str = "crashes";
    type Input = ();
    type Output = ();

    async fn run(&self, _: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 1 {
            std::panic::panic_any(Bomb);
        }
        panic!("a bug");
    }
}

// L9-F39 (panics), Task 8.5: a panicking execution does not stop the
// others, and one that crashes every attempt is parked, not looped.
#[tokio::test]
async fn a_crash_loop_is_parked_and_does_not_stop_other_executions() {
    let runs = Arc::new(AtomicU32::new(0));
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-crash-loop", 2).unwrap();
    let engine = LocalEngine::new(db)
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(Crashes(Arc::clone(&runs)))
        .register(Ship(Counters::default()));
    engine.start::<Crashes>("bad", &()).await.unwrap();
    engine.start::<Ship>("good", &()).await.unwrap();
    engine.run_until_idle().await;
    assert_eq!(engine.status("good").unwrap(), Some(Status::Completed("\"shipped\"".into())));
    assert_eq!(engine.status("bad").unwrap(), Some(Status::Running), "retried with backoff");
    for _ in 0..10 {
        clock.fetch_add(7_200_000, Ordering::SeqCst);
        engine.run_until_idle().await;
    }
    assert_eq!(runs.load(Ordering::SeqCst), 5, "five attempts, then parked");
    let Some(Status::Parked(why)) = engine.status("bad").unwrap() else {
        panic!("{:?}", engine.status("bad").unwrap())
    };
    assert_eq!(
        why,
        "it stopped without an outcome in 5 runs; the last reason noted: interrupted: it panicked"
    );
    assert!(engine.resume("bad").await.unwrap());
    engine.run_until_idle().await;
    assert_eq!(runs.load(Ordering::SeqCst), 6, "resumed by a person");
}

/// Its first run never finishes its step, as if its process died there.
struct Hangs(Arc<Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl Workflow for Hangs {
    const KIND: &'static str = "hangs";
    type Input = ();
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        let keys = Arc::clone(&self.0);
        context
            .step("call", |key| async move {
                let first = {
                    let mut keys = keys.lock().unwrap();
                    keys.push(key);
                    keys.len() == 1
                };
                if first {
                    std::future::pending::<()>().await;
                }
                Ok(())
            })
            .await
    }
}

// Task 0.31: a runner that died holds its lease until it expires; then
// another runner carries on, repeating the step's idempotency key.
#[tokio::test(start_paused = true)]
async fn a_dead_runners_lease_expires_and_another_runner_carries_on() {
    let keys = Arc::new(Mutex::new(Vec::new()));
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-lease-expiry", 2).unwrap();
    steady(&db);
    let engine = LocalEngine::new(db)
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(Hangs(Arc::clone(&keys)));
    engine.start::<Hangs>("h", &()).await.unwrap();
    let dead = engine.clone();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test only waits for the work to settle; whether it finished in time is checked after"
    )]
    let _ = tokio::time::timeout(Duration::from_millis(100), dead.run_until_idle()).await;
    engine.run_until_idle().await;
    assert_eq!(keys.lock().unwrap().len(), 1, "the lease is still held");
    clock.fetch_add(61_000, Ordering::SeqCst);
    engine.run_until_idle().await;
    assert_eq!(engine.status("h").unwrap(), Some(Status::Completed("null".into())));
    let keys = keys.lock().unwrap().clone();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], keys[1], "the retry repeats the idempotency key");
}

// Task 1.9: the current (version 2) journal, frozen, still resumes: an
// expired lease is taken over and the recorded step is not run again.
#[tokio::test]
async fn fixture_v2_still_loads() {
    let reserved = Arc::new(AtomicU32::new(0));
    let db = Db::memory("workflow-journal-v2", 1).unwrap();
    db.blocking_writer()
        .unwrap()
        .execute_batch(include_str!("fixtures/workflow-journal-v2.sql"))
        .unwrap();
    let clock = Arc::new(AtomicU64::new(2000));
    let engine =
        LocalEngine::new(db).unwrap().with_clock(clock).register(Fixture(Arc::clone(&reserved)));
    engine.run_until_idle().await;
    assert_eq!(engine.status("order-2").unwrap(), Some(Status::Completed("8".into())));
    assert_eq!(reserved.load(Ordering::SeqCst), 0, "the recorded step was not run again");
    let parked = engine.status("order-3").unwrap();
    assert!(matches!(&parked, Some(Status::Parked(why)) if why.contains("bank")), "{parked:?}");
    assert!(engine.resume("order-3").await.unwrap());
    let undoing = engine.status("order-3").unwrap();
    assert!(matches!(undoing, Some(Status::Compensating(_))), "it was being undone: {undoing:?}");
}

/// The fixture's workflow: reserve, sleep, ship.
struct Fixture(Arc<AtomicU32>);

#[async_trait::async_trait]
impl Workflow for Fixture {
    const KIND: &'static str = "fixture";
    type Input = ();
    type Output = u32;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<u32, WorkflowError> {
        let reserved = Arc::clone(&self.0);
        let items: u32 = context
            .step("reserve", |_| async move {
                reserved.fetch_add(1, Ordering::SeqCst);
                Ok(1)
            })
            .await?;
        context.sleep(Duration::from_secs(3600)).await?;
        context.step("ship", |_| async move { Ok(items + 1) }).await
    }
}

// L9-F49 (workflows), Task 8.5: finished executions and their journals
// are deleted after the retention window, so the journal stays bounded.
#[tokio::test]
async fn finished_executions_are_deleted_after_the_retention_window() {
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-retention", 1).unwrap();
    let engine = LocalEngine::new(db.clone())
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .retain(Duration::from_secs(60))
        .register(Ship(Counters::default()));
    for index in 0..20 {
        engine.start::<Ship>(&format!("o{index}"), &()).await.unwrap();
    }
    engine.run_until_idle().await;
    assert_eq!(engine.status("o0").unwrap(), Some(Status::Completed("\"shipped\"".into())));
    clock.fetch_add(61_000, Ordering::SeqCst);
    engine.run_until_idle().await;
    assert_eq!(engine.status("o0").unwrap(), None);
    let left: i64 = db
        .get()
        .unwrap()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM _workflows) + (SELECT COUNT(*) FROM _workflow_steps)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}

// --- Task 8.5: a small workflow language, crashed at every step ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Op {
    Step,
    Fail,
    Transactional,
    Sleep,
    Signal,
    /// A step that is undone if the program fails later.
    Undoable,
    /// The program fails, and undoes what it did.
    GiveUp,
}

/// Where the process dies: at the `at`-th of the points a run comes to (0:
/// nowhere).
#[derive(Default)]
struct Crash {
    at: u32,
    points: AtomicU32,
    /// Whether an outside effect had happened that the journal did not know.
    unrecorded: AtomicBool,
}

impl Crash {
    /// Before the journal is written: after an outside effect of its own, if
    /// `effect`.
    fn before_the_write(&self, effect: bool) {
        if self.points.fetch_add(1, Ordering::SeqCst) + 1 == self.at {
            self.unrecorded.store(effect, Ordering::SeqCst);
            panic!("the process died here");
        }
    }

    /// After the journal was written, and before anything else happens.
    fn after_the_write(&self) {
        self.before_the_write(false);
    }
}

/// Runs a program of `Op`s, and crashes where `crash` says.
struct Program {
    effects: Arc<Mutex<Vec<String>>>,
    crash: Arc<Crash>,
}

#[async_trait::async_trait]
impl Workflow for Program {
    const KIND: &'static str = "program";
    type Input = Vec<Op>;
    type Output = String;

    async fn run(
        &self,
        context: &mut WorkflowContext,
        ops: Vec<Op>,
    ) -> Result<String, WorkflowError> {
        use std::fmt::Write as _;
        let mut output = String::new();
        for (index, op) in ops.into_iter().enumerate() {
            let crash = Arc::clone(&self.crash);
            match op {
                Op::Step | Op::Fail | Op::Undoable => {
                    let effects = Arc::clone(&self.effects);
                    let result = context
                        .step(&format!("op {index}"), |key| async move {
                            effects.lock().unwrap().push(key.clone());
                            crash.before_the_write(true);
                            if op == Op::Fail { Err(key.into()) } else { Ok(index) }
                        })
                        .await;
                    match result {
                        Ok(value) => write!(output, "s{value} ").unwrap(),
                        Err(WorkflowError::Failed(why)) => write!(output, "f({why}) ").unwrap(),
                        Err(other) => return Err(other),
                    }
                    if op == Op::Undoable {
                        let (effects, crash) = (Arc::clone(&self.effects), Arc::clone(&self.crash));
                        context.compensate(&format!("op {index}"), move |_| async move {
                            // The one before it was recorded.
                            crash.after_the_write();
                            effects.lock().unwrap().push(format!("undo {index}"));
                            crash.before_the_write(true);
                            Ok(())
                        });
                    }
                }
                Op::Transactional => {
                    let value: usize = context
                        .transactional_step(&format!("op {index}"), move |tx| {
                            tx.execute(
                                "INSERT INTO effects (op) VALUES (?1)",
                                [i64::try_from(index).unwrap()],
                            )?;
                            crash.before_the_write(false);
                            Ok(index)
                        })
                        .await?;
                    write!(output, "t{value} ").unwrap();
                }
                Op::Sleep => context.sleep(Duration::from_secs(3600)).await?,
                Op::Signal => {
                    let value: u32 = context.signal("go").await?;
                    write!(output, "g{value} ").unwrap();
                }
                Op::GiveUp => {
                    return Err(WorkflowError::Failed(format!("op {index} gave up").into()));
                }
            }
            self.crash.after_the_write();
        }
        Ok(output)
    }
}

/// What came of a program.
struct Ran {
    status: Option<Status>,
    /// The outside effects' keys, in order.
    keys: Vec<String>,
    /// The rows the transactional steps wrote.
    rows: i64,
    crash: Arc<Crash>,
}

/// Runs `ops` to the end with a crash at the `at`-th point (0 for none).
async fn execute(ops: &[Op], at: u32, name: &str) -> Ran {
    let effects = Arc::new(Mutex::new(Vec::new()));
    let crash = Arc::new(Crash { at, ..Crash::default() });
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory(name, 1).unwrap();
    db.blocking_writer()
        .unwrap()
        .execute_batch("CREATE TABLE effects (op INTEGER NOT NULL)")
        .unwrap();
    let engine = LocalEngine::new(db.clone())
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(Program { effects: Arc::clone(&effects), crash: Arc::clone(&crash) });
    engine.start::<Program>("p", &ops.to_vec()).await.unwrap();
    let signals = ops.iter().filter(|op| **op == Op::Signal).count();
    for index in 0..signals {
        assert_eq!(engine.signal("p", "go", &index).await.unwrap(), Signalled::Taken);
    }
    for _ in 0..40 {
        engine.run_until_idle().await;
        if !matches!(engine.status("p").unwrap(), Some(Status::Running | Status::Compensating(_))) {
            break;
        }
        clock.fetch_add(7_200_000, Ordering::SeqCst);
    }
    let rows: i64 =
        db.get().unwrap().query_row("SELECT COUNT(*) FROM effects", [], |row| row.get(0)).unwrap();
    let keys = effects.lock().unwrap().clone();
    Ran { status: engine.status("p").unwrap(), keys, rows, crash }
}

#[tokio::test]
async fn replay_after_a_crash_at_any_step_gives_the_same_result_and_effects() {
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut random = move |below: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed % below).unwrap()
    };
    // Three times, as only every second program gives up.
    let undoable = [Op::Undoable; 3];
    let all = [Op::Step, Op::Fail, Op::Transactional, Op::Sleep, Op::Signal];
    let all = [&all[..], &undoable].concat();
    let mut undone = 0;
    for program in 0..30 {
        let mut ops: Vec<Op> = (0..=random(6)).map(|_| all[random(8)]).collect();
        if program % 2 == 0 {
            ops.push(Op::GiveUp);
        }
        let whole = execute(&ops, 0, &format!("program-{program}")).await;
        let mut undos = Vec::new();
        if program % 2 == 0 {
            let why = format!("op {} gave up", ops.len() - 1);
            assert_eq!(whole.status, Some(Status::Failed(why)), "{ops:?}");
            let undoable = (0..ops.len()).rev().filter(|index| ops[*index] == Op::Undoable);
            undos.extend(undoable.map(|index| format!("undo {index}")));
        } else {
            assert!(matches!(whole.status, Some(Status::Completed(_))), "{ops:?}");
        }
        let ran = whole.keys.iter().filter(|key| key.starts_with("undo")).cloned();
        assert_eq!(ran.collect::<Vec<_>>(), undos, "{ops:?}: undone once each, the newest first");
        undone += undos.len();
        for at in 1..=whole.crash.points.load(Ordering::SeqCst) {
            let crashed = execute(&ops, at, &format!("program-{program}-crash-{at}")).await;
            assert_eq!(crashed.status, whole.status, "{ops:?}, crashing at point {at}");
            assert_eq!(crashed.rows, whole.rows, "{ops:?}: transactional effects exactly once");
            // An outside effect the journal did not know of happens again,
            // with the same key; one that it knew of never does.
            let repeats = usize::from(crashed.crash.unrecorded.load(Ordering::SeqCst));
            let mut keys = crashed.keys;
            assert_eq!(keys.len(), whole.keys.len() + repeats, "{ops:?}, point {at}: {keys:?}");
            keys.dedup();
            assert_eq!(keys, whole.keys, "{ops:?}, crashing at point {at}");
        }
    }
    assert!(undone > 10, "the programs undo something: {undone}");
}

/// Charges, fails to ship, and its refund always fails.
struct HopelessSaga(Arc<AtomicU32>);

#[async_trait::async_trait]
impl Workflow for HopelessSaga {
    const KIND: &'static str = "hopeless-saga";
    type Input = ();
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        context.step("charge", |_| async { Ok(()) }).await?;
        let attempts = Arc::clone(&self.0);
        context.compensate("refund", move |_| async move {
            attempts.fetch_add(1, Ordering::SeqCst);
            Err("the bank is gone".into())
        });
        context.step("ship", |_| async { Err::<(), _>("the courier refused".into()) }).await?;
        Ok(())
    }
}

// I3 (U14 review): a compensation that fails on every attempt is parked
// for a person after a bounded number of attempts, not retried forever.
#[tokio::test]
async fn a_compensation_that_always_fails_is_parked() {
    let attempts = Arc::new(AtomicU32::new(0));
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-hopeless-compensation", 2).unwrap();
    let engine = LocalEngine::new(db)
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(HopelessSaga(Arc::clone(&attempts)));
    engine.start::<HopelessSaga>("h", &()).await.unwrap();
    for _ in 0..20 {
        engine.run_until_idle().await;
        clock.fetch_add(7_200_000, Ordering::SeqCst);
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 5, "five attempts, then a person decides");
    let Some(Status::Parked(why)) = engine.status("h").unwrap() else {
        panic!("{:?}", engine.status("h").unwrap())
    };
    assert!(why.contains("courier") && why.contains("bank"), "{why}");
    assert!(engine.resume("h").await.unwrap());
    engine.run_until_idle().await;
    assert_eq!(attempts.load(Ordering::SeqCst), 6, "resumed: the compensation runs again");
}

/// Ships slowly the first time, at once afterwards.
struct SlowShip(Counters);

#[async_trait::async_trait]
impl Workflow for SlowShip {
    const KIND: &'static str = "slow-ship";
    type Input = ();
    type Output = String;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<String, WorkflowError> {
        let shipped = Arc::clone(&self.0.shipped);
        context
            .step("ship", |_| async move {
                if shipped.fetch_add(1, Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                Ok(())
            })
            .await?;
        let refunded = Arc::clone(&self.0.refunded);
        context.compensate("refund", move |_| async move {
            refunded.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        Ok("shipped".into())
    }
}

// M1 (U14 review), L9-F51: a runner whose lease expired mid-step neither
// records its step nor changes the status; the runner that claimed the
// execution after it decides the outcome.
#[tokio::test(start_paused = true)]
async fn a_runner_that_lost_its_lease_changes_nothing() {
    let counters = Counters::default();
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-lost-lease", 4).unwrap();
    steady(&db);
    let engine = LocalEngine::new(db.clone())
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(SlowShip(counters.clone()));
    engine.start::<SlowShip>("o", &()).await.unwrap();
    let slow = engine.clone();
    let first = tokio::spawn(async move { slow.run_until_idle().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The first runner is inside its step; its lease runs out.
    clock.fetch_add(61_000, Ordering::SeqCst);
    engine.run_until_idle().await;
    assert_eq!(engine.status("o").unwrap(), Some(Status::Completed("\"shipped\"".into())));
    first.await.unwrap();
    assert_eq!(engine.status("o").unwrap(), Some(Status::Completed("\"shipped\"".into())));
    assert_eq!(counters.refunded.load(Ordering::SeqCst), 0, "the loser undid nothing");
    let steps: i64 = db
        .get()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM _workflow_steps WHERE workflow = 'o'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(steps, 1, "the step is recorded once");
}

/// Pays, while (as another runner would) a row for the same position is
/// recorded under it.
struct Contended(Db, Arc<AtomicU32>);

#[async_trait::async_trait]
impl Workflow for Contended {
    const KIND: &'static str = "contended";
    type Input = ();
    type Output = u32;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<u32, WorkflowError> {
        let (db, runs) = (self.0.clone(), Arc::clone(&self.1));
        context
            .step("pay", |key| async move {
                runs.fetch_add(1, Ordering::SeqCst);
                let (id, position) = key.rsplit_once(':').unwrap();
                db.blocking_writer()
                    .unwrap()
                    .execute(
                        "INSERT INTO _workflow_steps (workflow, position, name, result, ok)
                         VALUES (?1, ?2, 'pay', '2', 1)",
                        rustnative_server::db::rusqlite::params![
                            id,
                            position.parse::<i64>().unwrap()
                        ],
                    )
                    .unwrap();
                Ok(1)
            })
            .await
    }
}

// M1 (U14 review rounds 1 and 2): a journal-key conflict means another
// runner recorded the step. The run is interrupted, not failed, and the
// replay takes the recorded result.
#[tokio::test]
async fn a_journal_key_conflict_interrupts_and_the_replay_takes_the_recorded_step() {
    let runs = Arc::new(AtomicU32::new(0));
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-journal-conflict", 2).unwrap();
    let engine = LocalEngine::new(db.clone())
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(Contended(db, Arc::clone(&runs)));
    engine.start::<Contended>("p", &()).await.unwrap();
    engine.run_until_idle().await;
    assert_eq!(engine.status("p").unwrap(), Some(Status::Running), "interrupted, not failed");
    clock.fetch_add(60_000, Ordering::SeqCst);
    engine.run_until_idle().await;
    assert_eq!(engine.status("p").unwrap(), Some(Status::Completed("2".into())));
    assert_eq!(runs.load(Ordering::SeqCst), 1, "the recorded step was not run again");
}

/// Answers until when its execution is leased.
struct Leased(Db);

#[async_trait::async_trait]
impl Workflow for Leased {
    const KIND: &'static str = "leased";
    type Input = ();
    type Output = i64;

    async fn run(&self, _: &mut WorkflowContext, (): ()) -> Result<i64, WorkflowError> {
        let until = "SELECT lease_until FROM _workflows";
        Ok(self.0.get().unwrap().query_row(until, [], |row| row.get(0)).unwrap())
    }
}

// U51 D2: the clock was read before the wait for the writer, so a long wait
// left a lease that another runner could take over at once.
#[tokio::test]
async fn the_wait_for_the_writer_does_not_come_off_an_executions_lease() {
    let db = Db::memory("workflow-late-claim", 4).unwrap();
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let engine = LocalEngine::new(db.clone())
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(Leased(db.clone()));
    engine.start::<Leased>("late", &()).await.unwrap();
    let (runner, held) = (engine.clone(), db.blocking_writer().unwrap());
    let running = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(runner.run_until_idle());
    });
    while db.writers_waiting() == 0 {
        assert!(!running.is_finished(), "it ended without waiting for the writer");
        std::thread::yield_now();
    }
    clock.fetch_add(50_000, Ordering::SeqCst);
    drop(held);
    running.join().unwrap();
    assert_eq!(engine.status("late").unwrap(), Some(Status::Completed("1110000".into())));
}

/// Charges, fails to ship, and refunds slowly the first time: the refund
/// says that it began, and ends when the test lets it.
#[derive(Clone, Default)]
struct SlowRefund {
    keys: Arc<Mutex<Vec<String>>>,
    began: Arc<tokio::sync::Notify>,
    end: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl Workflow for SlowRefund {
    const KIND: &'static str = "slow-refund";
    type Input = ();
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        let charged = Arc::clone(&self.keys);
        context
            .step("charge", |key| async move {
                charged.lock().unwrap().push(key);
                Ok(())
            })
            .await?;
        let this = self.clone();
        context.compensate("refund", move |key| async move {
            let first = {
                let mut keys = this.keys.lock().unwrap();
                keys.push(key);
                keys.len() == 2
            };
            if first {
                this.began.notify_one();
                this.end.notified().await;
            }
            Ok(())
        });
        context.step("ship", |_| async { Err::<(), _>("the courier refused".into()) }).await
    }
}

/// An engine on `db` whose clock the test moves, and an execution of
/// [`SlowRefund`] whose runner is inside the refund.
async fn refunding(
    name: &str,
) -> (SlowRefund, Db, Arc<AtomicU64>, LocalEngine, tokio::task::JoinHandle<()>) {
    let saga = SlowRefund::default();
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory(name, 4).unwrap();
    steady(&db);
    let engine =
        LocalEngine::new(db.clone()).unwrap().with_clock(Arc::clone(&clock)).register(saga.clone());
    engine.start::<SlowRefund>("o", &()).await.unwrap();
    let slow = engine.clone();
    let first = tokio::spawn(async move { slow.run_until_idle().await });
    saga.began.notified().await;
    (saga, db, clock, engine, first)
}

/// A quarter of the lease goes by, on the engine's clock and on the paused
/// runtime's: whoever holds the lease has renewed it when this returns.
async fn quarter_of_the_lease(clock: &AtomicU64) {
    clock.fetch_add(15_000, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(15_001)).await;
}

// L9-F51: the lease was renewed only while the workflow's own code ran, so
// an undo longer than the rest of it was run by a second runner too: a
// refund made twice.
#[tokio::test(start_paused = true)]
async fn an_undo_longer_than_the_lease_runs_once() {
    let (saga, _db, clock, engine, first) = refunding("workflow-slow-undo").await;
    for _ in 0..8 {
        quarter_of_the_lease(&clock).await;
        engine.run_until_idle().await;
    }
    assert_eq!(saga.keys.lock().unwrap().len(), 2, "one charge, one refund");
    assert!(matches!(engine.status("o").unwrap(), Some(Status::Compensating(_))));
    saga.end.notify_one();
    first.await.unwrap();
    engine.run_until_idle().await;
    assert_eq!(engine.status("o").unwrap(), Some(Status::Failed("the courier refused".into())));
    assert_eq!(saga.keys.lock().unwrap().len(), 2);
}

// L9-F51: a runner whose lease is gone stops its undo and records nothing;
// whoever undoes it after that uses the same idempotency key, which is no
// step's.
#[tokio::test(start_paused = true)]
async fn an_undo_whose_lease_is_lost_stops_and_repeats_its_key() {
    let (saga, db, clock, engine, first) = refunding("workflow-lost-undo").await;
    // As a runner that claimed it after this one's lease had run out.
    let taken = "UPDATE _workflows SET lease = 'another', lease_until = ?1";
    let until = i64::try_from(clock.load(Ordering::SeqCst) + 60_000).unwrap();
    db.blocking_writer().unwrap().execute(taken, [until]).unwrap();
    // It ends although nothing lets the refund end.
    let ended = tokio::time::timeout(Duration::from_secs(600), first).await;
    ended.expect("it goes on without its lease").unwrap();
    let undone = "SELECT COUNT(*) FROM _workflow_steps WHERE name = 'compensate:refund'";
    let undone: i64 = db.get().unwrap().query_row(undone, [], |row| row.get(0)).unwrap();
    assert_eq!(undone, 0, "the loser recorded nothing");
    assert!(matches!(engine.status("o").unwrap(), Some(Status::Compensating(_))));
    clock.fetch_add(61_000, Ordering::SeqCst);
    engine.run_until_idle().await;
    assert_eq!(engine.status("o").unwrap(), Some(Status::Failed("the courier refused".into())));
    let keys = saga.keys.lock().unwrap().clone();
    assert_eq!(keys.len(), 3, "a charge, the refund that was stopped, and the one after it");
    assert_eq!(keys[1], keys[2], "the refund repeats its key");
    assert_ne!(keys[0], keys[1], "and it is not the charge's");
}

/// Its undo panics before there is anything to wait for.
struct UndoPanics;

#[async_trait::async_trait]
impl Workflow for UndoPanics {
    const KIND: &'static str = "undo-panics";
    type Input = ();
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        #[expect(clippy::panic, reason = "what the test is about")]
        fn refund(_: &str) -> std::future::Ready<Result<(), AppError>> {
            panic!("no such account")
        }
        context.compensate("refund", |key| refund(&key));
        context.step("ship", |_| async { Err::<(), _>("the courier refused".into()) }).await
    }
}

// L9-F51, one step beside: such a panic left `run_until_idle`, with the
// execution leased, and took the executions behind it along.
#[tokio::test]
async fn an_undo_that_panics_before_it_returns_a_future_is_retried() {
    let db = Db::memory("workflow-undo-panics", 2).unwrap();
    let engine =
        LocalEngine::new(db).unwrap().register(UndoPanics).register(Ship(Counters::default()));
    engine.start::<UndoPanics>("a", &()).await.unwrap();
    engine.start::<Ship>("b", &()).await.unwrap();
    engine.run_until_idle().await;
    assert!(
        matches!(engine.status("a").unwrap(), Some(Status::Compensating(why)) if why.contains("panicked"))
    );
    assert_eq!(engine.status("b").unwrap(), Some(Status::Completed("\"shipped\"".into())));
}

/// What a workflow makes of what a call to its context answered.
type Handled<T> = fn(Result<T, WorkflowError>) -> Result<T, WorkflowError>;

/// Reserves (undone by releasing), charges an amount held as a `T`, waits
/// an hour, and takes a decision held as a `T`. Two versions of it differ in
/// `T`.
struct Priced<T> {
    released: Arc<AtomicU32>,
    handled: Handled<T>,
}

#[async_trait::async_trait]
impl<T> Workflow for Priced<T>
where
    T: serde::Serialize + serde::de::DeserializeOwned + Default + Send + Sync + 'static,
{
    const KIND: &'static str = "priced";
    type Input = T;
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, _: T) -> Result<(), WorkflowError> {
        context.step("reserve", |_| async { Ok(()) }).await?;
        let released = Arc::clone(&self.released);
        context.compensate("release", move |_| async move {
            released.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        (self.handled)(context.step("charge", |_| async { Ok(T::default()) }).await)?;
        context.sleep(Duration::from_secs(3600)).await?;
        (self.handled)(context.signal("decide").await)?;
        Ok(())
    }
}

/// The three ways to handle an error that is not the workflow's to handle.
fn ways<T: Default>() -> [Handled<T>; 3] {
    [
        |answer| answer,
        |answer| answer.map_err(|error| WorkflowError::Failed(error.into())),
        |answer| Ok(answer.unwrap_or_default()),
    ]
}

// L9-F52: a new version that reads a stored input, step result or signal as
// another type failed the executions under way, and undid them. They are
// parked, whatever the workflow makes of the error, and the version that
// reads them goes on where they were.
#[tokio::test]
async fn what_a_new_version_cannot_read_parks_the_execution_and_undoes_nothing() {
    for (way, handled) in ways::<Vec<u8>>().into_iter().enumerate() {
        for (version, changed) in ["its input", "`charge`", "`decide`"].into_iter().enumerate() {
            let released = Arc::new(AtomicU32::new(0));
            let clock = Arc::new(AtomicU64::new(1_000_000));
            let db = Db::memory(&format!("workflow-retyped-{way}-{version}"), 2).unwrap();
            let engine = |db| LocalEngine::new(db).unwrap().with_clock(Arc::clone(&clock));
            let old = engine(db.clone())
                .register(Priced::<u32> { released: Arc::clone(&released), handled: ways()[0] });
            let new = engine(db.clone())
                .register(Priced::<Vec<u8>> { released: Arc::clone(&released), handled });
            old.start::<Priced<u32>>("p", &7).await.unwrap();
            old.run_until_idle().await;
            assert_eq!(old.signal("p", "decide", &7_u32).await.unwrap(), Signalled::Taken);
            // What is not to be looked at is written as the new version has it.
            let writer = db.blocking_writer().unwrap();
            for (what, sql) in [
                ("its input", "UPDATE _workflows SET input = '[]'"),
                ("`charge`", "UPDATE _workflow_steps SET result = '[]' WHERE name = 'charge'"),
                ("`decide`", "UPDATE _workflow_signals SET payload = '[]'"),
            ] {
                if what != changed {
                    writer.execute(sql, []).unwrap();
                }
            }
            drop(writer);
            clock.fetch_add(3_600_000, Ordering::SeqCst);
            new.run_until_idle().await;
            let status = new.status("p").unwrap();
            assert!(
                matches!(&status, Some(Status::Parked(why)) if why.contains(changed)),
                "way {way}, {changed}: {status:?}"
            );
            assert_eq!(released.load(Ordering::SeqCst), 0, "way {way}, {changed}: undone");
            // Mended: here, by storing what this version reads.
            for sql in [
                "UPDATE _workflows SET input = '[]'",
                "UPDATE _workflow_steps SET result = '[]' WHERE name = 'charge'",
                "UPDATE _workflow_signals SET payload = '[]'",
            ] {
                db.blocking_writer().unwrap().execute(sql, []).unwrap();
            }
            assert!(new.resume("p").await.unwrap());
            new.run_until_idle().await;
            assert_eq!(new.status("p").unwrap(), Some(Status::Completed("null".into())));
        }
    }
}

/// The step before the last was another one when it was recorded.
struct Reordered(Arc<AtomicU32>, Handled<()>);

#[async_trait::async_trait]
impl Workflow for Reordered {
    const KIND: &'static str = "priced";
    type Input = u32;
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, _: u32) -> Result<(), WorkflowError> {
        context.step("reserve", |_| async { Ok(()) }).await?;
        let released = Arc::clone(&self.0);
        context.compensate("release", move |_| async move {
            released.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        (self.1)(context.step("audit", |_| async { Ok(()) }).await)?;
        // Not where the journal is any more: it must not run.
        let released = Arc::clone(&self.0);
        let sent = context.step("send", |_| async move {
            released.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        (self.1)(sent.await)
    }
}

// L9-F52, one step beside: a workflow that took a divergence for a failure
// of its own was undone, and one that went on without the step ran the next
// ones against a journal that was not theirs.
#[tokio::test]
async fn a_divergence_is_not_the_workflows_to_handle() {
    for (way, handled) in ways::<()>().into_iter().enumerate() {
        let touched = Arc::new(AtomicU32::new(0));
        let clock = Arc::new(AtomicU64::new(1_000_000));
        let db = Db::memory(&format!("workflow-swallowed-divergence-{way}"), 2).unwrap();
        let engine = |db| LocalEngine::new(db).unwrap().with_clock(Arc::clone(&clock));
        let old = engine(db.clone())
            .register(Priced::<u32> { released: Arc::clone(&touched), handled: ways()[0] });
        old.start::<Priced<u32>>("p", &7).await.unwrap();
        old.run_until_idle().await;
        clock.fetch_add(3_600_000, Ordering::SeqCst);
        let new = engine(db).register(Reordered(Arc::clone(&touched), handled));
        new.run_until_idle().await;
        let status = new.status("p").unwrap();
        assert!(
            matches!(&status, Some(Status::Parked(why)) if why.contains("`audit`")),
            "way {way}: {status:?}"
        );
        assert_eq!(touched.load(Ordering::SeqCst), 0, "way {way}: undone, or gone on with");
    }
}

/// Reserves, then pays while the journal loses the table it is written to.
struct Unwritable(Db, Arc<AtomicU32>, Handled<()>);

#[async_trait::async_trait]
impl Workflow for Unwritable {
    const KIND: &'static str = "unwritable";
    type Input = ();
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        context.step("reserve", |_| async { Ok(()) }).await?;
        let released = Arc::clone(&self.1);
        context.compensate("release", move |_| async move {
            released.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let db = self.0.clone();
        let paid = context.step("pay", |_| async move {
            let away = "ALTER TABLE _workflow_steps RENAME TO away";
            db.blocking_writer().unwrap().execute_batch(away).unwrap();
            Ok(())
        });
        let paid = (self.2)(paid.await);
        // The database is well again before the engine looks at the outcome.
        let back = "ALTER TABLE away RENAME TO _workflow_steps";
        self.0.blocking_writer().unwrap().execute_batch(back).unwrap();
        paid
    }
}

// L9-F52, one step beside: nor is a journal that could not be written.
#[tokio::test]
async fn a_journal_that_failed_for_a_moment_undoes_nothing() {
    for (way, handled) in ways::<()>().into_iter().enumerate() {
        let released = Arc::new(AtomicU32::new(0));
        let db = Db::memory(&format!("workflow-swallowed-failure-{way}"), 2).unwrap();
        let engine = LocalEngine::new(db.clone()).unwrap().register(Unwritable(
            db,
            Arc::clone(&released),
            handled,
        ));
        engine.start::<Unwritable>("p", &()).await.unwrap();
        engine.run_until_idle().await;
        assert_eq!(engine.status("p").unwrap(), Some(Status::Running), "way {way}: tried again");
        assert_eq!(released.load(Ordering::SeqCst), 0, "way {way}: undone");
    }
}

/// [`Priced`], changed between its first two steps: it asks for the version,
/// the first time while `table` cannot be read.
struct Repriced {
    db: Db,
    table: &'static str,
    asked: AtomicU32,
    versions: Arc<Mutex<Vec<Option<u32>>>>,
}

#[async_trait::async_trait]
impl Workflow for Repriced {
    const KIND: &'static str = "priced";
    type Input = u32;
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, _: u32) -> Result<(), WorkflowError> {
        let rename = |from: &str, to: &str| {
            let sql = format!("ALTER TABLE {from} RENAME TO {to}");
            self.db.blocking_writer().unwrap().execute_batch(&sql).unwrap();
        };
        context.step("reserve", |_| async { Ok(()) }).await?;
        let fails = self.asked.fetch_add(1, Ordering::SeqCst) == 0;
        if fails {
            rename(self.table, "away");
        }
        let version = context.version("fees", 1, 2).await;
        if fails {
            rename("away", self.table);
        }
        self.versions.lock().unwrap().push(version.as_ref().ok().copied());
        version.map(drop)
    }
}

// L9-F39: a version that could not be read was taken for one that is not
// there yet, and the newest was recorded for an execution of the old code.
#[tokio::test]
async fn a_version_that_cannot_be_read_is_not_guessed() {
    for table in ["_workflow_versions", "_workflow_steps"] {
        let clock = Arc::new(AtomicU64::new(1_000_000));
        let db = Db::memory(&format!("workflow-unread{table}"), 2).unwrap();
        let engine = |db| LocalEngine::new(db).unwrap().with_clock(Arc::clone(&clock));
        let old = engine(db.clone())
            .register(Priced::<u32> { released: Arc::default(), handled: ways()[0] });
        old.start::<Priced<u32>>("p", &7).await.unwrap();
        old.run_until_idle().await;
        clock.fetch_add(3_600_000, Ordering::SeqCst);
        let versions = Arc::new(Mutex::new(Vec::new()));
        let new = engine(db.clone()).register(Repriced {
            db: db.clone(),
            table,
            asked: AtomicU32::new(0),
            versions: Arc::clone(&versions),
        });
        new.run_until_idle().await;
        assert_eq!(new.status("p").unwrap(), Some(Status::Running), "{table}: tried again");
        let recorded: i64 = db
            .get()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM _workflow_versions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(recorded, 0, "{table}");
        clock.fetch_add(3_600_000, Ordering::SeqCst);
        new.run_until_idle().await;
        assert_eq!(*versions.lock().unwrap(), [None, Some(1)], "{table}: it ran the old code");
    }
}

/// Charges a card, once the journal is away, and answers whether it did.
struct Charges {
    db: Db,
    keys: Arc<Mutex<Vec<String>>>,
    handled: Handled<bool>,
}

#[async_trait::async_trait]
impl Workflow for Charges {
    const KIND: &'static str = "charges";
    type Input = ();
    type Output = bool;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<bool, WorkflowError> {
        let rename = |from: &str, to: &str| {
            let sql = format!("ALTER TABLE {from} RENAME TO {to}");
            self.db.blocking_writer().unwrap().execute_batch(&sql).unwrap();
        };
        let charged = context
            .step("charge", |key| async {
                let mut keys = self.keys.lock().unwrap();
                keys.push(key);
                if keys.len() == 1 {
                    rename("_workflow_steps", "away");
                }
                Ok(true)
            })
            .await;
        if charged.is_err() {
            rename("away", "_workflow_steps");
        }
        let charged = (self.handled)(charged)?;
        // Nothing stops this one from having an answer.
        drop(context.step("tell", |_| async { Ok(()) }).await);
        Ok(charged)
    }
}

// L9-F52: the card was charged and the record of it failed; a workflow that
// handles a declined card completed as "not charged".
#[tokio::test]
async fn work_that_ran_and_was_not_recorded_was_not_declined() {
    for (way, handled) in ways::<bool>().into_iter().enumerate() {
        let clock = Arc::new(AtomicU64::new(1_000_000));
        let db = Db::memory(&format!("workflow-unrecorded-{way}"), 2).unwrap();
        let keys = Arc::new(Mutex::new(Vec::new()));
        let engine = LocalEngine::new(db.clone())
            .unwrap()
            .with_clock(Arc::clone(&clock))
            .register(Charges { db, keys: Arc::clone(&keys), handled });
        engine.start::<Charges>("p", &()).await.unwrap();
        engine.run_until_idle().await;
        assert_eq!(engine.status("p").unwrap(), Some(Status::Running), "way {way}");
        clock.fetch_add(3_600_000, Ordering::SeqCst);
        engine.run_until_idle().await;
        let status = engine.status("p").unwrap();
        assert_eq!(status, Some(Status::Completed("true".into())), "way {way}");
        // It ran again, by the key its bank has seen.
        assert_eq!(*keys.lock().unwrap(), ["p:1", "p:1"], "way {way}");
    }
}

/// [`Priced`] with another second step, and a bug behind it.
struct Stumbles;

#[async_trait::async_trait]
impl Workflow for Stumbles {
    const KIND: &'static str = "priced";
    type Input = u32;
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, _: u32) -> Result<(), WorkflowError> {
        context.step("reserve", |_| async { Ok(()) }).await?;
        let audited = context.step("audit", |_| async { Ok(1_u32) }).await;
        assert_eq!(audited, Ok(1), "it cannot go on without");
        Ok(())
    }
}

// L9-F52: a panic after it hid the divergence, which was then tried again,
// and parked at last as a crash.
#[tokio::test]
async fn a_divergence_that_a_workflow_panics_over_is_parked_as_one() {
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-divergence-panics", 2).unwrap();
    let engine = |db| LocalEngine::new(db).unwrap().with_clock(Arc::clone(&clock));
    let old =
        engine(db.clone()).register(Priced::<u32> { released: Arc::default(), handled: ways()[0] });
    old.start::<Priced<u32>>("p", &7).await.unwrap();
    old.run_until_idle().await;
    clock.fetch_add(3_600_000, Ordering::SeqCst);
    let new = engine(db).register(Stumbles);
    new.run_until_idle().await;
    let status = new.status("p").unwrap();
    assert!(
        matches!(&status, Some(Status::Parked(why)) if why.contains("diverged") && why.contains("`audit`")),
        "{status:?}"
    );
}

/// Waits an hour, then for a decision, which it answers.
struct Waits(Arc<AtomicU32>, Handled<()>, Handled<u32>);

#[async_trait::async_trait]
impl Workflow for Waits {
    const KIND: &'static str = "waits";
    type Input = ();
    type Output = u32;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<u32, WorkflowError> {
        let undone = Arc::clone(&self.0);
        context.compensate("undo", move |_| async move {
            undone.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        (self.1)(context.sleep(Duration::from_secs(3600)).await)?;
        (self.2)(context.signal("decide").await)
    }
}

// L9-F52, one step beside: a workflow that handled "not yet" as a failure
// was undone while it waited, or completed without the answer.
#[tokio::test]
async fn a_wait_is_not_the_workflows_to_handle() {
    for (way, (slept, decided)) in ways::<()>().into_iter().zip(ways::<u32>()).enumerate() {
        let undone = Arc::new(AtomicU32::new(0));
        let clock = Arc::new(AtomicU64::new(1_000_000));
        let db = Db::memory(&format!("workflow-swallowed-wait-{way}"), 2).unwrap();
        let engine = LocalEngine::new(db).unwrap().with_clock(Arc::clone(&clock)).register(Waits(
            Arc::clone(&undone),
            slept,
            decided,
        ));
        engine.start::<Waits>("p", &()).await.unwrap();
        for wait in ["the hour", "the decision"] {
            engine.run_until_idle().await;
            let status = engine.status("p").unwrap();
            assert_eq!(status, Some(Status::Running), "way {way}: {wait}");
            clock.fetch_add(3_600_000, Ordering::SeqCst);
        }
        assert_eq!(engine.signal("p", "decide", &7_u32).await.unwrap(), Signalled::Taken);
        engine.run_until_idle().await;
        assert_eq!(engine.status("p").unwrap(), Some(Status::Completed("7".into())), "way {way}");
        assert_eq!(undone.load(Ordering::SeqCst), 0, "way {way}");
    }
}

/// Mails, which takes ninety seconds, and calls a minute after that; the
/// times before the mail, after it and at the call.
struct Reminds(Arc<AtomicU64>);

#[async_trait::async_trait]
impl Workflow for Reminds {
    const KIND: &'static str = "reminds";
    type Input = ();
    type Output = [u64; 3];

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<[u64; 3], WorkflowError> {
        let began = context.now().await?;
        let clock = Arc::clone(&self.0);
        let mail = |_| async move {
            clock.fetch_add(90_000, Ordering::SeqCst);
            Ok(())
        };
        context.step("mail", mail).await?;
        let mailed = context.now().await?;
        context.sleep(Duration::from_secs(60)).await?;
        Ok([began, mailed, context.now().await?])
    }
}

// Durable review D1: both counted from the beginning of the run, so a wait
// after a slow step was over before it began.
#[tokio::test]
async fn a_wait_counts_from_the_moment_the_execution_comes_to_it() {
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-wait-after-a-slow-step", 2).unwrap();
    let engine = LocalEngine::new(db)
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(Reminds(Arc::clone(&clock)));
    engine.start::<Reminds>("r", &()).await.unwrap();
    // The second run replays the times and the wake time of the first.
    for passes in [59_999, 1] {
        engine.run_until_idle().await;
        let status = engine.status("r").unwrap();
        assert_eq!(status, Some(Status::Running), "the minute is not over");
        clock.fetch_add(passes, Ordering::SeqCst);
    }
    engine.run_until_idle().await;
    let times = "[1000000,1090000,1150000]".to_owned();
    assert_eq!(engine.status("r").unwrap(), Some(Status::Completed(times)));
}

fn signals(db: &Db) -> i64 {
    let sql = "SELECT COUNT(*) FROM _workflow_signals";
    db.get().unwrap().query_row(sql, [], |row| row.get(0)).unwrap()
}

// Durable review D4: a signal for an id that nobody has was kept, and given
// to whichever execution took that id later.
#[tokio::test]
async fn a_signal_to_nobody_is_refused_and_reaches_no_later_execution() {
    let db = Db::memory("workflow-signal-to-nobody", 2).unwrap();
    let engine = LocalEngine::new(db.clone()).unwrap().register(Approve(Counters::default()));
    assert_eq!(
        engine.signal("a", "approve", &false).await.unwrap(),
        Signalled::Refused,
        "there is no `a`"
    );
    assert_eq!(signals(&db), 0);
    // Left by a version that kept them.
    let left = "INSERT INTO _workflow_signals VALUES ('a', 'approve', 'false')";
    db.blocking_writer().unwrap().execute(left, []).unwrap();
    engine.start::<Approve>("a", &()).await.unwrap();
    engine.run_until_idle().await;
    assert_eq!(engine.status("a").unwrap(), Some(Status::Running), "it waits for its own");
    assert_eq!(engine.signal("a", "approve", &true).await.unwrap(), Signalled::Taken);
    engine.start::<Approve>("a", &()).await.unwrap();
    assert_eq!(signals(&db), 1, "starting it again changes nothing");
    engine.run_until_idle().await;
    assert_eq!(engine.status("a").unwrap(), Some(Status::Completed("true".into())));
    assert_eq!(
        engine.signal("a", "approve", &true).await.unwrap(),
        Signalled::Refused,
        "it finished"
    );
    assert_eq!(signals(&db), 0);
}

// Durable review D4: each signal made the next try to undo due at once, and
// five of them used up its tries.
#[tokio::test]
async fn a_signal_does_not_hurry_an_undo_that_waits_for_its_next_try() {
    let tries = Arc::new(AtomicU32::new(0));
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-signal-while-undoing", 2).unwrap();
    let engine = LocalEngine::new(db.clone())
        .unwrap()
        .with_clock(clock)
        .register(HopelessSaga(Arc::clone(&tries)));
    engine.start::<HopelessSaga>("s", &()).await.unwrap();
    for _ in 0..6 {
        engine.run_until_idle().await;
        assert_eq!(
            engine.signal("s", "approve", &true).await.unwrap(),
            Signalled::Refused,
            "it takes no more signals"
        );
    }
    assert_eq!(tries.load(Ordering::SeqCst), 1, "no time has passed");
    let status = engine.status("s").unwrap();
    assert!(matches!(status, Some(Status::Compensating(_))), "{status:?}");
    assert_eq!(signals(&db), 0);
}

// The same for a run that was interrupted: it was parked after five signals.
#[tokio::test]
async fn a_signal_does_not_hurry_a_run_that_waits_for_its_next_try() {
    let runs = Arc::new(AtomicU32::new(0));
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-signal-while-retrying", 2).unwrap();
    let engine = LocalEngine::new(db.clone())
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(Crashes(Arc::clone(&runs)));
    engine.start::<Crashes>("c", &()).await.unwrap();
    for _ in 0..6 {
        engine.run_until_idle().await;
        assert_eq!(engine.signal("c", "approve", &true).await.unwrap(), Signalled::Taken);
    }
    assert_eq!(runs.load(Ordering::SeqCst), 1, "no time has passed");
    assert_eq!(engine.status("c").unwrap(), Some(Status::Running));
    assert_eq!(signals(&db), 6, "kept for when it waits for them");
    clock.fetch_add(7_200_000, Ordering::SeqCst);
    engine.run_until_idle().await;
    assert_eq!(runs.load(Ordering::SeqCst), 2, "tried again in its own time");
}

/// What JSON cannot hold: a key that is no text.
type Pairs = std::collections::HashMap<(u8, u8), u8>;

/// Charges, and answers [`Pairs`]: from its step, or only at its end.
struct Unstorable {
    in_a_step: bool,
    released: Arc<AtomicU32>,
    handled: Handled<Pairs>,
}

#[async_trait::async_trait]
impl Workflow for Unstorable {
    const KIND: &'static str = "unstorable";
    type Input = ();
    type Output = Pairs;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<Pairs, WorkflowError> {
        let released = Arc::clone(&self.released);
        context.compensate("release", move |_| async move {
            released.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let pairs = || Pairs::from([((1, 2), 3)]);
        if self.in_a_step {
            (self.handled)(context.step("charge", |_| async { Ok(pairs()) }).await)
        } else {
            Ok(pairs())
        }
    }
}

// L9-F52, one step beside: the work of such a step ran, and the workflow was
// told that it failed, which no journal said.
#[tokio::test]
async fn an_answer_that_cannot_be_stored_parks_the_execution() {
    for (way, handled) in ways::<Pairs>().into_iter().enumerate() {
        for (in_a_step, what) in [(true, "`charge`"), (false, "its output")] {
            let released = Arc::new(AtomicU32::new(0));
            let db = Db::memory(&format!("workflow-unstorable-{way}-{in_a_step}"), 2).unwrap();
            let workflow = Unstorable { in_a_step, released: Arc::clone(&released), handled };
            let engine = LocalEngine::new(db).unwrap().register(workflow);
            engine.start::<Unstorable>("p", &()).await.unwrap();
            engine.run_until_idle().await;
            let status = engine.status("p").unwrap();
            assert!(
                matches!(&status, Some(Status::Parked(why)) if why.contains(what)),
                "way {way}, {what}: {status:?}"
            );
            assert_eq!(released.load(Ordering::SeqCst), 0, "way {way}, {what}: undone");
        }
    }
}

/// Reserves (undone by releasing), and charges with no patience: the first
/// `silent` charges never answer, and the workflow stops waiting for them.
struct Impatient {
    silent: usize,
    keys: Arc<Mutex<Vec<String>>>,
    released: Arc<AtomicU32>,
    told: Arc<AtomicU32>,
    goes_on: bool,
}

#[async_trait::async_trait]
impl Workflow for Impatient {
    const KIND: &'static str = "impatient";
    type Input = ();
    type Output = bool;

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<bool, WorkflowError> {
        context.step("reserve", |_| async { Ok(()) }).await?;
        let released = Arc::clone(&self.released);
        context.compensate("release", move |_| async move {
            released.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let (keys, silent) = (Arc::clone(&self.keys), self.silent);
        let charge = context.step("charge", |key| async move {
            let is_silent = {
                let mut keys = keys.lock().unwrap();
                keys.push(key);
                keys.len() <= silent
            };
            if is_silent {
                std::future::pending::<()>().await;
            }
            Ok(())
        });
        let charged = match tokio::time::timeout(Duration::from_secs(5), charge).await {
            Ok(answer) => answer.map(|()| true)?,
            Err(_) if self.goes_on => false,
            Err(_) => return Err(WorkflowError::Failed("the bank is slow".into())),
        };
        let told = Arc::clone(&self.told);
        context
            .step("tell", |_| async move {
                told.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await?;
        Ok(charged)
    }
}

// L9-F52: a workflow that put a time limit around a step took a charge that
// may have been made for one that was not, and undid the rest or went on.
#[tokio::test(start_paused = true)]
async fn a_step_nobody_waited_for_has_not_failed() {
    for goes_on in [false, true] {
        let clock = Arc::new(AtomicU64::new(1_000_000));
        let db = Db::memory(&format!("workflow-impatient-{goes_on}"), 2).unwrap();
        steady(&db);
        let (keys, released, told) = (Arc::default(), Arc::default(), Arc::default());
        let engine = LocalEngine::new(db.clone()).unwrap().with_clock(Arc::clone(&clock)).register(
            Impatient {
                silent: 1,
                keys: Arc::clone(&keys),
                released: Arc::clone(&released),
                told: Arc::clone(&told),
                goes_on,
            },
        );
        engine.start::<Impatient>("p", &()).await.unwrap();
        engine.run_until_idle().await;
        assert_eq!(engine.status("p").unwrap(), Some(Status::Running), "goes on: {goes_on}");
        assert_eq!(released.load(Ordering::SeqCst), 0, "goes on: {goes_on}: undone");
        assert_eq!(told.load(Ordering::SeqCst), 0, "goes on: {goes_on}: another step ran");
        let steps: i64 = db
            .get()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM _workflow_steps", [], |row| row.get(0))
            .unwrap();
        assert_eq!(steps, 1, "goes on: {goes_on}: only the reservation is recorded");
        clock.fetch_add(3_600_000, Ordering::SeqCst);
        engine.run_until_idle().await;
        let status = engine.status("p").unwrap();
        assert_eq!(status, Some(Status::Completed("true".into())), "goes on: {goes_on}");
        // It ran again, by the key its bank has seen.
        assert_eq!(*keys.lock().unwrap(), ["p:2", "p:2"], "goes on: {goes_on}");
        assert_eq!(released.load(Ordering::SeqCst), 0, "goes on: {goes_on}");
    }
}

// L9-F52: a time limit that is always too short does not run the step for
// ever. Each run counts and waits longer, and then a person decides.
#[tokio::test(start_paused = true)]
async fn a_step_that_is_never_waited_for_long_enough_is_parked_and_undoes_nothing() {
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-always-impatient", 2).unwrap();
    steady(&db);
    let keys = Arc::new(Mutex::new(Vec::new()));
    let (released, told) = (Arc::new(AtomicU32::new(0)), Arc::default());
    let engine = LocalEngine::new(db).unwrap().with_clock(Arc::clone(&clock)).register(Impatient {
        silent: usize::MAX,
        keys: Arc::clone(&keys),
        released: Arc::clone(&released),
        told,
        goes_on: false,
    });
    engine.start::<Impatient>("p", &()).await.unwrap();
    // The second of each run, a second at a time.
    let mut runs = Vec::new();
    for second in 0..200 {
        engine.run_until_idle().await;
        if keys.lock().unwrap().len() > runs.len() {
            runs.push(second);
        }
        clock.fetch_add(1_000, Ordering::SeqCst);
    }
    assert_eq!(runs, [0, 2, 6, 14, 30], "2, 4, 8 and 16 seconds apart, and no sixth");
    assert!(keys.lock().unwrap().iter().all(|key| key == "p:2"), "one key");
    let status = engine.status("p").unwrap();
    assert!(
        matches!(&status, Some(Status::Parked(why)) if why.contains("5 runs")
            && why.contains("step 2, `charge`") && why.contains("whether it was done is unknown")),
        "{status:?}"
    );
    assert_eq!(released.load(Ordering::SeqCst), 0, "undone");
}

/// Reserves (undone by releasing), and charges in a transaction whose work
/// panics the first time, which the workflow takes for a declined charge.
struct Catches {
    charges: Arc<AtomicU32>,
    released: Arc<AtomicU32>,
}

#[async_trait::async_trait]
impl Workflow for Catches {
    const KIND: &'static str = "catches";
    type Input = ();
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        context.step("reserve", |_| async { Ok(()) }).await?;
        let released = Arc::clone(&self.released);
        context.compensate("release", move |_| async move {
            released.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let charges = Arc::clone(&self.charges);
        let paid = context.transactional_step("charge", move |_| {
            let earlier = charges.fetch_add(1, Ordering::SeqCst);
            assert!(earlier > 0, "a bug in the first charge");
            Ok(())
        });
        paid.await.map_err(|_| WorkflowError::Failed("declined".into()))
    }
}

// L9-F52, one step beside: nor has a transactional step whose work panicked,
// whatever the workflow makes of that. No journal says that it failed.
#[tokio::test]
async fn a_transactional_step_that_panicked_has_not_failed() {
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-caught-panic", 2).unwrap();
    let (charges, released) = (Arc::default(), Arc::default());
    let engine = LocalEngine::new(db)
        .unwrap()
        .with_clock(Arc::clone(&clock))
        .register(Catches { charges: Arc::clone(&charges), released: Arc::clone(&released) });
    engine.start::<Catches>("p", &()).await.unwrap();
    engine.run_until_idle().await;
    assert_eq!(engine.status("p").unwrap(), Some(Status::Running));
    clock.fetch_add(3_600_000, Ordering::SeqCst);
    engine.run_until_idle().await;
    assert_eq!(engine.status("p").unwrap(), Some(Status::Completed("null".into())));
    assert_eq!(charges.load(Ordering::SeqCst), 2);
    assert_eq!(released.load(Ordering::SeqCst), 0);
}

/// What a version of [`Trip`] does about a courier that refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refused {
    /// It fails, and the trip is undone.
    Fails,
    /// It ends all the same.
    Ends,
    /// It tells somebody, and ends.
    Tells,
    /// It fails before it does anything.
    FailsAtOnce,
    /// It ends all the same, but only a trip begun since that change.
    EndsNewTrips,
}

/// Reserves, charges, and finds that the courier refuses. `stuck` is the
/// undo that fails; `done` is what was undone, and who was told.
struct Trip {
    refused: Refused,
    stuck: Option<&'static str>,
    done: Arc<Mutex<Vec<&'static str>>>,
}

#[async_trait::async_trait]
impl Workflow for Trip {
    const KIND: &'static str = "trip";
    type Input = ();
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        if self.refused == Refused::FailsAtOnce {
            return Err(WorkflowError::Failed("no trips today".into()));
        }
        for (step, undo) in [("reserve", "release"), ("charge", "refund")] {
            context.step(step, |_| async { Ok(()) }).await?;
            let (stuck, done) = (self.stuck == Some(undo), Arc::clone(&self.done));
            context.compensate(undo, move |_| async move {
                if stuck {
                    return Err(format!("{undo} is out of order").into());
                }
                done.lock().unwrap().push(undo);
                Ok(())
            });
        }
        let shipped =
            context.step("ship", |_| async { Err::<(), _>("the courier refused".into()) }).await;
        match self.refused {
            Refused::Ends => return Ok(()),
            Refused::Tells => {
                let done = Arc::clone(&self.done);
                context
                    .step("tell", |_| async move {
                        done.lock().unwrap().push("tell");
                        Ok(())
                    })
                    .await?;
            }
            Refused::EndsNewTrips => {
                if context.version("refusals", 1, 2).await? == 2 {
                    return Ok(());
                }
            }
            Refused::Fails | Refused::FailsAtOnce => {}
        }
        shipped
    }
}

// L9-F39: an execution parked while it was undone became, resumed with code
// that takes the failure for an answer, a completed one, though some of its
// steps had been undone; or one that failed with the rest never undone.
#[tokio::test]
async fn an_execution_that_is_half_undone_never_completes() {
    for (stuck, undone) in [("release", vec!["refund"]), ("refund", vec![])] {
        for refused in [Refused::Ends, Refused::Tells, Refused::FailsAtOnce] {
            let case = format!("{stuck} is stuck, then {refused:?}");
            let clock = Arc::new(AtomicU64::new(1_000_000));
            let db = Db::memory(&format!("workflow-half-undone-{stuck}-{refused:?}"), 2).unwrap();
            let done = Arc::new(Mutex::new(Vec::new()));
            let version = |refused, stuck| {
                LocalEngine::new(db.clone())
                    .unwrap()
                    .with_clock(Arc::clone(&clock))
                    .register(Trip { refused, stuck, done: Arc::clone(&done) })
            };
            let old = version(Refused::Fails, Some(stuck));
            old.start::<Trip>("t", &()).await.unwrap();
            for _ in 0..10 {
                old.run_until_idle().await;
                clock.fetch_add(7_200_000, Ordering::SeqCst);
            }
            let status = old.status("t").unwrap();
            assert!(matches!(status, Some(Status::Parked(_))), "{case}: {status:?}");
            assert_eq!(*done.lock().unwrap(), undone, "{case}");

            let new = version(refused, None);
            assert!(new.resume("t").await.unwrap(), "{case}");
            new.run_until_idle().await;
            let status = new.status("t").unwrap();
            assert!(matches!(status, Some(Status::Parked(_))), "{case}: {status:?}");
            assert_eq!(*done.lock().unwrap(), undone, "{case}: neither undone nor told more");

            // The code that failed, its undo mended, undoes the rest.
            let mended = version(Refused::Fails, None);
            assert!(mended.resume("t").await.unwrap(), "{case}");
            mended.run_until_idle().await;
            let status = mended.status("t").unwrap();
            assert_eq!(status, Some(Status::Failed("the courier refused".into())), "{case}");
            assert_eq!(*done.lock().unwrap(), ["refund", "release"], "{case}: each once");
        }
    }
}

// L9-F39, one step beside: nothing is recorded behind the failure while the
// first undo is stuck, so a change was taken for older than the execution.
#[tokio::test]
async fn an_execution_that_is_undone_keeps_the_version_it_failed_with() {
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-undone-version", 2).unwrap();
    let done = Arc::new(Mutex::new(Vec::new()));
    let version = |refused, stuck| {
        LocalEngine::new(db.clone()).unwrap().with_clock(Arc::clone(&clock)).register(Trip {
            refused,
            stuck,
            done: Arc::clone(&done),
        })
    };
    let old = version(Refused::Fails, Some("refund"));
    old.start::<Trip>("t", &()).await.unwrap();
    old.run_until_idle().await;
    assert!(matches!(old.status("t").unwrap(), Some(Status::Compensating(_))));
    clock.fetch_add(7_200_000, Ordering::SeqCst);
    let new = version(Refused::EndsNewTrips, None);
    new.start::<Trip>("new", &()).await.unwrap();
    new.run_until_idle().await;
    let status = new.status("t").unwrap();
    assert_eq!(status, Some(Status::Failed("the courier refused".into())));
    assert_eq!(*done.lock().unwrap(), ["refund", "release"]);
    assert_eq!(new.status("new").unwrap(), Some(Status::Completed("null".into())));
}

/// [`Priced`] after a change that ends it behind its first step.
struct Shortened {
    released: Arc<AtomicU32>,
    fails: bool,
}

#[async_trait::async_trait]
impl Workflow for Shortened {
    const KIND: &'static str = "priced";
    type Input = u32;
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, _: u32) -> Result<(), WorkflowError> {
        context.step("reserve", |_| async { Ok(()) }).await?;
        let released = Arc::clone(&self.released);
        context.compensate("release", move |_| async move {
            released.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        if self.fails { Err(WorkflowError::Failed("sold out".into())) } else { Ok(()) }
    }
}

// L9-F52, one step beside: a version that ended before the last recorded
// step completed, or was undone, with a charge that nothing mentioned.
#[tokio::test]
async fn an_end_before_the_last_recorded_step_is_a_divergence() {
    for fails in [false, true] {
        let clock = Arc::new(AtomicU64::new(1_000_000));
        let db = Db::memory(&format!("workflow-shortened-{fails}"), 2).unwrap();
        let released = Arc::new(AtomicU32::new(0));
        let engine = || LocalEngine::new(db.clone()).unwrap().with_clock(Arc::clone(&clock));
        let old = engine()
            .register(Priced::<u32> { released: Arc::clone(&released), handled: ways()[0] });
        old.start::<Priced<u32>>("p", &7).await.unwrap();
        old.run_until_idle().await;
        clock.fetch_add(3_600_000, Ordering::SeqCst);
        let new = engine().register(Shortened { released: Arc::clone(&released), fails });
        new.run_until_idle().await;
        let status = new.status("p").unwrap();
        assert!(
            matches!(&status, Some(Status::Parked(why)) if why.contains("`charge`")),
            "fails: {fails}: {status:?}"
        );
        // Nothing was undone, so the version before goes on where it was.
        assert_eq!(old.signal("p", "decide", &7_u32).await.unwrap(), Signalled::Taken);
        assert!(old.resume("p").await.unwrap());
        old.run_until_idle().await;
        let status = old.status("p").unwrap();
        assert_eq!(status, Some(Status::Completed("null".into())), "fails: {fails}");
        assert_eq!(released.load(Ordering::SeqCst), 0, "fails: {fails}: undone");
    }
}

/// Says that it runs, and ends when the test lets it.
#[derive(Clone, Default)]
struct Halts {
    began: Arc<tokio::sync::Notify>,
    end: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl Workflow for Halts {
    const KIND: &'static str = "halts";
    type Input = ();
    type Output = ();

    async fn run(&self, _: &mut WorkflowContext, (): ()) -> Result<(), WorkflowError> {
        self.began.notify_one();
        self.end.notified().await;
        Ok(())
    }
}

// Nobody but standard error hears of an error of the engine's own statements,
// and in a database in memory each of these was one: the execution ran late,
// or once more though it was done.
#[tokio::test]
async fn an_execution_goes_on_once_a_lock_in_memory_is_gone() {
    for locked in ["looked for", "claimed", "ended"] {
        let db = Db::memory(&format!("workflow-locked-{}", locked.len()), 4).unwrap();
        let halts = Halts::default();
        let engine = LocalEngine::new(db.clone()).unwrap().register(halts.clone());
        engine.start::<Halts>("one", &()).await.unwrap();
        match locked {
            "looked for" => {
                halts.end.notify_one();
                let written = "UPDATE _workflows SET crashes = crashes";
                beside_a_write(&db, written, engine.run_until_idle()).await;
            }
            "claimed" => {
                halts.end.notify_one();
                beside_a_reader(&db, "_workflows", engine.run_until_idle()).await;
            }
            _ => {
                let runner = engine.clone();
                let runs = tokio::spawn(async move { runner.run_until_idle().await });
                halts.began.notified().await;
                halts.end.notify_one();
                beside_a_reader(&db, "_workflows", runs).await.unwrap();
            }
        }
        let status = engine.status("one").unwrap();
        assert_eq!(status, Some(Status::Completed("null".into())), "{locked}");
    }
}

/// Records a step and a version, says so, and does what its input names once
/// the test lets it. Counts what a step, or an undo, does.
#[derive(Clone, Default)]
struct Stands {
    halts: Halts,
    done: Arc<AtomicU32>,
}

impl Stands {
    async fn halt(&self) {
        self.halts.began.notify_one();
        self.halts.end.notified().await;
    }

    fn work(&self) -> impl FnOnce() + Send + 'static {
        let done = Arc::clone(&self.done);
        move || {
            done.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[async_trait::async_trait]
impl Workflow for Stands {
    const KIND: &'static str = "stands";
    type Input = String;
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, does: String) -> Result<(), WorkflowError> {
        context.step("first", |_| async { Ok(()) }).await?;
        context.version("old", 1, 1).await?;
        let work = self.work();
        if does == "undo" {
            let this = self.clone();
            context.compensate("first", move |_| async move {
                this.halt().await;
                work();
                Ok(())
            });
            return context.step("fails", |_| async { Err::<(), _>("refused".into()) }).await;
        }
        self.halt().await;
        match does.as_str() {
            "step" => {
                let work = |_| async move {
                    work();
                    Ok(())
                };
                context.step("work", work).await
            }
            "transaction" => {
                let work = move |_: &rusqlite::Transaction<'_>| {
                    work();
                    Ok(())
                };
                context.transactional_step("work", work).await
            }
            "failed transaction" => {
                let work = move |_: &rusqlite::Transaction<'_>| {
                    work();
                    Err::<(), _>("refused".into())
                };
                match context.transactional_step("work", work).await {
                    Err(WorkflowError::Failed(_)) => Ok(()),
                    other => other,
                }
            }
            "sleep" => context.sleep(Duration::from_secs(3600)).await,
            "signal" => context.signal::<bool>("go").await.map(drop),
            "version" => context.version("new", 1, 2).await.map(drop),
            _ => Ok(()),
        }
    }
}

// A lock in memory ended the run, and only standard error heard of it: the run
// counted as a crash, and what a step had done was done again.
#[tokio::test]
async fn a_run_goes_on_once_a_lock_in_memory_is_gone() {
    let steps = "UPDATE _workflow_steps SET ok = ok";
    let versions = "UPDATE _workflow_versions SET version = version";
    let cases = [
        // What it does, how often it works, and who has the table: one that
        // reads it, or the statement of one that writes to it.
        ("step", 1, Ok("_workflow_steps")),
        ("step", 1, Err(steps)),
        ("transaction", 1, Ok("_workflow_steps")),
        ("failed transaction", 1, Ok("_workflow_steps")),
        ("sleep", 0, Ok("_workflows")),
        ("signal", 0, Ok("_workflow_signals")),
        ("version", 0, Ok("_workflow_versions")),
        ("version", 0, Err(versions)),
        ("end", 0, Err(steps)),
        ("undo", 1, Ok("_workflow_steps")),
    ];
    for (case, (does, times, table)) in cases.into_iter().enumerate() {
        let db = Db::memory(&format!("workflow-stands-{case}"), 4).unwrap();
        let stands = Stands::default();
        let engine = LocalEngine::new(db.clone()).unwrap().register(stands.clone());
        engine.start::<Stands>("one", &does.to_owned()).await.unwrap();
        assert_eq!(engine.signal("one", "go", &true).await.unwrap(), Signalled::Taken);
        let runner = engine.clone();
        let runs = tokio::spawn(async move { runner.run_until_idle().await });
        stands.halts.began.notified().await;
        stands.halts.end.notify_one();
        match table {
            Ok(read) => beside_a_reader(&db, read, runs).await.unwrap(),
            Err(written) => beside_a_write(&db, written, runs).await.unwrap(),
        }
        let status = engine.status("one").unwrap().unwrap();
        let ended = match does {
            "undo" => matches!(status, Status::Failed(_)),
            "sleep" => status == Status::Running,
            _ => status == Status::Completed("null".into()),
        };
        assert!(ended, "{does}, {table:?}: {status:?}");
        assert_eq!(stands.done.load(Ordering::SeqCst), times, "{does}, {table:?}");
        let error = "SELECT last_error FROM _workflows";
        let error: Option<String> =
            db.get().unwrap().query_row(error, [], |row| row.get(0)).unwrap();
        assert_eq!(error, None, "{does}, {table:?}");
    }
}

/// Goes no further with what waits to read, and ships.
struct Leaves(Db);

#[async_trait::async_trait]
impl Workflow for Leaves {
    const KIND: &'static str = "leaves";
    type Input = bool;
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, step: bool) -> Result<(), WorkflowError> {
        if step {
            left_as_it_waits(&self.0, "_workflow_steps", context.step("pay", |_| async { Ok(()) }));
        } else {
            left_as_it_waits(&self.0, "_workflow_versions", context.version("new", 1, 2));
        }
        context.step("ship", |_| async { Ok(()) }).await
    }
}

/// Asks `work` once while `table` is being written to, and drops it.
fn left_as_it_waits(db: &Db, table: &str, work: impl Future) {
    let writer = db.blocking_writer().unwrap();
    writer.execute_batch(&format!("BEGIN; DELETE FROM {table}")).unwrap();
    let mut asked = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(std::pin::pin!(work).poll(&mut asked).is_pending(), "{table}: it did not wait");
    writer.execute_batch("COMMIT").unwrap();
}

// What was dropped there was not done, and what comes behind it would be
// recorded as if it had been.
#[tokio::test]
async fn nothing_goes_on_behind_what_was_dropped_as_it_waited_to_read() {
    for step in [true, false] {
        let db = Db::memory(&format!("workflow-leaves-{step}"), 4).unwrap();
        let engine = LocalEngine::new(db.clone()).unwrap().register(Leaves(db.clone()));
        engine.start::<Leaves>("one", &step).await.unwrap();
        engine.run_until_idle().await;
        assert_eq!(engine.status("one").unwrap(), Some(Status::Running), "a step: {step}");
        let steps = "SELECT COUNT(*) FROM _workflow_steps";
        let steps: u32 = db.get().unwrap().query_row(steps, [], |row| row.get(0)).unwrap();
        assert_eq!(steps, 0, "a step: {step}");
    }
}

/// Notes an effect in a transaction, which is over the first time before the
/// work is: how, its input says.
struct Overdone(Arc<AtomicU32>);

#[async_trait::async_trait]
impl Workflow for Overdone {
    const KIND: &'static str = "overdone";
    type Input = String;
    type Output = ();

    async fn run(&self, context: &mut WorkflowContext, over: String) -> Result<(), WorkflowError> {
        let runs = Arc::clone(&self.0);
        let work = move |transaction: &rusqlite::Transaction<'_>| {
            let first = runs.fetch_add(1, Ordering::SeqCst) == 0;
            transaction.execute("INSERT INTO effects (id) VALUES (1)", [])?;
            match over.as_str() {
                "ended" if first => transaction.execute_batch("ROLLBACK")?,
                "a full disk" if first => {
                    let pages = "PRAGMA page_count";
                    let pages: u32 = transaction.query_row(pages, [], |row| row.get(0))?;
                    transaction.execute_batch(&format!("PRAGMA max_page_count = {pages}"))?;
                    let large = "INSERT INTO effects (large) VALUES (zeroblob(1000000))";
                    let refused = transaction.execute(large, []).unwrap_err();
                    assert_eq!(refused.sqlite_error_code(), Some(rusqlite::ErrorCode::DiskFull));
                    transaction.execute_batch("PRAGMA max_page_count = 1000000")?;
                }
                "refused" => {
                    transaction.execute("INSERT OR ROLLBACK INTO effects (id) VALUES (1)", [])?;
                }
                _ => {}
            }
            Ok(())
        };
        context.transactional_step("note", work).await
    }
}

// The step was recorded alone, as done, and what it did was gone: the next run
// took it for done. One that said that it failed was run again and again.
#[tokio::test]
async fn a_step_whose_transaction_was_over_is_not_recorded_as_done() {
    for (case, over) in ["ended", "a full disk", "refused"].into_iter().enumerate() {
        let clock = Arc::new(AtomicU64::new(1_000_000));
        let db = Db::memory(&format!("workflow-overdone-{case}"), 2).unwrap();
        let effects = "CREATE TABLE effects (id INTEGER PRIMARY KEY, large BLOB)";
        db.write(move |connection| Ok(connection.execute_batch(effects)?)).await.unwrap();
        let runs = Arc::new(AtomicU32::new(0));
        let engine = LocalEngine::new(db.clone())
            .unwrap()
            .with_clock(Arc::clone(&clock))
            .register(Overdone(Arc::clone(&runs)));
        let stored = || {
            let stored = "SELECT (SELECT COUNT(*) FROM effects), COUNT(*) FROM _workflow_steps
                 WHERE ok";
            let row = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?));
            db.get().unwrap().query_row::<(u32, u32), _, _>(stored, [], row).unwrap()
        };
        engine.start::<Overdone>("one", &over.to_owned()).await.unwrap();
        engine.run_until_idle().await;
        assert_eq!(stored(), (0, 0), "{over}");
        clock.fetch_add(3_600_000, Ordering::SeqCst);
        engine.run_until_idle().await;
        let status = engine.status("one").unwrap().unwrap();
        if over == "refused" {
            assert!(matches!(status, Status::Failed(_)), "{over}: {status:?}");
            assert_eq!((stored(), runs.load(Ordering::SeqCst)), ((0, 0), 1), "{over}");
        } else {
            assert_eq!(status, Status::Completed("null".into()), "{over}");
            assert_eq!((stored(), runs.load(Ordering::SeqCst)), ((1, 1), 2), "{over}");
        }
    }
}
