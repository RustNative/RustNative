//! Durable and event-driven execution (`PLAN.md` Milestone 56). The tests
//! cover workflow timers, signals, approvals, compensation, versioning, and
//! divergence; event batches with partial failures; actors; supervision;
//! and operations across the client/server boundary.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

mod common;

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{steady, written};
use rustnative_core::{HttpRequest, HttpResponse, HttpService, ServiceError, SupervisionPolicy};
use rustnative_durable::operations::{RemoteError, RemoteState, cancel, follow};
use rustnative_durable::{
    Actor, ActorContext, BatchResult, EventEnvelope, EventHandler, EventRunner, LocalActorSystem,
    LocalEngine, Operations, Signalled, Status, Storage, StorageError, WorkerEvent, Workflow,
    WorkflowContext, WorkflowEngine, WorkflowError, supervise,
};
use rustnative_server::RequestScope;
use rustnative_server::db::Db;
use rustnative_server::local::InProcess;
use serde_json::json;

// --- Workflows -------------------------------------------------------------

static CHARGED: AtomicU32 = AtomicU32::new(0);
static REFUNDED: AtomicU32 = AtomicU32::new(0);

/// Waits a day, asks a person, charges, and fails at shipping when told to.
struct Approval;

#[async_trait::async_trait]
impl Workflow for Approval {
    const KIND: &'static str = "approval";
    type Input = bool;
    type Output = String;

