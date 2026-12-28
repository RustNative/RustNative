//! The collector's exporter (`L9-F32`, `L9-F55`; the U48 review's H1, H2,
//! M1 to M3, M10 and M11): one sender, bounded queues, waits only after a
//! failure, and a flush that says what became of every record. Time is a
//! `ManualExecutor`'s, so nothing here races a clock.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Waker};
use std::time::Duration;

use rustnative_core::scheduler::{BoxedTask, SleepFuture};
use rustnative_core::{
    Executor, ExecutorHandle, HttpRequest, HttpResponse, HttpService, ManualExecutor, ServiceError,
};
use rustnative_observe::memory::MemoryExporter;
use rustnative_observe::{Exporter as _, Flushed, Level, OtlpExporter, Telemetry, Tracer};
use tokio::sync::oneshot;

/// What a collector says to its request `number` (from 0), at `path`.
type Answer = dyn Fn(&str, usize) -> HttpResponse + Send + Sync;

/// A collector in memory. It keeps what it is sent, and when.
struct Collector {
    clock: ManualExecutor,
    sent: Mutex<Vec<(Duration, String, String)>>,
    answer: Box<Answer>,
}

fn status(status: u16) -> HttpResponse {
    HttpResponse::new(status, Vec::new(), Vec::new())
}

impl Collector {
    /// Answers with `answers` in turn, and `200` once there are no more.
    fn answering(clock: &ManualExecutor, answers: &'static [u16]) -> Arc<Self> {
        Self::with(clock, move |_, number| status(answers.get(number).copied().unwrap_or(200)))
    }

    fn with(
        clock: &ManualExecutor,
        answer: impl Fn(&str, usize) -> HttpResponse + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self { clock: clock.clone(), sent: Mutex::default(), answer: Box::new(answer) })
    }

    fn times(&self) -> Vec<Duration> {
        self.sent.lock().unwrap().iter().map(|(at, _, _)| *at).collect()
    }

    /// The bodies sent to `path`.
    fn bodies(&self, path: &str) -> Vec<String> {
        let sent = self.sent.lock().unwrap();
        sent.iter().filter(|(_, to, _)| to == path).map(|(_, _, body)| body.clone()).collect()
    }

    /// The losses it was told of, for each request to `/v1/logs`.
    fn told(&self) -> Vec<Vec<String>> {
        let count = |rest: &str| {
            let (_, rest) = rest.split_once("intValue\":\"").unwrap();
            rest.split_once('"').unwrap().0.to_owned()
        };
        let counts = |body: &String| {
            body.split("rustnative.telemetry.lost").skip(1).map(count).collect::<Vec<_>>()
        };
        self.bodies("/v1/logs").iter().map(counts).collect()
    }
}

#[async_trait::async_trait]
impl HttpService for Collector {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let path = request.url().trim_start_matches("https://collector:4318").to_owned();
        let body = String::from_utf8(request.body_bytes().to_vec()).unwrap();
        let number = {
            let mut sent = self.sent.lock().unwrap();
            sent.push((self.clock.now(), path.clone(), body));
            sent.len() - 1
        };
        Ok((self.answer)(&path, number))
    }
}

fn otlp(
    http: Arc<dyn HttpService>,
    telemetry: &Telemetry,
    executor: &ManualExecutor,
    size: usize,
) -> (OtlpExporter, Tracer) {
    let executor = Arc::new(executor.clone());
    let otlp = OtlpExporter::new(http, "https://collector:4318", telemetry, executor, size);
    let otlp = otlp.seeded(7);
    let tracer = Tracer::new("app", telemetry, vec![Box::new(otlp.clone())]);
    (otlp, tracer)
}

fn spans(tracer: &Tracer, count: usize) {
    for _ in 0..count {
        drop(tracer.span("work", None));
    }
}

/// Starts a flush with a minute to it. It holds no result until it is over.
///
/// The flush begins here, before the sender's next turn: once the sender has
/// run, the full batches are gone and there is nothing to say of them.
fn flush(otlp: &OtlpExporter, executor: &ManualExecutor) -> Arc<Mutex<Option<Flushed>>> {
    let result = Arc::new(Mutex::new(None));
    let (otlp, slot) = (otlp.clone(), Arc::clone(&result));
    let mut flushing = Box::pin(async move {
        let flushed = otlp.flush(Duration::from_secs(60)).await;
        *slot.lock().unwrap() = Some(flushed);
    });
    if flushing.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending() {
        executor.spawn(flushing);
    }
    executor.run_until_stalled();
    result
}

