//! The collector's exporter: OTLP over HTTP, sent by one task.
//!
//! A record stays in its queue until the collector has answered for it, so
//! a send that fails, is cancelled or panics has nothing to give back. Only
//! the sender takes records out; [`OtlpExporter::flush`] asks it to go on
//! and waits for its answers.
//!
//! The sender does not own the executor. It could then be the last to have
//! it, and a runtime dropped by its own task may panic (a `TokioExecutor`
//! does not, but an application may bring another).

use std::collections::{BTreeMap, VecDeque};
use std::future::poll_fn;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use rustnative_core::inspect::new_token;
use rustnative_core::panic::{catch, is_cancellation, panic_message};
use rustnative_core::{
    Executor, ExecutorHandle, HttpRequest, HttpResponse, HttpService, Method, ServiceError,
    SleepFuture,
};
use serde_json::{Value, json};

use crate::export::{Exporter, lost_record};
use crate::trace::{Consent, Level, LogRecord, SpanKind, SpanRecord, Telemetry, Watcher, now_ns};

/// How long a record waits for others before a batch that is not full is
/// sent, and the longest first wait after a failure.
const LINGER: Duration = Duration::from_secs(5);
/// The longest wait after a failure, whatever the collector asks for.
const LONGEST_WAIT: Duration = Duration::from_secs(300);
/// For how long and how often a batch fails before it is given up, so that
/// one the collector always fails on does not hold up the others for good.
/// Flushes make the tries come sooner, so the time has to pass as well.
const PATIENCE: Duration = Duration::from_secs(1800);
const TRIES: u32 = 16;
/// How many batches of each signal are held while the collector is slow or
/// away.
const HELD_BATCHES: usize = 4;
/// How many bytes of each signal are held, by [`span_bytes`]'s estimate.
const HELD_BYTES: usize = 4 << 20;
/// Where a batch is cut, however few records it has.
const BATCH_BYTES: usize = HELD_BYTES / HELD_BATCHES;

fn attributes(values: &BTreeMap<String, Value>) -> Vec<Value> {
    values
        .iter()
        .map(|(key, value)| {
            let any = match value {
                Value::String(text) => json!({ "stringValue": text }),
                Value::Bool(flag) => json!({ "boolValue": flag }),
                // OTLP's `intValue` is signed; a larger number goes as a double.
                Value::Number(number) if number.is_i64() => {
                    json!({ "intValue": number.to_string() })
                }
                Value::Number(number) => json!({ "doubleValue": number }),
                other => json!({ "stringValue": other.to_string() }),
            };
            json!({ "key": key, "value": any })
        })
        .collect()
}

/// What `records` hold, wrapped as OTLP wraps every signal: a resource per
/// service, each with one scope. `kind` is the signal's name in the field
/// names (`resourceSpans`, `scopeSpans`, `spans`).
fn otlp<T>(kind: [&str; 3], records: &[(&str, &T)], json: fn(&T) -> Value) -> Value {
    let [resources, scopes, items] = kind;
    let mut services: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for (service, record) in records {
        services.entry(service).or_default().push(json(record));
    }
    let services: Vec<Value> = services
        .into_iter()
        .map(|(service, records)| {
            json!({
                "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": service } }] },
                scopes: [{ "scope": { "name": "rustnative" }, items: records }],
            })
        })
        .collect();
    json!({ resources: services })
}

fn otlp_span(span: &SpanRecord) -> Value {
    json!({
        "traceId": span.trace_id,
        "spanId": span.span_id,
        "parentSpanId": span.parent_id.clone().unwrap_or_default(),
        "name": span.name,
        "kind": match span.kind { SpanKind::Internal => 1, SpanKind::Server => 2, SpanKind::Client => 3 },
        "startTimeUnixNano": span.start_ns.to_string(),
        "endTimeUnixNano": span.end_ns.to_string(),
        "attributes": attributes(&span.attributes),
        // Unset unless it failed: the application did not say it went well.
        "status": span.error.as_ref().map_or_else(|| json!({}), |error| json!({ "code": 2, "message": error })),
    })
}

fn otlp_log(log: &LogRecord) -> Value {
    let (number, text) = match log.level {
        Level::Debug => (5, "DEBUG"),
        Level::Info => (9, "INFO"),
        Level::Warn => (13, "WARN"),
        Level::Error => (17, "ERROR"),
    };
    json!({
        "timeUnixNano": log.time_ns.to_string(),
        "severityNumber": number,
        "severityText": text,
        "body": { "stringValue": log.body },
        "attributes": attributes(&log.attributes),
        "traceId": log.trace_id.clone().unwrap_or_default(),
        "spanId": log.span_id.clone().unwrap_or_default(),
    })
}

fn spans_body(spans: &[(&str, &SpanRecord)]) -> Value {
    otlp(["resourceSpans", "scopeSpans", "spans"], spans, otlp_span)
}

fn logs_body(logs: &[(&str, &LogRecord)]) -> Value {
    otlp(["resourceLogs", "scopeLogs", "logRecords"], logs, otlp_log)
}