    async fn run(
        &self,
        context: &mut WorkflowContext,
        fail_shipping: bool,
    ) -> Result<String, WorkflowError> {
        context.sleep(Duration::from_hours(24)).await?;
        let approved: bool = context.signal("approve").await?;
        if !approved {
            return Ok("declined".into());
        }
        context
            .step("charge", |key| async move {
                CHARGED.fetch_add(1, Ordering::SeqCst);
                Ok(key)
            })
            .await?;
        context.compensate("refund", |_| async {
            REFUNDED.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let fee = if context.version("fees", 1, 2).await? == 2 { 5 } else { 0 };
        context
            .step("ship", |_| async move {
                if fail_shipping { Err("the courier refused".into()) } else { Ok(fee) }
            })
            .await?;
        Ok(format!("shipped with fee {fee}"))
    }
}

#[tokio::test]
async fn timers_signals_and_compensation_are_durable() {
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let db = Db::memory("workflow-approval", 2).unwrap();
    let engine = LocalEngine::new(db).unwrap().with_clock(Arc::clone(&clock)).register(Approval);
    engine.start::<Approval>("a", &false).await.unwrap();
    engine.start::<Approval>("b", &true).await.unwrap();
    engine.run_until_idle().await;
    assert_eq!(engine.status("a").unwrap(), Some(Status::Running), "sleeping");

    clock.fetch_add(86_400_000, Ordering::SeqCst);
    engine.run_until_idle().await;
    assert_eq!(engine.status("a").unwrap(), Some(Status::Running), "waiting for approval");
    assert_eq!(engine.signal("a", "approve", &true).await.unwrap(), Signalled::Taken);
    assert_eq!(engine.signal("b", "approve", &true).await.unwrap(), Signalled::Taken);
    engine.run_until_idle().await;
    assert_eq!(
        engine.status("a").unwrap(),
        Some(Status::Completed("\"shipped with fee 5\"".into()))
    );
    let Some(Status::Failed(why)) = engine.status("b").unwrap() else {
        panic!("b should have failed")
    };
    assert!(why.contains("courier"), "{why}");
    assert_eq!(CHARGED.load(Ordering::SeqCst), 2);
    assert_eq!(REFUNDED.load(Ordering::SeqCst), 1, "the failed order's charge was undone");

    // Replaying a finished execution changes nothing.
    engine.run_until_idle().await;
    assert_eq!(CHARGED.load(Ordering::SeqCst), 2);
}

/// The same kind of workflow with a changed step order. A replay must
/// notice.
struct Changed;

#[async_trait::async_trait]
impl Workflow for Changed {
    const KIND: &'static str = "approval";
    type Input = bool;
    type Output = String;
    async fn run(&self, context: &mut WorkflowContext, _: bool) -> Result<String, WorkflowError> {
        context.step("audit", |_| async { Ok(()) }).await?;
        Ok("never".into())
    }
}

#[tokio::test]
async fn a_diverging_replay_is_parked_loudly() {
    let clock = Arc::new(AtomicU64::new(0));
    let db = Db::memory("workflow-divergence", 1).unwrap();
    let first =
        LocalEngine::new(db.clone()).unwrap().with_clock(Arc::clone(&clock)).register(Approval);
    first.start::<Approval>("c", &false).await.unwrap();
    first.run_until_idle().await;
    // Its timer is due, so the changed code replays it.
    clock.fetch_add(86_400_000, Ordering::SeqCst);
    let changed = LocalEngine::new(db).unwrap().with_clock(clock).register(Changed);
    changed.run_until_idle().await;
    // Parked, not failed: nothing is compensated for a deploy bug (L9-F52).
    let Some(Status::Parked(why)) = changed.status("c").unwrap() else {
        panic!("the divergence should park it: {:?}", changed.status("c").unwrap())
    };
    assert!(why.contains("diverged") && why.contains("sleep") && why.contains("audit"), "{why}");
}

// --- Events ----------------------------------------------------------------

struct Orders {
    seen: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl EventHandler for Orders {
    async fn handle(&self, batch: &[EventEnvelope], _: &RequestScope) -> BatchResult {
        let mut result = BatchResult::default();
        for event in batch {
            self.seen.lock().unwrap().push(format!("{}#{}", event.id, event.attempt));
            if event.data["poison"] == true {
                result.failed.push((event.id.clone(), "cannot parse the address".into()));
            }
        }
        result
    }
}

#[test]
fn a_function_batch_reports_its_partial_failures() {
    let handler = Arc::new(Orders { seen: Mutex::new(Vec::new()) });
    let hook = rustnative_durable::events::sqs_batch(handler.clone());
    let envelope = EventEnvelope::new("e9", "shop", "order.placed", json!({ "poison": true }));
    let reply = hook(
        json!({ "Records": [
            { "messageId": "m1", "body": "{\"poison\":false}", "eventSourceARN": "arn:queue", "attributes": { "ApproximateReceiveCount": "1" } },
            { "messageId": "m2", "body": serde_json::to_string(&envelope).unwrap(), "attributes": { "ApproximateReceiveCount": "3" } },
        ] }),
        Duration::from_secs(30),
    );
    assert_eq!(reply, json!({ "batchItemFailures": [{ "itemIdentifier": "m2" }] }));
    assert_eq!(*handler.seen.lock().unwrap(), ["m1#1", "e9#3"]);
}

// L9-F31: a producer that sent one event twice.
#[test]
fn an_event_in_two_records_is_handled_once_and_fails_both() {
    let handler = Arc::new(Orders { seen: Mutex::new(Vec::new()) });
    let hook = rustnative_durable::events::sqs_batch(handler.clone());
    let record = |message: &str, event: &str, poison: bool| {
        let data = json!({ "poison": poison });
        let envelope = EventEnvelope::new(event, "shop", "order.placed", data);
        json!({ "messageId": message, "body": serde_json::to_string(&envelope).unwrap() })
    };
    let records = [
        record("m1", "e9", true),
        record("m2", "e1", false),
        record("m3", "e9", true),
        record("m4", "e1", false),
    ];
    let reply = hook(json!({ "Records": records }), Duration::from_secs(30));
    assert_eq!(*handler.seen.lock().unwrap(), ["e9#1", "e1#1"]);
    // A message left out would be deleted from the queue, its event undone.
    let failures = json!([{ "itemIdentifier": "m1" }, { "itemIdentifier": "m3" }]);
    assert_eq!(reply, json!({ "batchItemFailures": failures }));
}

#[tokio::test]
async fn a_batch_with_partial_failures_is_settled_per_event() {
    let handler = Arc::new(Orders { seen: Mutex::new(Vec::new()) });
    let runner =
        EventRunner::new(Db::memory("events", 1).unwrap(), handler.clone(), 10, 3).unwrap();
    for (id, poison) in [("e1", false), ("e2", true), ("e3", false)] {
        let event = EventEnvelope::new(id, "shop", "order.placed", json!({ "poison": poison }));
        assert!(runner.publish(&event).await.unwrap());
    }
    let duplicate = EventEnvelope::new("e1", "shop", "order.placed", json!({}));
    assert!(!runner.publish(&duplicate).await.unwrap(), "a duplicate");
    runner.run_until_idle().await.unwrap();
    for _ in 0..2 {
        runner.expedite().await.unwrap();
        runner.run_until_idle().await.unwrap();
    }
    let seen = handler.seen.lock().unwrap().clone();
    assert_eq!(seen, ["e1#1", "e2#1", "e3#1", "e2#2", "e2#3"], "only the failed event was retried");
    let dead = runner.dead_letters().unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!((dead[0].0.id.as_str(), dead[0].1.as_str()), ("e2", "cannot parse the address"));
}

// --- Actors: a collaborative session ----------------------------------------

struct Document {
    text: String,
    editors: Vec<String>,
    reminders: u32,
}

enum Edit {
    Join(String),
    Append(String, String),
    Read,
}

#[async_trait::async_trait]
impl Actor for Document {
    type Message = Edit;
    type Reply = (String, Vec<String>, u32);

    async fn start(_: &str, storage: &Storage) -> Result<Self, StorageError> {
        Ok(Self {
            text: storage.get("text").await?.unwrap_or_default(),
            editors: storage.get("editors").await?.unwrap_or_default(),
            reminders: storage.get("reminders").await?.unwrap_or_default(),
        })
    }

    async fn handle(&mut self, edit: Edit, context: &ActorContext) -> Self::Reply {
        match edit {
            Edit::Join(who) => {
                if !self.editors.contains(&who) {
                    self.editors.push(who);
                }
                context.storage().put("editors", &self.editors).await.unwrap();
                context.set_alarm(Duration::ZERO).await.unwrap();
            }
            Edit::Append(who, words) => {
                // Serialized: a read-modify-write that cannot lose an update.
                let current = self.text.clone();
                tokio::task::yield_now().await;
                self.text = format!("{current}{who}: {words}\n");
                context.storage().put("text", &self.text).await.unwrap();
            }
            Edit::Read => {}
        }
        (self.text.clone(), self.editors.clone(), self.reminders)
    }

    async fn alarm(&mut self, context: &ActorContext) {
        self.reminders += 1;
        context.storage().put("reminders", &self.reminders).await.unwrap();
    }
}

/// Passes each wake on to `task`, and counts those from another thread.
struct Wakes {
    task: std::task::Waker,
    thread: std::thread::ThreadId,
    others: AtomicU32,
}

impl std::task::Wake for Wakes {
    fn wake(self: Arc<Self>) {
        if std::thread::current().id() != self.thread {
            self.others.fetch_add(1, Ordering::SeqCst);
        }
        self.task.wake_by_ref();
    }
}

// What `steady` relies on: one such wake, and the paused clock may run ahead
// of a write.
#[tokio::test(start_paused = true)]
async fn no_other_thread_wakes_the_task_that_holds_the_clock() {
    let db = Db::memory("held-clock", 1).unwrap();
    let (open, gate) = std::sync::mpsc::channel::<()>();
    let writing = db.clone();
    let before = tokio::spawn(async move {
        writing.write(move |_| Ok(gate.recv_timeout(Duration::from_secs(10)).is_ok())).await
    });
    tokio::task::yield_now().await;
    let counts = std::future::poll_fn(|context| {
        std::task::Poll::Ready(Arc::new(Wakes {
            task: context.waker().clone(),
            thread: std::thread::current().id(),
            others: AtomicU32::new(0),
        }))
    })
    .await;
    let waker = std::task::Waker::from(Arc::clone(&counts));
    let mut context = std::task::Context::from_waker(&waker);
    let mut waits = std::pin::pin!(written(&db));
    assert!(waits.as_mut().poll(&mut context).is_pending(), "a write is before it");
    open.send(()).unwrap();
    std::future::poll_fn(|_| waits.as_mut().poll(&mut context)).await;
    assert!(before.await.unwrap().unwrap(), "it was let through");
    // The thread that writes is through with the one before this by then.
    db.write(|_| Ok(())).await.unwrap();
    assert_eq!(counts.others.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn an_actor_backed_session_serializes_and_persists() {
    let db = Db::memory("actors", 2).unwrap();
    steady(&db);
    let system = LocalActorSystem::<Document>::new(db, Duration::from_millis(100)).unwrap();
    system.ask("doc-1", Edit::Join("ada".into())).await.unwrap();
    system.ask("doc-1", Edit::Join("grace".into())).await.unwrap();
    let writers = (0..20).map(|index| {
        let system = system.clone();
        let who = if index % 2 == 0 { "ada" } else { "grace" };
        tokio::spawn(async move {
            system.ask("doc-1", Edit::Append(who.into(), format!("line {index}"))).await
        })
    });
    for writer in writers {
        writer.await.unwrap().unwrap();
    }
    let (text, editors, _) = system.ask("doc-1", Edit::Read).await.unwrap();
    assert_eq!(text.lines().count(), 20, "no lost update");
    assert_eq!(editors, ["ada", "grace"]);

    assert_eq!(system.fire_alarms().await.unwrap(), 1);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(system.running(), 0, "evicted when idle");
    let (again, _, reminders) = system.ask("doc-1", Edit::Read).await.unwrap();
    assert_eq!(again, text, "a new instance finds its storage");
    assert_eq!(reminders, 1, "the alarm fired once");
}

// --- Supervision and operations ---------------------------------------------

/// What a panic is raised with, whose own drop panics too.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's own drop");
    }
}

#[tokio::test(start_paused = true)]
async fn a_failing_worker_is_restarted_by_its_policy() {
    let tries = Arc::new(AtomicU32::new(0));
    let policy = SupervisionPolicy::RestartWithBackoff {
        initial: Duration::from_millis(5),
        max: Duration::from_millis(20),
        attempts: 4,
    };
    let counter = Arc::clone(&tries);
    let history = supervise(policy, move || {
        let tries = Arc::clone(&counter);
        async move {
            match tries.fetch_add(1, Ordering::SeqCst) {
                0 => Err(std::io::Error::other("the disk was busy").into()),
                1 => panic!("a bug"),
                2 => std::panic::panic_any(Bomb),
                _ => Ok(()),
            }
        }
    })
    .await;
    assert_eq!(
        history,
        [
            WorkerEvent::Started(1),
            WorkerEvent::Failed("the disk was busy".into()),
            WorkerEvent::Started(2),
            WorkerEvent::Failed("a bug".into()),
            WorkerEvent::Started(3),
            WorkerEvent::Failed("a panic".into()),
            WorkerEvent::Started(4),
            WorkerEvent::Finished,
        ]
    );
    let WorkerEvent::Failed(busy) = &history[1] else { panic!("{history:?}") };
    assert!(busy.as_error().is::<std::io::Error>(), "the worker's own error: {busy:?}");
}

// Task 8.5 step 3: a worker that never stays up is given up on.
#[tokio::test(start_paused = true)]
async fn a_worker_that_always_fails_is_given_up_when_its_restarts_are_used_up() {
    let restarts = |attempts| SupervisionPolicy::RestartWithBackoff {
        initial: Duration::from_millis(5),
        max: Duration::from_millis(20),
        attempts,
    };
    let never = SupervisionPolicy::Isolate;
    for (policy, runs) in [(never, 1), (restarts(0), 1), (restarts(1), 2), (restarts(4), 5)] {
        let tries = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&tries);
        let worker = supervise(policy, move || {
            let run = counter.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if run > 100 {
                    // One restarted without a pause leaves no time for the
                    // limit below.
                    std::future::pending::<()>().await;
                }
                assert!(run.is_multiple_of(2), "a bug in run {run}");
                Err(format!("run {run} failed").into())
            }
        });
        // One restarted for ever would still be at it.
        let history = tokio::time::timeout(Duration::from_secs(60), worker).await;
        let history = history.unwrap_or_else(|_| panic!("{policy:?}: restarted for ever"));
        let mut expected = Vec::new();
        for run in 1..=runs {
            let why = match run % 2 {
                0 => format!("run {run} failed"),
                _ => format!("a bug in run {run}"),
            };
            expected.extend([WorkerEvent::Started(run), WorkerEvent::Failed(why.into())]);
        }
        expected.push(WorkerEvent::GaveUp);
        assert_eq!(history, expected, "{policy:?}");
        assert_eq!(tries.load(Ordering::SeqCst), runs, "{policy:?}");
    }
}

/// An application whose requests are signed in as their `x-user` header
/// (a stand-in for sessions), with the operations mounted.
fn operations_app(operations: &Operations) -> InProcess {
    let app = rustnative_server::ServerApp::new().before(Arc::new(
        |request: &mut rustnative_server::RequestContext| {
            if let Some(user) = request.header("x-user").map(str::to_owned) {
                request.insert(rustnative_server::auth::Principal(user));
            }
            Ok(())
        },
    ));
    let app =
        operations.mount(app, |router| router.csrf_exempt().signed_in::<String>(), String::clone);
    InProcess(app.into_service())
}

#[tokio::test(start_paused = true)]
async fn a_client_follows_and_cancels_a_server_operation() {
    let operations = Operations::new();
    let http = operations_app(&operations);
    let base = "https://app.example.com";
    let ada = [("x-user", "ada")];
    let finishing = operations.start("ada", "Export", |reporter| async move {
        for percent in [25, 50, 75] {
            reporter.report(percent);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(json!("export.zip"))
    });
    let mut seen = Vec::new();
    let last = follow(&http, base, &finishing, &ada, Duration::from_millis(5), |state| {
        seen.push(state.clone());
    })
    .await
    .unwrap();
    assert_eq!(last, RemoteState::Succeeded { result: json!("export.zip") });
    assert!(
        seen.iter().any(|state| matches!(state, RemoteState::Running { progress: Some(_), .. })),
        "progress crossed over"
    );

    let endless = operations.start("ada", "Reindex", |reporter| async move {
        loop {
            reporter.report("working");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    cancel(&http, base, &endless, &ada).await.unwrap();
    let last = follow(&http, base, &endless, &ada, Duration::from_millis(5), |_| {}).await.unwrap();
    assert_eq!(last, RemoteState::Cancelled);
}

// L8-F7 (sibling): it took the progress reported before it away.
#[tokio::test(start_paused = true)]
async fn progress_that_cannot_be_written_leaves_the_one_before_it() {
    let operations = Operations::new();
    let id = operations.start("ada", "Export", |reporter| async move {
        reporter.report(25);
        reporter.report(std::collections::HashMap::from([((1, 2), 50)]));
        std::future::pending().await
    });
    tokio::time::sleep(Duration::from_millis(1)).await;
    let running = RemoteState::Running { goal: "Export".into(), progress: Some(json!(25)) };
    assert_eq!(operations.state("ada", &id), Some(running));
}

/// What `error` and every cause behind it say.
fn chain(error: &dyn std::error::Error) -> String {
    let causes = std::iter::successors(error.source(), |cause| cause.source());
    causes.fold(format!("{error} {error:?}"), |text, cause| format!("{text}\n{cause} {cause:?}"))
}

/// A host whose network is down.
struct Down;

#[async_trait::async_trait]
impl HttpService for Down {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let down = std::io::Error::from(std::io::ErrorKind::NetworkDown);
        Err(ServiceError::new("no network").with_source(down))
    }
}

// ERR-1
#[tokio::test]
async fn an_unreachable_server_keeps_the_hosts_own_error() {
    let error = cancel(&Down, "https://app.example.com", "id", &[]).await.unwrap_err();
    assert!(matches!(error, RemoteError::Unreachable(_)), "{error:?}");
    assert_eq!(error.to_string(), "no network");
    let host = std::error::Error::source(&error).and_then(std::error::Error::source);
    let kind = host.and_then(|cause| cause.downcast_ref()).map(std::io::Error::kind);
    assert_eq!(kind, Some(std::io::ErrorKind::NetworkDown));
}

/// A server that answers every request with a value of the wrong type.
struct Odd;

#[async_trait::async_trait]
impl HttpService for Odd {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
        Ok(HttpResponse::new(200, vec![], br#""typed""#.to_vec()))
    }
}

// U46, after U36 N2: the error quoted the answer.
#[tokio::test]
async fn an_operation_answer_that_does_not_decode_is_not_quoted() {
    let read = follow(&Odd, "https://app.example.com", "id", &[], Duration::ZERO, |_| {}).await;
    let error = read.unwrap_err();
    assert!(matches!(error, RemoteError::NotAState(_)), "{error:?}");
    let said = chain(&error);
    assert!(said.contains("Data error at line 1") && !said.contains("typed"), "{said}");
}

// L9-F29, Task 0.18: an operation's id is unguessable, and only its owner
// can read or cancel it.
#[tokio::test(start_paused = true)]
async fn another_user_can_neither_read_nor_cancel_an_operation() {
    let operations = Operations::new();
    let http = operations_app(&operations);
    let base = "https://app.example.com";
    let first = operations.start("ada", "Export", |_| async { Ok(json!("ada.zip")) });
    let second = operations.start("ada", "Export", |_| async { Ok(json!("ada.zip")) });
    assert_ne!(first, second);
    assert!(first.len() >= 20 && first.parse::<u64>().is_err(), "not a count: {first}");
    let endless = operations.start("ada", "Reindex", |_| std::future::pending());
    let eve = [("x-user", "eve")];
    let read = follow(&http, base, &first, &eve, Duration::from_millis(5), |_| {}).await;
    let refused = |status, id: &str| RemoteError::Status { status, id: id.to_owned() };
    assert_eq!(read, Err(refused(404, &first)));
    assert_eq!(cancel(&http, base, &endless, &eve).await, Err(refused(404, &endless)));
    assert_eq!(cancel(&http, base, &endless, &[]).await, Err(refused(401, &endless)));
    assert!(matches!(operations.state("ada", &endless), Some(RemoteState::Running { .. })));
    assert_eq!(operations.state("eve", &endless), None);
}

// E.4 (U24)
#[tokio::test(start_paused = true)]
async fn a_finished_operation_is_kept_for_as_long_as_the_clock_says() {
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let operations = Operations::new().with_clock(Arc::clone(&clock)).keep(Duration::from_secs(60));
    let done = operations.start("ada", "Export", |_| async { Ok(json!(1)) });
    tokio::time::sleep(Duration::from_millis(1)).await;
    let start = || operations.start("ada", "Export", |_| async { Ok(json!(2)) });
    clock.fetch_add(59_999, Ordering::SeqCst);
    start();
    assert!(operations.state("ada", &done).is_some(), "within the minute");
    clock.fetch_add(1, Ordering::SeqCst);
    start();
    assert_eq!(operations.state("ada", &done), None);
}

// Durable review D6: it was forgotten only when another one started.
#[tokio::test(start_paused = true)]
async fn a_finished_operation_is_forgotten_though_no_other_starts() {
    for cancels in [false, true] {
        let clock = Arc::new(AtomicU64::new(1_000_000));
        let operations =
            Operations::new().with_clock(Arc::clone(&clock)).keep(Duration::from_secs(60));
        let done = operations.start("ada", "Export", |_| async { Ok(json!(1)) });
        let look = || {
            if cancels { operations.cancel("ada", &done) } else { operations.state("ada", &done) }
        };
        tokio::time::sleep(Duration::from_millis(1)).await;
        clock.fetch_add(59_999, Ordering::SeqCst);
        let result = Some(RemoteState::Succeeded { result: json!(1) });
        assert_eq!(look(), result, "within the minute");
        clock.fetch_add(1, Ordering::SeqCst);
        assert_eq!(look(), None, "cancels: {cancels}");
    }
}

// A panicking operation finishes as failed, so its follower returns.
#[tokio::test(start_paused = true)]
async fn a_panicking_operation_fails() {
    let operations = Operations::new();
    let id = operations.start("ada", "Export", |_| async { panic!("a bug") });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        operations.state("ada", &id),
        Some(RemoteState::Failed { error: "the operation panicked".into() })
    );
}