fn accepted(accepted: usize) -> Flushed {
    Flushed { accepted, ..Flushed::default() }
}

/// Answers its first request with what the test sends it, and later ones
/// as `after` does.
struct Gated {
    first: Mutex<Option<oneshot::Receiver<u16>>>,
    after: Arc<Collector>,
}

impl Gated {
    fn new(clock: &ManualExecutor) -> (oneshot::Sender<u16>, Arc<Collector>, Arc<Self>) {
        let (answer, first) = oneshot::channel();
        let after = Collector::answering(clock, &[]);
        let gated = Self { first: Mutex::new(Some(first)), after: Arc::clone(&after) };
        (answer, after, Arc::new(gated))
    }
}

#[async_trait::async_trait]
impl HttpService for Gated {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let first = self.first.lock().unwrap().take();
        match first {
            Some(answer) => Ok(status(answer.await.unwrap())),
            None => self.after.execute(request).await,
        }
    }
}

// L9-F32
#[test]
fn a_collector_that_is_away_costs_a_bounded_queue() {
    let executor = ManualExecutor::new();
    let away = Collector::with(&executor, |_, _| status(503));
    let (otlp, tracer) = otlp(away, &Telemetry::granted(), &executor, 10);
    spans(&tracer, 1000);
    assert_eq!(otlp.lost(), 960, "four batches of ten are held");
    executor.advance(Duration::from_secs(5));
    assert_eq!(otlp.lost(), 960, "a failed send loses nothing");
}

// U48 review M10
#[test]
fn a_queue_and_a_request_are_bounded_in_bytes_too() {
    // 1024 bytes of either; JSON writes the second in 6 KB (R14).
    for (text, room) in [("x", 2_000..4_000), ("\u{1}", 600..700)] {
        let executor = ManualExecutor::new();
        let collector = Collector::answering(&executor, &[]);
        let (otlp, tracer) = otlp(collector.clone(), &Telemetry::granted(), &executor, 100_000);
        let tracer = tracer.allowing(&["payload"]);
        for _ in 0..10_000 {
            drop(tracer.span("work", None).attribute("payload", text.repeat(5000)));
        }
        let kept = 10_000 - otlp.lost();
        assert!(room.contains(&kept), "4 MiB hold {kept} of {text:?}, not {room:?}");
        assert!(flush(&otlp, &executor).lock().unwrap().as_ref().unwrap().is_complete());
        let bodies = collector.bodies("/v1/traces");
        assert!(bodies.len() >= 4 && bodies.iter().all(|body| body.len() < 3 << 19));
    }
}

// L9-F32
#[test]
fn batches_are_sent_without_a_caller() {
    let executor = ManualExecutor::new();
    let collector = Collector::answering(&executor, &[]);
    let (otlp, tracer) = otlp(collector.clone(), &Telemetry::granted(), &executor, 2);
    spans(&tracer, 1);
    executor.run_until_stalled();
    assert!(collector.times().is_empty(), "it waits for others");
    spans(&tracer, 1);
    executor.run_until_stalled();
    assert_eq!(collector.times().len(), 1, "a full batch goes at once");
    spans(&tracer, 1);
    executor.run_until_stalled();
    executor.advance(Duration::from_secs(5));
    assert_eq!(collector.times().len(), 2, "a part of one goes soon after");
    assert_eq!(otlp.lost(), 0);
}

/// Records spans while it is being sent others, as a busy server does.
struct Busy {
    collector: Arc<Collector>,
    tracer: OnceLock<Tracer>,
}

#[async_trait::async_trait]
impl HttpService for Busy {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        if self.collector.times().len() < 8 {
            spans(self.tracer.get().unwrap(), 12);
        }
        self.collector.execute(request).await
    }
}

// U48 review H1: more than a batch arrives during each request.
#[test]
fn a_collector_that_answers_is_sent_the_next_batch_at_once() {
    let executor = ManualExecutor::new();
    let collector = Collector::answering(&executor, &[]);
    let busy = Arc::new(Busy { collector: collector.clone(), tracer: OnceLock::new() });
    let (otlp, tracer) = otlp(busy.clone(), &Telemetry::granted(), &executor, 10);
    assert!(busy.tracer.set(tracer.clone()).is_ok());
    spans(&tracer, 10);
    executor.run_until_stalled();
    let sent = collector.bodies("/v1/traces").concat().matches("traceId").count();
    assert_eq!((sent, otlp.lost()), (100, 0), "of 106, all but a part of a batch, in no time");
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(6)));
}