/// The OTLP/HTTP JSON body for `spans` (`/v1/traces`), each with the service
/// it belongs to.
#[must_use]
pub fn otlp_traces(spans: &[(String, SpanRecord)]) -> Value {
    spans_body(&spans.iter().map(|(service, span)| (service.as_str(), span)).collect::<Vec<_>>())
}

/// The OTLP/HTTP JSON body for `logs` (`/v1/logs`), each with the service it
/// belongs to.
#[must_use]
pub fn otlp_logs(logs: &[(String, LogRecord)]) -> Value {
    logs_body(&logs.iter().map(|(service, log)| (service.as_str(), log)).collect::<Vec<_>>())
}

/// How many bytes `text` takes in a JSON string, or a few more.
fn text_bytes(text: &str) -> usize {
    text.bytes()
        .map(|byte| match byte {
            b'"' | b'\\' => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

/// About how many bytes `values` come to in a body.
fn attribute_bytes(values: &BTreeMap<String, Value>) -> usize {
    values
        .iter()
        .map(|(key, value)| {
            let text = match value {
                Value::String(text) => text_bytes(text),
                Value::Array(_) | Value::Object(_) => text_bytes(&value.to_string()),
                _ => 24,
            };
            key.len() + text + 48
        })
        .sum()
}

/// About how many bytes `span` comes to in a body: its text, and what the
/// ids, times and field names take.
pub(crate) fn span_bytes(span: &SpanRecord) -> usize {
    320 + text_bytes(&span.name)
        + span.error.as_ref().map_or(0, |error| text_bytes(error))
        + attribute_bytes(&span.attributes)
}

/// About how many bytes `log` comes to in a body.
pub(crate) fn log_bytes(log: &LogRecord) -> usize {
    256 + text_bytes(&log.body) + attribute_bytes(&log.attributes)
}

/// Whether a queue has something to send.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ready {
    Nothing,
    /// Less than a batch: it can wait for more.
    Part,
    Batch,
}

struct Entry<T> {
    /// Numbers follow the order records came in, over both signals.
    number: u64,
    service: &'static str,
    bytes: usize,
    record: Arc<T>,
}

struct Queue<T> {
    entries: VecDeque<Entry<T>>,
    bytes: usize,
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self { entries: VecDeque::new(), bytes: 0 }
    }
}

impl<T> Queue<T> {
    fn ready(&self, size: usize) -> Ready {
        if self.entries.is_empty() {
            Ready::Nothing
        } else if self.entries.len() >= size || self.bytes >= BATCH_BYTES {
            Ready::Batch
        } else {
            Ready::Part
        }
    }

    /// The first records, as many as go into one request: the number of the
    /// last, and the service of each. While the batch that ends with number
    /// `failing` is still here it is that one again, without later records.
    fn batch(
        &self,
        size: usize,
        failing: Option<u64>,
    ) -> (Option<u64>, Vec<(&'static str, Arc<T>)>) {
        let first = self.entries.front().map_or(0, |entry| entry.number);
        let end = failing.filter(|end| first <= *end).unwrap_or(u64::MAX);
        let mut last = None;
        let mut bytes = 0;
        let records = self
            .entries
            .iter()
            .take(size)
            .enumerate()
            .take_while(|(at, entry)| {
                bytes += entry.bytes;
                // One larger than a batch goes alone.
                *at == 0 || (bytes <= BATCH_BYTES && entry.number <= end)
            })
            .map(|(_, entry)| {
                last = Some(entry.number);
                (entry.service, Arc::clone(&entry.record))
            })
            .collect();
        (last, records)
    }

    /// Takes the first `count` out: the number and the service of each.
    fn settle(&mut self, count: usize) -> Vec<(u64, &'static str)> {
        let count = count.min(self.entries.len());
        let settled: Vec<_> = self.entries.drain(..count).collect();
        self.bytes -= settled.iter().map(|entry| entry.bytes).sum::<usize>();
        settled.into_iter().map(|entry| (entry.number, entry.service)).collect()
    }
}

/// What became of the records an [`OtlpExporter::flush`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[must_use = "it says whether anything was left behind"]
pub struct Flushed {
    /// Records the collector took.
    pub accepted: usize,
    /// Records the collector refused for good.
    pub refused: usize,
    /// Records dropped: consent was withdrawn, the collector failed on them
    /// too often, or the exporter's task has ended (its executor stopped
    /// it). In the last case these are all that were lost by it, those
    /// recorded since included.
    pub lost: usize,
    /// Records still held when the time was up. They are sent later, if the
    /// process lives on.
    pub held: usize,
    /// Why the flush is not complete: what the last request that failed did
    /// so with, or that the exporter's task has ended. There is one without
    /// a record when only the report of earlier losses was not answered.
    pub failure: Option<String>,
}

impl Flushed {
    /// Whether the collector took everything.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.refused == 0 && self.lost == 0 && self.held == 0 && self.failure.is_none()
    }
}

/// A flush in progress. Its key is the number the next record would have
/// had: it waits for the ones before.
struct Flush {
    pending: usize,
    /// It also waits for the report of what was lost to be answered.
    owed: bool,
    so_far: Flushed,
    waker: Option<Waker>,
}

/// What the exporter's handles and its sender share.
#[derive(Default)]
struct State {
    /// The consent everything here was recorded under.
    consent: Option<Consent>,
    spans: Queue<SpanRecord>,
    logs: Queue<LogRecord>,
    next: u64,
    /// How many records were lost, in all.
    lost: u64,
    /// How many of those the collector has not been told of, by service.
    unreported: BTreeMap<&'static str, u64>,
    /// The collector refused the last report. It is not asked again for that
    /// alone; the next logs carry it.
    report_refused: bool,
    flushes: BTreeMap<u64, Flush>,
    /// A flush came: the sender does not finish waiting first.
    hurry: bool,
    failure: Option<String>,
    sender: Option<Waker>,
    stopped: bool,
    /// How many records were lost because the task had ended.
    unsendable: usize,
    random: u64,
}

impl State {
    fn lose(&mut self, service: &'static str) {
        self.lost += 1;
        *self.unreported.entry(service).or_default() += 1;
    }

    /// Whether what was lost is worth a request of its own.
    fn owes_report(&self) -> bool {
        !self.stopped && !self.report_refused && !self.unreported.is_empty()
    }

    /// What there is to send, of spans and of logs.
    fn ready(&self, size: usize) -> [Ready; 2] {
        let logs = match self.logs.ready(size) {
            Ready::Nothing if self.owes_report() => Ready::Part,
            ready => ready,
        };
        [self.spans.ready(size), logs]
    }

    /// Drops every record held.
    fn clear(&mut self) {
        self.spans = Queue::default();
        self.logs = Queue::default();
        self.unreported.clear();
        self.report_refused = false;
        self.failure = None;
        for flush in self.flushes.values_mut() {
            let dropped = std::mem::take(&mut flush.pending);
            if dropped > 0 {
                flush.so_far.lost += dropped;
                flush.so_far.failure = Some("consent was withdrawn".to_owned());
            }
            flush.owed = false;
        }
    }

    /// The flushes to look again. Wake them with the lock released.
    fn waiting(&mut self) -> Vec<Waker> {
        self.flushes.values_mut().filter_map(|flush| flush.waker.take()).collect()
    }

    fn failed(&mut self, failure: &str) {
        self.failure = Some(failure.to_owned());
        for flush in self.flushes.values_mut() {
            flush.so_far.failure = Some(failure.to_owned());
        }
    }
}

/// What differs between spans and logs.
struct Signal<T> {
    path: &'static str,
    queue: fn(&mut State) -> &mut Queue<T>,
    bytes: fn(&T) -> usize,
    body: fn(&[(&str, &T)]) -> Value,
    /// Where a `200` says how many records it did not take.
    rejected: &'static str,
    /// The record that tells the collector what was lost, for the signal
    /// that can carry it.
    lost: Option<fn(u64) -> T>,
}

const SPANS: Signal<SpanRecord> = Signal {
    path: "traces",
    queue: |state| &mut state.spans,
    bytes: span_bytes,
    body: spans_body,
    rejected: "rejectedSpans",
    lost: None,
};

const LOGS: Signal<LogRecord> = Signal {
    path: "logs",
    queue: |state| &mut state.logs,
    bytes: log_bytes,
    body: logs_body,
    rejected: "rejectedLogRecords",
    lost: Some(lost_record),
};

/// Records on their way. They are still in the queue.
struct Batch {
    consent: Option<Consent>,
    /// The number of its last record; none for a report alone.
    last: Option<u64>,
    count: usize,
    /// The losses it tells of, by service.
    told: BTreeMap<&'static str, u64>,
}

/// What became of a batch that is done with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// The collector took it, but for the first so many.
    Taken { refused: usize },
    /// It took none of it, nor the losses it told of.
    Refused,
    /// It failed [`TRIES`] times, and for as long as [`PATIENCE`].
    GivenUp,
}