// U48 review H1: nor does a batch it refuses hold up the ones behind it.
#[test]
fn a_refused_batch_is_counted_and_the_next_goes_on() {
    let executor = ManualExecutor::new();
    let collector = Collector::answering(&executor, &[400]);
    let (otlp, tracer) = otlp(collector.clone(), &Telemetry::granted(), &executor, 10);
    spans(&tracer, 30);
    let flushed = flush(&otlp, &executor).lock().unwrap().clone().unwrap();
    assert_eq!((flushed.accepted, flushed.refused, flushed.held), (20, 10, 0));
    assert!(flushed.failure.unwrap().contains("400") && otlp.lost() == 10);
    assert_eq!(collector.bodies("/v1/traces").len(), 3, "not sent again");
    assert_eq!(collector.told(), [["10"]]);
}

// U48 review H2
#[test]
fn a_flush_waits_for_the_batch_on_its_way() {
    for (answer, again) in [(200, 0), (503, 1)] {
        let executor = ManualExecutor::new();
        let (first, after, gated) = Gated::new(&executor);
        let (otlp, tracer) = otlp(gated, &Telemetry::granted(), &executor, 10);
        spans(&tracer, 10);
        executor.run_until_stalled();
        let flushed = flush(&otlp, &executor);
        assert_eq!(*flushed.lock().unwrap(), None, "a request is on its way");
        first.send(answer).unwrap();
        executor.run_until_stalled();
        assert_eq!(*flushed.lock().unwrap(), Some(accepted(10)), "{answer}");
        assert_eq!(after.times().len(), again, "{answer}: what failed is sent again at once");
    }
}

// U48 review H2: with no answer it ends in time, and says what is left.
#[test]
fn a_flush_that_runs_out_of_time_keeps_what_it_could_not_send() {
    let executor = ManualExecutor::new();
    let away = Collector::with(&executor, |_, number| status(if number < 9 { 503 } else { 200 }));
    let (otlp, tracer) = otlp(away.clone(), &Telemetry::granted(), &executor, 10);
    spans(&tracer, 3);
    let flushed = flush(&otlp, &executor);
    for _ in 0..59 {
        executor.advance(Duration::from_secs(1));
    }
    assert_eq!(*flushed.lock().unwrap(), None);
    executor.advance(Duration::from_secs(1));
    let flushed = flushed.lock().unwrap().clone().unwrap();
    assert_eq!((flushed.held, flushed.accepted, otlp.lost()), (3, 0, 0));
    assert!(flushed.failure.unwrap().contains("503"));
    // M1: they are sent later, though nothing else is recorded.
    for _ in 0..3600 {
        executor.advance(Duration::from_secs(1));
    }
    assert_eq!(away.times().len(), 10, "the tenth was taken, and there is no eleventh");
}

// U48 review M11
#[test]
fn a_flush_dropped_halfway_loses_nothing() {
    let executor = ManualExecutor::new();
    let (first, _, gated) = Gated::new(&executor);
    let (otlp, tracer) = otlp(gated, &Telemetry::granted(), &executor, 10);
    spans(&tracer, 3);
    let handle = {
        let otlp = otlp.clone();
        executor.spawn(Box::pin(async move { drop(otlp.flush(Duration::from_secs(60)).await) }))
    };
    executor.run_until_stalled();
    handle.abort();
    executor.run_until_stalled();
    first.send(503).unwrap();
    executor.run_until_stalled();
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(3)));
}

/// The waits between requests to a collector that never takes one.
fn waits(seed: u64) -> Vec<Duration> {
    let executor = ManualExecutor::new();
    let away = Collector::with(&executor, |_, _| status(503));
    let (otlp, tracer) = otlp(away.clone(), &Telemetry::granted(), &executor, 1);
    let otlp = otlp.seeded(seed);
    spans(&tracer, 1);
    for _ in 0..20 * 3600 {
        executor.advance(Duration::from_millis(100));
    }
    // The queue has one record, and is empty once that is given up (R10).
    assert_eq!(otlp.lost(), 1, "given up within two hours");
    let sent = away.sent.lock().unwrap();
    let times: Vec<_> =
        sent.iter().filter(|(_, path, _)| path == "/v1/traces").map(|(at, _, _)| *at).collect();
    times.windows(2).map(|pair| pair[1].saturating_sub(pair[0])).collect()
}

// U48 review M2
#[test]
fn a_collector_that_is_away_is_asked_less_and_less() {
    let first = waits(1);
    for (failures, wait) in first.iter().enumerate() {
        let whole = Duration::from_secs((5 << failures.min(10)).min(300));
        // The clock moves in steps of 100 ms.
        let most = whole + Duration::from_millis(100);
        assert!((whole / 2..=most).contains(wait), "wait {failures} was {wait:?}");
    }
    let over: Duration = first.iter().sum();
    assert!(first.len() >= 15, "sixteen tries at least: {}", first.len());
    assert!((1800..=3020).contains(&over.as_secs()), "given up after {over:?}");
    assert_eq!(first, waits(1), "the seed is all there is to it");
    assert_ne!(first, waits(2), "two clients do not come back together");
}

// U48 review M2
#[test]
fn retry_after_is_kept_to_up_to_a_limit() {
    for (asked, wait) in [("120", 120), ("86400", 300)] {
        let executor = ManualExecutor::new();
        let busy = Collector::with(&executor, move |_, number| {
            let headers = vec![("Retry-After".to_owned(), asked.to_owned())];
            if number == 0 { HttpResponse::new(429, headers, Vec::new()) } else { status(200) }
        });
        let (otlp, tracer) = otlp(busy.clone(), &Telemetry::granted(), &executor, 1);
        spans(&tracer, 1);
        executor.run_until_stalled();
        // Not even a flush asks sooner.
        let flushed = flush(&otlp, &executor);
        executor.advance(Duration::from_secs(wait - 1));
        assert_eq!(busy.times().len(), 1, "asked before {asked} s were over");
        assert_eq!(flushed.lock().unwrap().as_ref().unwrap().held, 1);
        executor.advance(Duration::from_secs(1));
        assert_eq!(busy.times().len(), 2, "{asked}");
    }
}

// U48 review M2: the header's other form, by the collector's own clock.
#[test]
fn retry_after_may_be_a_date() {
    let executor = ManualExecutor::new();
    let busy = Collector::with(&executor, |_, number| {
        let headers = [
            ("Date", "Tue, 29 Feb 2000 23:59:30 GMT"),
            ("Retry-After", "Wed, 01 Mar 2000 00:01:30 GMT"),
        ];
        let headers = headers.map(|(name, value)| (name.to_owned(), value.to_owned())).to_vec();
        if number == 0 { HttpResponse::new(503, headers, Vec::new()) } else { status(200) }
    });
    let (_otlp, tracer) = otlp(busy.clone(), &Telemetry::granted(), &executor, 1);
    spans(&tracer, 1);
    executor.run_until_stalled();
    executor.advance(Duration::from_secs(119));
    assert_eq!(busy.times().len(), 1, "asked before two minutes were over");
    executor.advance(Duration::from_secs(1));
    assert_eq!(busy.times().len(), 2);
}

/// Takes no more than three spans in a request, and never one named "huge".
struct Small(Arc<Collector>);

#[async_trait::async_trait]
impl HttpService for Small {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let body = String::from_utf8(request.body_bytes().to_vec()).unwrap();
        self.0.execute(request).await?;
        let large = body.matches("traceId").count() > 3 || body.contains("huge");
        Ok(status(if large { 413 } else { 200 }))
    }
}

// U48 re-review R14: one record too large took the whole batch with it.
#[test]
fn a_batch_that_is_too_large_goes_again_in_halves() {
    let executor = ManualExecutor::new();
    let collector = Collector::answering(&executor, &[]);
    let http = Arc::new(Small(collector.clone()));
    let (otlp, tracer) = otlp(http, &Telemetry::granted(), &executor, 16);
    for at in 0..16 {
        drop(tracer.span(if at == 5 { "huge" } else { "work" }, None));
    }
    let flushed = flush(&otlp, &executor).lock().unwrap().clone().expect("in no time");
    assert_eq!((flushed.accepted, flushed.refused, flushed.held), (15, 1, 0));
    assert_eq!(otlp.lost(), 1);
    let requests = collector.bodies("/v1/traces").len();
    assert!(requests <= 16, "halved, not cut into single ones at once: {requests}");
}