struct Shared {
    telemetry: Telemetry,
    size: usize,
    state: Mutex<State>,
    /// The clock, and the runtime. Taken out when the last handle is
    /// dropped, by whoever drops it; the sender only borrows it.
    executor: Mutex<Option<Arc<dyn Executor>>>,
}

impl Shared {
    /// The state, emptied first if it was recorded under a consent that is
    /// no longer the one in force.
    fn held(&self) -> MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let consent = self.telemetry.given();
        if state.consent != consent {
            state.consent = consent;
            state.clear();
        }
        state
    }

    fn with_executor<R>(&self, ask: impl FnOnce(&dyn Executor) -> R) -> Option<R> {
        self.executor.lock().unwrap_or_else(PoisonError::into_inner).as_deref().map(ask)
    }

    fn hold<T>(&self, signal: &Signal<T>, service: &'static str, consent: &Consent, record: &T)
    where
        T: Clone,
    {
        let bytes = (signal.bytes)(record);
        let waker = {
            let mut state = self.held();
            // Made under one that was withdrawn since, or there is none.
            if state.consent.as_ref() != Some(consent) {
                // Or under another choice than the one this goes by, which
                // would not hear that it was withdrawn.
                if !consent.is_of(&self.telemetry) {
                    state.lost += 1;
                }
                return;
            }
            let before = state.ready(self.size);
            let number = state.next;
            state.next += 1;
            let stopped = state.stopped;
            let queue = (signal.queue)(&mut state);
            if stopped
                || queue.entries.len() >= self.size.saturating_mul(HELD_BATCHES)
                || queue.bytes.saturating_add(bytes) > HELD_BYTES
            {
                state.lose(service);
                state.unsendable += usize::from(stopped);
            } else {
                queue.bytes += bytes;
                let record = Arc::new(record.clone());
                queue.entries.push_back(Entry { number, service, bytes, record });
            }
            // The sender knows the rest: it looks at the queues itself.
            if state.ready(self.size) == before { None } else { state.sender.take() }
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// The next request's records and body; none when there is nothing to
    /// send any more. `most` records, and `failing` is as for
    /// [`Queue::batch`].
    fn batch<T>(
        &self,
        signal: &Signal<T>,
        most: usize,
        failing: Option<u64>,
    ) -> Option<(Batch, Value)> {
        let (consent, last, records, told) = {
            let mut state = self.held();
            let (last, records) = (signal.queue)(&mut state).batch(self.size.min(most), failing);
            let tell = signal.lost.is_some() && (!records.is_empty() || state.owes_report());
            let told = if tell { state.unreported.clone() } else { BTreeMap::new() };
            (state.consent.clone(), last, records, told)
        };
        if records.is_empty() && told.is_empty() {
            return None;
        }
        let reports: Vec<(&str, T)> = signal.lost.map_or_else(Vec::new, |lost| {
            told.iter().map(|(service, count)| (*service, lost(*count))).collect()
        });
        let all: Vec<(&str, &T)> = records
            .iter()
            .map(|(service, record)| (*service, &**record))
            .chain(reports.iter().map(|(service, report)| (*service, report)))
            .collect();
        let body = (signal.body)(&all);
        Some((Batch { consent, last, count: records.len(), told }, body))
    }

    /// Takes `batch` out of its queue, and counts it by its `fate`.
    fn settle<T>(&self, signal: &Signal<T>, batch: &Batch, fate: Fate) {
        let refused = match fate {
            Fate::Taken { refused } => refused.min(batch.count),
            Fate::Refused | Fate::GivenUp => batch.count,
        };
        let wakers = {
            let mut state = self.held();
            if fate == (Fate::Taken { refused: 0 }) {
                state.failure = None;
            }
            // Under another consent they are gone, and were counted so.
            if state.consent == batch.consent {
                let settled = (signal.queue)(&mut state).settle(batch.count);
                for (at, (number, service)) in settled.into_iter().enumerate() {
                    if at < refused {
                        state.lose(service);
                    }
                    for (_, flush) in state.flushes.range_mut(number..) {
                        flush.pending = flush.pending.saturating_sub(1);
                        let count = if at >= refused {
                            &mut flush.so_far.accepted
                        } else if fate == Fate::GivenUp {
                            &mut flush.so_far.lost
                        } else {
                            &mut flush.so_far.refused
                        };
                        *count += 1;
                    }
                }
                // Given up, a batch leaves its report still to be made.
                if signal.lost.is_some() && fate != Fate::GivenUp {
                    state.report_refused = fate == Fate::Refused;
                    if fate != Fate::Refused {
                        for (service, told) in &batch.told {
                            if let Some(count) = state.unreported.get_mut(service) {
                                *count = count.saturating_sub(*told);
                            }
                        }
                        state.unreported.retain(|_, count| *count > 0);
                    }
                    for flush in state.flushes.values_mut() {
                        flush.owed = false;
                    }
                } else if refused > 0 && state.owes_report() {
                    for flush in state.flushes.values_mut() {
                        flush.owed = true;
                    }
                }
            }
            state.waiting()
        };
        for waker in wakers {
            waker.wake();
        }
    }

    /// How long to wait after the failure that followed `failures` others:
    /// twice as long each time, shortened by up to half at random so that
    /// clients do not come back together.
    fn wait_after(&self, failures: u32) -> Duration {
        let random = {
            let mut state = self.held();
            // xorshift64, as `QueryClient` does: any spread is enough.
            let mut random = state.random;
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            state.random = random;
            random
        };
        let whole = LINGER.saturating_mul(1 << failures.min(16)).min(LONGEST_WAIT);
        let share = u32::try_from(random % 1001).unwrap_or(0);
        whole / 2 + whole / 2 * share / 1000
    }

    /// No one will send any more.
    fn stop(&self) {
        let wakers = {
            let mut state = self.held();
            state.stopped = true;
            let spans = state.spans.settle(usize::MAX);
            let logs = state.logs.settle(usize::MAX);
            for &(_, service) in spans.iter().chain(&logs) {
                state.lose(service);
            }
            state.unsendable += spans.len() + logs.len();
            for flush in state.flushes.values_mut() {
                flush.so_far.lost += std::mem::take(&mut flush.pending);
                flush.owed = false;
            }
            state.waiting()
        };
        for waker in wakers {
            waker.wake();
        }
    }

    /// Where flush `id` stands; `late` ends it as it is.
    fn flushed(&self, id: u64, late: bool, context: &Context<'_>) -> Poll<Flushed> {
        let mut state = self.held();
        let stopped = state.stopped;
        let Some(flush) = state.flushes.get_mut(&id) else {
            return Poll::Ready(Flushed::default());
        };
        if !late && (flush.pending > 0 || flush.owed) {
            flush.waker = Some(context.waker().clone());
            return Poll::Pending;
        }
        let mut flushed = Flushed { held: flush.pending, ..flush.so_far.clone() };
        if stopped {
            flushed.failure = Some("the exporter's task has ended".to_owned());
        } else if flushed.refused + flushed.lost + flushed.held == 0 && !flush.owed {
            flushed.failure = None;
        } else if flushed.failure.is_none() {
            flushed.failure = Some("the collector has not answered yet".to_owned());
        }
        Poll::Ready(flushed)
    }
}

/// A flush that waits hears at once that its records are gone.
impl Watcher for Shared {
    fn changed(&self) {
        let wakers = self.held().waiting();
        for waker in wakers {
            waker.wake();
        }
    }
}

/// When a signal may be sent next, and how much of it.
struct Lane {
    /// The most records in a request: fewer after one was too large for the
    /// collector, and an eighth more after each that it answers.
    most: usize,
    /// Until when a part of a batch waits for more.
    linger: Option<Duration>,
    failures: u32,
    failing: Option<Failing>,
    retry: Option<Retry>,
}

/// The batch that failed last. It is sent again as it was, so giving it up
/// loses only records that were in it from the first.
struct Failing {
    /// The number of its last record.
    last: u64,
    /// When it first failed.
    since: Duration,
    tries: u32,
}

impl Default for Lane {
    fn default() -> Self {
        Self { most: usize::MAX, linger: None, failures: 0, failing: None, retry: None }
    }
}

struct Retry {
    at: Duration,
    /// Until when the collector asked to be left alone. A flush cuts the
    /// wait short, but not to less than this.
    not_before: Duration,
}

impl Lane {
    fn due(&mut self, ready: Ready, state: &State, hurry: bool, now: Duration) -> Option<Duration> {
        if let Some(retry) = self.retry.as_mut().filter(|_| hurry) {
            retry.at = retry.not_before;
        }
        if ready == Ready::Nothing {
            self.linger = None;
            return None;
        }
        if let Some(retry) = &self.retry {
            return Some(retry.at);
        }
        if ready == Ready::Batch || !state.flushes.is_empty() {
            return Some(now);
        }
        Some(*self.linger.get_or_insert(now.saturating_add(LINGER)))
    }
}

/// The exporter's one task.
struct Sender {
    shared: Arc<Shared>,
    http: Arc<dyn HttpService>,
    endpoint: String,
}

/// However the task ends, or if it never begins.
impl Drop for Sender {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

impl Sender {
    async fn run(self) {
        let mut lanes = [Lane::default(), Lane::default()];
        // The two take turns, so neither starves the other.
        let mut first = 0;
        while let Some(lane) = self.next(&mut lanes, first).await {
            if lane == 0 {
                self.send(&SPANS, &mut lanes[0]).await;
            } else {
                self.send(&LOGS, &mut lanes[1]).await;
            }
            first = 1 - lane;
        }
    }

    /// Waits until a lane is due, and says which; none when the executor is
    /// gone.
    async fn next(&self, lanes: &mut [Lane; 2], first: usize) -> Option<usize> {
        let mut sleep: Option<(Duration, SleepFuture)> = None;
        poll_fn(|context| {
            loop {
                let Some(now) = self.shared.with_executor(Executor::now) else {
                    return Poll::Ready(None);
                };
                let mut until: Option<Duration> = None;
                {
                    let mut state = self.shared.held();
                    state.sender = Some(context.waker().clone());
                    let hurry = std::mem::take(&mut state.hurry);
                    let ready = state.ready(self.shared.size);
                    let due = [first, 1 - first]
                        .map(|lane| (lane, lanes[lane].due(ready[lane], &state, hurry, now)));
                    for (lane, due) in due {
                        let Some(due) = due else { continue };
                        if due <= now {
                            return Poll::Ready(Some(lane));
                        }
                        until = Some(until.map_or(due, |until| until.min(due)));
                    }
                }
                // Woken by a record, a flush, or the end of the program.
                let Some(until) = until else { return Poll::Pending };
                if sleep.as_ref().is_none_or(|(at, _)| *at != until) {
                    sleep = self
                        .shared
                        .with_executor(|executor| executor.sleep(until.saturating_sub(now)))
                        .map(|timer| (until, timer));
                }
                let Some((_, timer)) = &mut sleep else { return Poll::Ready(None) };
                ready!(timer.as_mut().poll(context));
                sleep = None;
            }
        })
        .await
    }

    async fn send<T: Send + Sync>(&self, signal: &Signal<T>, lane: &mut Lane) {
        lane.linger = None;
        lane.retry = None;
        let failing = lane.failing.take();
        let end = failing.as_ref().map(|failing| failing.last);
        let Some((batch, body)) = self.shared.batch(signal, lane.most, end) else { return };
        let request =
            HttpRequest::new(Method::Post, format!("{}/v1/{}", self.endpoint, signal.path))
                .body(body.to_string().into_bytes())
                .header("content-type", "application/json");
        let answer = match request {
            Ok(request) => answer(&*self.http, request).await,
            Err(error) => Err(error.to_string()),
        };
        let (failure, asked) = match &answer {
            Ok(response) if (200..300).contains(&response.status()) => {
                lane.failures = 0;
                lane.most = lane.most.saturating_add(lane.most / 8 + 1);
                let rejected = rejected(response, signal.rejected).min(batch.count);
                if rejected > 0 {
                    self.shared.held().failed("the collector rejected a part of a batch");
                }
                self.shared.settle(signal, &batch, Fate::Taken { refused: rejected });
                return;
            }
            // What OTLP says to try again.
            Ok(response) if matches!(response.status(), 429 | 502 | 503 | 504) => {
                (format!("the collector answered {}", response.status()), retry_after(response))
            }
            // Too large: the half of it may not be, and goes at once. One
            // record alone is refused, below.
            Ok(response) if response.status() == 413 && batch.count > 1 => {
                lane.failures = 0;
                lane.most = batch.count / 2;
                lane.retry = Some(Retry { at: Duration::ZERO, not_before: Duration::ZERO });
                return;
            }
            // Anything else would be refused again; the next batch may not.
            Ok(response) => {
                lane.failures = 0;
                lane.most = lane.most.saturating_add(lane.most / 8 + 1);
                let failure = format!("the collector refused the batch: {}", response.status());
                self.shared.held().failed(&failure);
                self.shared.settle(signal, &batch, Fate::Refused);
                return;
            }
            Err(error) => (error.clone(), None),
        };
        self.shared.held().failed(&failure);
        let Some(now) = self.shared.with_executor(Executor::now) else { return };
        // A report alone holds nothing up, and goes on being tried.
        if let Some(last) = batch.last {
            let mut failing = failing.filter(|failing| failing.last == last).unwrap_or(Failing {
                last,
                since: now,
                tries: 0,
            });
            failing.tries = failing.tries.saturating_add(1);
            if failing.tries >= TRIES && now.saturating_sub(failing.since) >= PATIENCE {
                self.shared.settle(signal, &batch, Fate::GivenUp);
            } else {
                lane.failing = Some(failing);
            }
        }
        let asked = asked.unwrap_or_default().min(LONGEST_WAIT);
        let wait = self.shared.wait_after(lane.failures).max(asked);
        lane.failures = lane.failures.saturating_add(1);
        lane.retry =
            Some(Retry { at: now.saturating_add(wait), not_before: now.saturating_add(asked) });
    }
}

/// `http`'s answer. A service that panics has failed; the sender goes on.
async fn answer(http: &dyn HttpService, request: HttpRequest) -> Result<HttpResponse, String> {
    let mut answer = pin!(async { http.execute(request).await });
    poll_fn(|context| {
        catch(true, || answer.as_mut().poll(context)).map_or_else(
            |payload| {
                Poll::Ready(Err(if is_cancellation(&*payload) {
                    panic_message(&*payload)
                } else {
                    "the HTTP service panicked".to_owned()
                }))
            },
            |answer| answer.map_err(|error: ServiceError| error.to_string()),
        )
    })
    .await
}

/// The `Retry-After` of `response`: seconds, or a date. A date is read by the
/// `Date` the response was sent at, so that this machine's clock may be
/// wrong, and by that clock when there is none.
fn retry_after(response: &HttpResponse) -> Option<Duration> {
    let header = |wanted: &str| {
        let mut headers = response.headers().iter();
        headers.find(|(name, _)| name.eq_ignore_ascii_case(wanted)).map(|(_, value)| value.trim())
    };
    let asked = header("retry-after")?;
    if let Ok(seconds) = asked.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let until = http_date(asked)?;
    let now = header("date").and_then(http_date).unwrap_or_else(|| now_ns() / 1_000_000_000);
    Some(Duration::from_secs(until.saturating_sub(now)))
}

/// The seconds since 1970 of a date as HTTP writes it: `Sun, 06 Nov 1994
/// 08:49:37 GMT`. The two older forms, which no server may send any more,
/// are not read.
fn http_date(text: &str) -> Option<u64> {
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut words = text.split(' ').skip(1);
    let day: u64 = words.next()?.parse().ok().filter(|day| (1..=31).contains(day))?;
    let month = words.next()?;
    let month = u64::try_from(MONTHS.iter().position(|name| *name == month)?).ok()?;
    let year: u64 = words.next()?.parse().ok().filter(|year| (1970..=9999).contains(year))?;
    let mut time = words.next()?.split(':').map(|part| part.parse::<u64>().ok());
    let mut part = |below: u64| time.next()?.filter(|part| *part < below);
    // A leap second is written as 60.
    let seconds = part(24)? * 3600 + part(60)? * 60 + part(61)?;
    if time.next().is_some() || words.next() != Some("GMT") || words.next().is_some() {
        return None;
    }
    // Years that begin in March end with the leap day.
    let (year, month) = if month < 2 { (year - 1, month + 10) } else { (year, month - 2) };
    let days = year * 365 + year / 4 - year / 100 + year / 400 + (month * 153 + 2) / 5 + day - 1;
    // 719468 days from March of year 0 to 1970.
    Some(days.checked_sub(719_468)? * 86_400 + seconds)
}

/// How many records a `200` says were not taken (OTLP's partial success).
fn rejected(response: &HttpResponse, field: &str) -> usize {
    let body: Value = serde_json::from_slice(response.body_bytes()).unwrap_or_default();
    let count = &body["partialSuccess"][field];
    // An `int64` is a string in OTLP's JSON; some collectors send a number.
    let count = count.as_u64().or_else(|| count.as_str()?.parse().ok()).unwrap_or(0);
    usize::try_from(count).unwrap_or(usize::MAX)
}

/// Exports to an OpenTelemetry collector over OTLP/HTTP with JSON bodies
/// (`/v1/traces` and `/v1/logs`), through any `HttpService`.
///
/// One task on the [`Executor`] sends, and lives as long as the last clone
/// of the exporter. A full batch goes at once, one after another while the
/// collector takes them; anything else goes within five seconds.
///
/// **Bounds.** For each signal it holds four batches at most, and four
/// mebibytes at most; a request carries `size` records or about one mebibyte.
/// A record that finds no room is lost.
///
/// **Failures.** After a network failure or a 429, 502, 503 or 504 a batch
/// is tried again, after a wait that doubles from five seconds to five
/// minutes, shortened by up to half at random. `Retry-After`, in seconds or
/// as a date, lengthens it, up to the same five minutes. A batch is sent
/// again as it was, without later records, and is given up once it has
/// failed for half an hour and sixteen times: after 30 to 75 minutes by the
/// waits, however often [`Self::flush`] cuts one short. Any other answer
/// refuses the batch at once. Either way it is lost, and the next one goes
/// on. A request that arrived but was not answered is sent again: the
/// collector may see a batch twice.
///
/// A batch that is too large for the collector (413) is no failure: half of
/// it goes at once, the rest after it, and requests grow again slowly. One
/// record that is too large alone is refused.
///
/// **One task and two queues** serve every service that shares the exporter:
/// a request for spans that hangs until the client's own time limit holds up
/// the logs too, and a service that records a great deal can fill a queue
/// for the others.
///
/// **Losses** are counted by [`Self::lost`], and the collector is told of
/// them once it takes a request at `/v1/logs`: a log record for each
/// service, with [`crate::conventions::LOST`].
///
/// Give it a plain `HttpService`: one wrapped in [`crate::TracedHttp`] with
/// the same tracer would record a span for each request, and never be done.
/// Nor may the service own an executor whose runtime cannot be dropped by
/// its own task, since the task owns the service; a `TokioExecutor` can.
///
/// ```
/// use std::sync::Arc;
/// use std::time::Duration;
///
/// use rustnative_core::{
///     HttpRequest, HttpResponse, HttpService, ServiceError, TokioExecutor,
/// };
/// use rustnative_observe::{OtlpExporter, Telemetry, Tracer};
///
/// /// The application's own client goes here (hyper, reqwest).
/// struct Client;
///
/// #[async_trait::async_trait]
/// impl HttpService for Client {
///     async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
///         Ok(HttpResponse::new(200, Vec::new(), Vec::new()))
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// // A server's telemetry is about itself.
/// let telemetry = Telemetry::granted();
/// let (http, executor) = (Arc::new(Client), TokioExecutor::shared());
/// let otlp = OtlpExporter::new(http, "https://collector:4318", &telemetry, executor, 512);
/// let tracer = Tracer::new("notes", &telemetry, vec![Box::new(otlp.clone())]);
/// drop(tracer.span("start", None));
///
/// // On shutdown.
/// let flushed = otlp.flush(Duration::from_secs(10)).await;
/// assert!(flushed.is_complete(), "{flushed:?}");
/// assert_eq!(flushed.accepted, 1);
/// # }
/// ```
#[derive(Clone)]
pub struct OtlpExporter {
    inner: Arc<Handle>,
}

struct Handle {
    shared: Arc<Shared>,
    task: Box<dyn ExecutorHandle>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.task.abort();
        // Dropped here, on the thread of the last handle, not by the task.
        let executor = self.shared.executor.lock().unwrap_or_else(PoisonError::into_inner).take();
        drop(executor);
    }
}

impl OtlpExporter {
    /// Exports to `endpoint` (`https://collector:4318`) through `http`,
    /// `size` records at a time, on `executor`, whose clock it goes by. An
    /// application's is `TokioExecutor::shared()`, which also runs services
    /// that need Tokio's I/O.
    ///
    /// `telemetry` is the one its tracers were given: it drops what it holds
    /// when consent is withdrawn there. A record made under another one is
    /// lost.
    #[must_use]
    pub fn new(
        http: Arc<dyn HttpService>,
        endpoint: &str,
        telemetry: &Telemetry,
        executor: Arc<dyn Executor>,
        size: usize,
    ) -> Self {
        let seed = new_token()
            .ok()
            .and_then(|token| u64::from_str_radix(token.get(..16)?, 16).ok())
            .unwrap_or_else(now_ns);
        let runner = Arc::clone(&executor);
        let shared = Arc::new(Shared {
            telemetry: telemetry.clone(),
            size: size.max(1),
            state: Mutex::new(State { random: seed | 1, ..State::default() }),
            executor: Mutex::new(Some(executor)),
        });
        let watcher: Weak<Shared> = Arc::downgrade(&shared);
        telemetry.watch(watcher);
        let sender = Sender {
            shared: Arc::clone(&shared),
            http,
            endpoint: endpoint.trim_end_matches('/').to_owned(),
        };
        let task = runner.spawn(Box::pin(sender.run()));
        Self { inner: Arc::new(Handle { shared, task }) }
    }

    /// The same exporter with its waits drawn from `seed`, for a test that
    /// repeats.
    #[must_use]
    pub fn seeded(self, seed: u64) -> Self {
        self.inner.shared.held().random = seed | 1;
        self
    }

    /// Sends what is held without waiting for more, and says what became of
    /// it: of every record that was there at the call, one being sent
    /// included. Call it on shutdown.
    ///
    /// It returns when the collector has answered for each, or after
    /// `limit`: with the collector away there is no answer to wait for. A
    /// wait after a failure is cut short once, down to what the collector
    /// asked for. The exporter's executor must be running.
    pub async fn flush(&self, limit: Duration) -> Flushed {
        /// Forgets the flush, also when it is dropped before its end.
        struct Joined<'a>(&'a Shared, u64);
        impl Drop for Joined<'_> {
            fn drop(&mut self) {
                self.0.held().flushes.remove(&self.1);
            }
        }

        let shared = &*self.inner.shared;
        let mut timer = shared.with_executor(|executor| executor.sleep(limit));
        let (id, sender) = {
            let mut state = shared.held();
            let id = state.next;
            state.next += 1;
            let flush = Flush {
                pending: state.spans.entries.len() + state.logs.entries.len(),
                owed: state.owes_report(),
                so_far: Flushed {
                    lost: state.unsendable,
                    failure: state.failure.clone(),
                    ..Flushed::default()
                },
                waker: None,
            };
            state.flushes.insert(id, flush);
            state.hurry = true;
            (id, state.sender.take())
        };
        let joined = Joined(shared, id);
        if let Some(sender) = sender {
            sender.wake();
        }
        poll_fn(|context| {
            let late = timer.as_mut().is_none_or(|timer| timer.as_mut().poll(context).is_ready());
            joined.0.flushed(joined.1, late, context)
        })
        .await
    }

    /// How many records were lost: there was no room, the collector refused
    /// them or failed on them too often, the exporter's task has ended, or
    /// their tracer goes by another [`Telemetry`].
    /// Records dropped because consent was withdrawn are not counted.
    #[must_use]
    pub fn lost(&self) -> u64 {
        self.inner.shared.held().lost
    }
}