// U48 review L10
#[test]
fn a_record_made_under_a_consent_withdrawn_since_is_not_held_under_the_next() {
    let executor = ManualExecutor::new();
    let collector = Collector::answering(&executor, &[]);
    let telemetry = Telemetry::granted();
    let (otlp, _tracer) = otlp(collector, &telemetry, &executor, 10);
    let kept = MemoryExporter::default();
    spans(&Tracer::new("app", &telemetry, vec![Box::new(kept.clone())]), 1);
    let earlier = telemetry.given().unwrap();
    telemetry.set_consent(false);
    telemetry.set_consent(true);
    // As from a tracer that looked just before the withdrawal.
    otlp.span("app", &earlier, &kept.spans()[0]);
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(0)));
    otlp.span("app", &telemetry.given().unwrap(), &kept.spans()[0]);
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(1)));
}

// U51 O3: the two choices have the same number, and the exporter goes by its
// own: withdrawing the tracer's would not have stopped what is held.
#[test]
fn a_record_made_under_another_choice_than_the_exporters_is_not_sent() {
    let executor = ManualExecutor::new();
    let collector = Collector::answering(&executor, &[]);
    let (otlp, _tracer) = otlp(collector.clone(), &Telemetry::granted(), &executor, 10);
    spans(&Tracer::new("app", &Telemetry::granted(), vec![Box::new(otlp.clone())]), 2);
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(0)));
    assert_eq!(collector.bodies("/v1/traces").len(), 0);
    assert_eq!(otlp.lost(), 2, "and it says so");
}

/// An executor that notes when it is dropped.
struct Watched(ManualExecutor, Arc<AtomicBool>);

impl Drop for Watched {
    fn drop(&mut self) {
        self.1.store(true, Ordering::SeqCst);
    }
}

impl Executor for Watched {
    fn spawn(&self, future: BoxedTask) -> Box<dyn ExecutorHandle> {
        self.0.spawn(future)
    }
    fn sleep(&self, duration: Duration) -> SleepFuture {
        self.0.sleep(duration)
    }
    fn now(&self) -> Duration {
        self.0.now()
    }
    fn driven_by_host(&self) -> bool {
        false
    }
    fn bind_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.0.bind_wake(wake);
    }
}

// U48 review M2, M3: the runtime is dropped where the last handle is, not by
// its own task, and the task ends.
#[test]
fn the_last_handle_ends_the_sender_and_lets_go_of_the_executor() {
    let executor = ManualExecutor::new();
    let (_first, after, gated) = Gated::new(&executor);
    let gone = Arc::new(AtomicBool::new(false));
    let watched = Arc::new(Watched(executor.clone(), Arc::clone(&gone)));
    let telemetry = Telemetry::granted();
    let otlp = OtlpExporter::new(gated, "https://collector:4318", &telemetry, watched, 1);
    let tracer = Tracer::new("app", &telemetry, vec![Box::new(otlp.clone())]);
    spans(&tracer, 2);
    executor.run_until_stalled();
    drop(otlp);
    assert!(!gone.load(Ordering::SeqCst), "the tracer has a handle");
    drop(tracer);
    assert!(gone.load(Ordering::SeqCst), "though a request is on its way");
    executor.advance(Duration::from_secs(600));
    assert_eq!((executor.pending_task_count(), after.times().len()), (0, 0));
}

// U48 re-review R1: seven failures make for a long wait, but the collector
// asked for a second of it only.
#[test]
fn a_flush_waits_no_longer_than_the_collector_asked() {
    let executor = ManualExecutor::new();
    let busy = Collector::with(&executor, |_, number| match number {
        0..6 => status(503),
        6 => HttpResponse::new(503, vec![("retry-after".into(), "1".into())], Vec::new()),
        _ => status(200),
    });
    let (otlp, tracer) = otlp(busy.clone(), &Telemetry::granted(), &executor, 1);
    spans(&tracer, 1);
    while busy.times().len() < 7 {
        executor.advance(Duration::from_millis(100));
    }
    let flushed = flush(&otlp, &executor);
    executor.advance(Duration::from_millis(800));
    assert_eq!(busy.times().len(), 7, "the second is not over");
    executor.advance(Duration::from_millis(200));
    assert_eq!(*flushed.lock().unwrap(), Some(accepted(1)), "the second is over");
}

/// An executor that ends its first task when told to, as one does whose
/// runtime is shut down.
struct Ending(ManualExecutor, Mutex<Option<oneshot::Receiver<()>>>);

impl Executor for Ending {
    fn spawn(&self, future: BoxedTask) -> Box<dyn ExecutorHandle> {
        let Some(end) = self.1.lock().unwrap().take() else { return self.0.spawn(future) };
        self.0.spawn(Box::pin(async move {
            tokio::select! {
                () = future => {}
                _ = end => {}
            }
        }))
    }
    fn sleep(&self, duration: Duration) -> SleepFuture {
        self.0.sleep(duration)
    }
    fn now(&self) -> Duration {
        self.0.now()
    }
    fn driven_by_host(&self) -> bool {
        false
    }
    fn bind_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.0.bind_wake(wake);
    }
}

// U48 re-review R3
#[test]
fn a_flush_says_that_the_sender_is_gone() {
    let executor = ManualExecutor::new();
    let away = Collector::with(&executor, |_, _| status(503));
    let (end, ended) = oneshot::channel();
    let ending = Arc::new(Ending(executor.clone(), Mutex::new(Some(ended))));
    let telemetry = Telemetry::granted();
    let otlp = OtlpExporter::new(away, "https://collector:4318", &telemetry, ending, 10);
    let tracer = Tracer::new("app", &telemetry, vec![Box::new(otlp.clone())]);
    spans(&tracer, 2);
    let waiting = flush(&otlp, &executor);
    assert_eq!(*waiting.lock().unwrap(), None);
    end.send(()).unwrap();
    executor.run_until_stalled();
    spans(&tracer, 3);
    let later = flush(&otlp, &executor);
    for (flushed, lost) in [(waiting, 2), (later, 5)] {
        let flushed = flushed.lock().unwrap().clone().expect("there is nothing to wait for");
        let said = flushed.failure.as_deref().unwrap_or("nothing");
        assert!(said.contains("has ended"), "the flush said {said}");
        assert_eq!((flushed.lost, flushed.is_complete()), (lost, false));
    }
    assert_eq!(otlp.lost(), 5);
}

// U48 re-review R6
#[test]
fn a_flush_ends_at_once_when_consent_is_withdrawn() {
    let executor = ManualExecutor::new();
    let away = Collector::with(&executor, |_, _| status(503));
    let telemetry = Telemetry::granted();
    let (otlp, tracer) = otlp(away, &telemetry, &executor, 10);
    spans(&tracer, 3);
    let flushed = flush(&otlp, &executor);
    assert_eq!(*flushed.lock().unwrap(), None);
    telemetry.set_consent(false);
    executor.run_until_stalled();
    let flushed = flushed.lock().unwrap().clone().expect("the flush waits for nothing");
    assert_eq!((flushed.lost, flushed.held), (3, 0));
    assert!(flushed.failure.unwrap().contains("consent"));
}

// U48 re-review R7: everything arrived but the report of what had not.
#[test]
fn a_flush_says_that_a_loss_was_not_told() {
    let executor = ManualExecutor::new();
    let collector =
        Collector::with(&executor, |path, _| status(if path == "/v1/logs" { 503 } else { 200 }));
    let (otlp, tracer) = otlp(collector, &Telemetry::granted(), &executor, 10);
    spans(&tracer, 41);
    let flushed = flush(&otlp, &executor);
    executor.advance(Duration::from_secs(60));
    let flushed = flushed.lock().unwrap().clone().unwrap();
    assert_eq!((flushed.accepted, flushed.held, flushed.is_complete()), (40, 0, false));
    assert!(flushed.failure.unwrap().contains("503"));
}

// U48 re-review R10
#[test]
fn a_batch_that_always_fails_does_not_hold_up_the_others_for_good() {
    let executor = ManualExecutor::new();
    // It takes spans again once it is told that some were lost.
    let told = AtomicBool::new(false);
    let collector = Collector::with(&executor, move |path, _| {
        let told = told.fetch_or(path == "/v1/logs", Ordering::SeqCst);
        status(if path == "/v1/logs" || told { 200 } else { 503 })
    });
    let (otlp, tracer) = otlp(collector.clone(), &Telemetry::granted(), &executor, 10);
    spans(&tracer, 20);
    for _ in 0..3600 {
        executor.advance(Duration::from_secs(1));
    }
    assert_eq!(otlp.lost(), 10, "the first batch is given up");
    assert_eq!(collector.told(), [["10"]]);
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(0)), "the next was taken");
}