impl Exporter for OtlpExporter {
    fn span(&self, service: &'static str, consent: &Consent, span: &SpanRecord) {
        self.inner.shared.hold(&SPANS, service, consent, span);
    }
    fn log(&self, service: &'static str, consent: &Consent, log: &LogRecord) {
        self.inner.shared.hold(&LOGS, service, consent, log);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // U48 review M2
    #[test]
    fn an_http_date_is_read_and_nothing_like_one() {
        for (text, seconds) in [
            ("Thu, 01 Jan 1970 00:00:00 GMT", 0),
            ("Sun, 06 Nov 1994 08:49:37 GMT", 784_111_777),
            ("Tue, 29 Feb 2000 23:59:59 GMT", 951_868_799),
            ("Fri, 01 Jan 2100 00:00:00 GMT", 4_102_444_800),
        ] {
            assert_eq!(http_date(text), Some(seconds), "{text}");
        }
        for text in [
            "",
            "soon",
            "Sun, 06 Nov 1994 08:49:37",
            "Sun, 06 Nov 1994 08:49:37 CET",
            "Sun, 06 Nov 1994 24:00:00 GMT",
            "Sun, 00 Nov 1994 08:49:37 GMT",
            "Sun, 06 Nov 1969 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            assert_eq!(http_date(text), None, "{text}");
        }
    }
}