/// A collector that answers 503 until `back`.
fn away_until(executor: &ManualExecutor, back: Duration) -> Arc<Collector> {
    let clock = executor.clone();
    Collector::with(executor, move |_, _| status(if clock.now() < back { 503 } else { 200 }))
}

// U48 re-review 2 S1: 30 records come before the last try of the first.
#[test]
fn giving_up_a_batch_loses_no_record_that_came_later() {
    let executor = ManualExecutor::new();
    let away = away_until(&executor, Duration::from_secs(3300));
    let (otlp, tracer) = otlp(away, &Telemetry::granted(), &executor, 100);
    spans(&tracer, 1);
    // The sender sees it now, and not only when the time has passed.
    executor.run_until_stalled();
    executor.advance(Duration::from_secs(1500));
    assert_eq!(otlp.lost(), 0);
    spans(&tracer, 30);
    executor.advance(Duration::from_secs(1800));
    assert_eq!(otlp.lost(), 1, "only the first failed for so long");
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(30)));
}

// U48 re-review 2 S1: each flush is a try, but none shortens the half hour.
#[test]
fn many_flushes_in_a_short_outage_lose_nothing() {
    let executor = ManualExecutor::new();
    let away = away_until(&executor, Duration::from_secs(60));
    let (otlp, tracer) = otlp(away.clone(), &Telemetry::granted(), &executor, 10);
    spans(&tracer, 10);
    for _ in 0..30 {
        let _waiting = flush(&otlp, &executor);
        executor.advance(Duration::from_secs(1));
    }
    assert!(away.times().len() >= 20, "more flushes than tries it takes to give up");
    assert_eq!(otlp.lost(), 0, "flushes used up the tries");
    executor.advance(Duration::from_secs(40));
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(10)));
}

/// What a panic is raised with, whose own drop panics too.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's own drop");
    }
}

// U48 review M11: it is tried again, and the sender lives on.
#[test]
fn a_service_that_panics_loses_nothing() {
    let executor = ManualExecutor::new();
    let collector = Collector::with(&executor, |_, number| {
        assert!(number > 1, "the service's own mistake");
        if number == 2 {
            std::panic::panic_any(Bomb);
        }
        status(200)
    });
    let (otlp, tracer) = otlp(collector.clone(), &Telemetry::granted(), &executor, 10);
    spans(&tracer, 3);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| flush(&otlp, &executor)));
    let flushed = caught.expect("the panic left the exporter");
    assert_eq!(*flushed.lock().unwrap(), None);
    for _ in 0..30 {
        executor.advance(Duration::from_secs(1));
    }
    assert_eq!(*flushed.lock().unwrap(), Some(accepted(3)));
}

// L9-F55
#[test]
fn withdrawing_consent_drops_what_was_not_sent_for_good() {
    let executor = ManualExecutor::new();
    // The answer to a request already on its way is about the first consent.
    for answer in [200, 503] {
        let (first, after, gated) = Gated::new(&executor);
        let telemetry = Telemetry::from_state(None);
        let (otlp, tracer) = otlp(gated, &telemetry, &executor, 2);
        telemetry.set_consent(true);
        for _ in 0..3 {
            drop(tracer.span("first consent", None));
        }
        executor.run_until_stalled();
        telemetry.set_consent(false);
        telemetry.set_consent(true);
        drop(tracer.span("second consent", None));
        first.send(answer).unwrap();
        assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(1)), "{answer}");
        let body = after.bodies("/v1/traces").concat();
        assert!(body.contains("resourceSpans") && body.contains("second consent"), "{body}");
        assert!(!body.contains("first consent"), "{body}");
        assert!(Telemetry::from_state(Some(&telemetry.to_state())).consented());
    }
}

// L9-F32
#[test]
fn logs_reach_the_collector_under_their_own_service() {
    let executor = ManualExecutor::new();
    let collector = Collector::answering(&executor, &[]);
    let telemetry = Telemetry::granted();
    let (otlp, tracer) = otlp(collector.clone(), &telemetry, &executor, 10);
    let other = Tracer::new("other", &telemetry, vec![Box::new(otlp.clone())]);
    tracer.log(Level::Warn, "low disk", &[], None);
    other.log(Level::Info, "started", &[], None);
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(2)));
    assert_eq!(collector.times().len(), 1, "no request for a signal with nothing to send");
    let body: serde_json::Value = serde_json::from_str(&collector.bodies("/v1/logs")[0]).unwrap();
    let resources = body["resourceLogs"].as_array().unwrap();
    let service = |at: usize| &resources[at]["resource"]["attributes"][0]["value"]["stringValue"];
    assert_eq!((service(0), service(1)), (&"app".into(), &"other".into()));
    let log = &resources[0]["scopeLogs"][0]["logRecords"][0];
    assert_eq!(
        (&log["body"]["stringValue"], &log["severityNumber"]),
        (&"low disk".into(), &13.into())
    );
}

// L9-F32: the operator learns of a loss without calling `lost()`.
#[test]
fn the_collector_is_told_once_how_many_records_were_lost() {
    let executor = ManualExecutor::new();
    // The first report does not arrive, and is made again.
    let collector = Collector::answering(&executor, &[200, 503]);
    let telemetry = Telemetry::granted();
    let (otlp, tracer) = otlp(collector.clone(), &telemetry, &executor, 10);
    let other = Tracer::new("other", &telemetry, vec![Box::new(otlp.clone())]);
    spans(&tracer, 43);
    spans(&other, 4);
    assert_eq!(otlp.lost(), 7);
    let flushed = flush(&otlp, &executor);
    assert_eq!(collector.told(), [["3", "4"]], "for each service");
    executor.advance(Duration::from_secs(5));
    assert_eq!(collector.told(), [["3", "4"], ["3", "4"]], "the first did not arrive");
    assert_eq!(*flushed.lock().unwrap(), Some(accepted(40)));
    tracer.log(Level::Info, "later", &[], None);
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(1)));
    assert_eq!(collector.told()[2], Vec::<String>::new(), "told once");
    assert_eq!(otlp.lost(), 7);
}

// U48 review L7, M11: a collector for traces alone.
#[test]
fn a_collector_that_takes_no_logs_is_not_asked_over_and_over() {
    let executor = ManualExecutor::new();
    let collector =
        Collector::with(&executor, |path, _| status(if path == "/v1/logs" { 404 } else { 200 }));
    let telemetry = Telemetry::granted();
    let (otlp, tracer) = otlp(collector.clone(), &telemetry, &executor, 10);
    spans(&tracer, 41);
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(40)));
    for _ in 0..600 {
        executor.advance(Duration::from_secs(1));
    }
    assert_eq!(collector.told(), [["1"]], "asked once");
    // The next log carries it along; both are refused.
    tracer.log(Level::Info, "refused", &[], None);
    assert_eq!(flush(&otlp, &executor).lock().unwrap().as_ref().unwrap().refused, 1);
    assert_eq!((collector.told(), otlp.lost()), (vec![vec!["1".to_owned()]; 2], 2));
    // Another consent is asked for the first time again (R6).
    telemetry.set_consent(false);
    telemetry.set_consent(true);
    spans(&tracer, 41);
    assert_eq!(*flush(&otlp, &executor).lock().unwrap(), Some(accepted(40)));
    assert_eq!(collector.told().len(), 3);
}

// U48 review L6
#[test]
fn what_a_collector_rejects_of_a_batch_is_counted() {
    let executor = ManualExecutor::new();
    let collector = Collector::with(&executor, |path, _| {
        let body: &[u8] = if path == "/v1/traces" {
            br#"{"partialSuccess":{"rejectedSpans":"3"}}"#
        } else {
            // Of a report alone: it was not a record, so it is not lost.
            br#"{"partialSuccess":{"rejectedLogRecords":1}}"#
        };
        HttpResponse::new(200, Vec::new(), body.to_vec())
    });
    let (otlp, tracer) = otlp(collector.clone(), &Telemetry::granted(), &executor, 10);
    spans(&tracer, 10);
    let flushed = flush(&otlp, &executor).lock().unwrap().clone().unwrap();
    assert_eq!((flushed.accepted, flushed.refused, otlp.lost()), (7, 3, 3));
    executor.advance(Duration::from_secs(60));
    assert_eq!(collector.told(), [["3"]]);
}
