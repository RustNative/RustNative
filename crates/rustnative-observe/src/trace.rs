//! Spans, logs, and trace context.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rustnative_core::inspect::new_token;
use rustnative_core::panic::is_cancelling;
use rustnative_core::{HttpRequest, HttpResponse, HttpService, ServiceError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::export::Exporter;

pub(crate) fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
}

/// What a span says that ended while it was still waiting for an answer.
const UNANSWERED: &str = "ended before an answer: cancelled or timed out";

/// The most bytes of text an attribute exports. The rest is cut off.
pub const MAX_TEXT: usize = 1024;

/// `value`, with no more text than [`MAX_TEXT`]. A longer list or object is
/// exported as the beginning of its JSON.
fn bounded(value: Value) -> Value {
    let mut text = match value {
        Value::String(text) => text,
        Value::Array(_) | Value::Object(_) => {
            let text = value.to_string();
            if text.len() <= MAX_TEXT {
                return value;
            }
            text
        }
        value => return value,
    };
    let end = (0..=MAX_TEXT.min(text.len())).rev().find(|end| text.is_char_boundary(*end));
    text.truncate(end.unwrap_or(0));
    Value::String(text)
}

/// Where a span sits in its trace (W3C Trace Context). A [`Tracer`] makes
/// one, or [`Self::from_traceparent`] reads it, so its ids are always ids.
/// It is stored as its `traceparent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct SpanContext {
    trace_id: String,
    span_id: String,
    sampled: bool,
}

/// A text that was to be a [`SpanContext`] is not a `traceparent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct NotATraceparent;

impl std::fmt::Display for NotATraceparent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("not a traceparent")
    }
}

impl std::error::Error for NotATraceparent {}

impl From<SpanContext> for String {
    fn from(context: SpanContext) -> Self {
        context.traceparent()
    }
}

impl TryFrom<String> for SpanContext {
    type Error = NotATraceparent;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::from_traceparent(&value).ok_or(NotATraceparent)
    }
}

impl SpanContext {
    /// A new span's, in `parent`'s trace or one of its own.
    fn under(parent: Option<&Self>) -> std::io::Result<Self> {
        let mut span_id = new_token()?;
        span_id.truncate(16);
        let trace_id = match parent {
            Some(parent) => parent.trace_id.clone(),
            None => new_token()?,
        };
        Ok(Self { trace_id, span_id, sampled: true })
    }

    /// The trace, 32 hex digits.
    #[must_use]
    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }

    /// The span, 16 hex digits.
    #[must_use]
    pub fn span_id(&self) -> &str {
        &self.span_id
    }

    /// Whether whoever made this context records its trace. A tracer's own
    /// is always so, also under a parent that is not.
    #[must_use]
    pub const fn sampled(&self) -> bool {
        self.sampled
    }

    /// The `traceparent` header value.
    #[must_use]
    pub fn traceparent(&self) -> String {
        format!("00-{}-{}-{:02x}", self.trace_id, self.span_id, u8::from(self.sampled))
    }

    /// Reads a `traceparent` header value (W3C Trace Context, section 3.2).
    /// A version later than `00` may add fields, which are ignored.
    #[must_use]
    pub fn from_traceparent(value: &str) -> Option<Self> {
        let mut parts = value.trim().split('-');
        let (version, trace, span, flags) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let hex = |part: &str, length: usize| {
            part.len() == length && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        };
        let zero = |part: &str| part.bytes().all(|byte| byte == b'0');
        if !hex(version, 2)
            || version == "ff"
            || (version == "00" && parts.next().is_some())
            || !hex(trace, 32)
            || zero(trace)
            || !hex(span, 16)
            || zero(span)
            || !hex(flags, 2)
        {
            return None;
        }
        Some(Self {
            trace_id: trace.to_owned(),
            span_id: span.to_owned(),
            sampled: u8::from_str_radix(flags, 16).ok()? & 1 == 1,
        })
    }
}

/// A span's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SpanKind {
    /// Work inside the process.
    Internal,
    /// An outgoing request.
    Client,
    /// An incoming request.
    Server,
}

/// A finished span.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpanRecord {
    /// The trace.
    pub trace_id: String,
    /// The span.
    pub span_id: String,
    /// The parent span, if any.
    pub parent_id: Option<String>,
    /// What it measured.
    pub name: String,
    /// Its kind.
    pub kind: SpanKind,
    /// Start, nanoseconds since the epoch.
    pub start_ns: u64,
    /// End.
    pub end_ns: u64,
    /// Its attributes (semantic conventions: [`crate::conventions`]).
    pub attributes: BTreeMap<String, Value>,
    /// An error, if it failed.
    pub error: Option<String>,
}

/// A log's severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Level {
    /// Detail.
    Debug,
    /// Normal operation.
    Info,
    /// Something to look at.
    Warn,
    /// Something failed.
    Error,
}

/// A structured log record, tied to a span when there is one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    /// When, nanoseconds since the epoch.
    pub time_ns: u64,
    /// Severity.
    pub level: Level,
    /// The message.
    pub body: String,
    /// Structured fields.
    pub attributes: BTreeMap<String, Value>,
    /// The trace it belongs to.
    pub trace_id: Option<String>,
    /// The span it belongs to.
    pub span_id: Option<String>,
}

/// Emits spans and logs to exporters, while the person consents.
///
/// What a span or a log says is fixed by the program: names, messages and
/// failures are literals, and every value is an attribute, exported only
/// when its key is on the list ([`crate::conventions::EXPORTED`], and what
/// [`Self::allowing`] adds). Text a person typed or saw has no other way in.
#[derive(Clone)]
pub struct Tracer {
    inner: Arc<TracerInner>,
    extra: Arc<[&'static str]>,
}

struct TracerInner {
    service: &'static str,
    telemetry: Telemetry,
    exporters: Vec<Box<dyn Exporter>>,
    left_out: AtomicU64,
    /// The keys left out under this consent, each named in a log record
    /// once.
    named: Mutex<(Option<Consent>, BTreeSet<&'static str>)>,
    lost: AtomicU64,
}

impl Tracer {
    /// A tracer for `service`, sending to `exporters` while `telemetry` has
    /// consent. Without it no exporter is called, whatever it does with a
    /// record, and a span costs nothing. A name read when the program starts
    /// becomes `&'static` with `String::leak`.
    #[must_use]
    pub fn new(
        service: &'static str,
        telemetry: &Telemetry,
        exporters: Vec<Box<dyn Exporter>>,
    ) -> Self {
        Self {
            inner: Arc::new(TracerInner {
                service,
                telemetry: telemetry.clone(),
                exporters,
                left_out: AtomicU64::new(0),
                named: Mutex::default(),
                lost: AtomicU64::new(0),
            }),
            extra: Arc::new([]),
        }
    }

    /// This tracer, also exporting the attributes `keys`. Name only those
    /// whose values are never text a person typed or saw.
    #[must_use]
    pub fn allowing(self, keys: &[&'static str]) -> Self {
        let extra = self.extra.iter().chain(keys).copied().collect();
        Self { inner: self.inner, extra }
    }

    /// The service name.
    #[must_use]
    pub fn service(&self) -> &'static str {
        self.inner.service
    }

    /// How many spans were not recorded for want of an id: the operating
    /// system gave no random bytes. The first is told of in a log record.
    #[must_use]
    pub fn lost(&self) -> u64 {
        self.inner.lost.load(Ordering::Relaxed)
    }

    /// How many attributes and log fields were left out because their key
    /// is not exported.
    #[must_use]
    pub fn left_out(&self) -> u64 {
        self.inner.left_out.load(Ordering::Relaxed)
    }

    fn exports(&self, key: &str) -> bool {
        crate::conventions::EXPORTED.contains(&key) || self.extra.contains(&key)
    }

    /// Counts an attribute that is not exported, and the first time under a
    /// consent names its key, never its value, in a log record of its own.
    fn leave_out(&self, key: &'static str) {
        // Not named now, so not marked as named.
        let Some(consent) = self.consent() else { return };
        self.inner.left_out.fetch_add(1, Ordering::Relaxed);
        let first = {
            let mut named = self.inner.named.lock().unwrap_or_else(PoisonError::into_inner);
            if named.0.as_ref() != Some(&consent) {
                *named = (Some(consent), BTreeSet::new());
            }
            named.1.insert(key)
        };
        if first {
            let field = (crate::conventions::LEFT_OUT, key.into());
            self.log(
                Level::Warn,
                "an attribute was left out: its key is not exported",
                &[field],
                None,
            );
        }
    }

    /// The consent a record made now is made under; none when nothing
    /// would be exported.
    fn consent(&self) -> Option<Consent> {
        self.inner.telemetry.given().filter(|_| !self.inner.exporters.is_empty())
    }

    /// Starts a span, a child of `parent` when given.
    #[must_use]
    pub fn span(&self, name: &'static str, parent: Option<&SpanContext>) -> ActiveSpan {
        self.span_of_kind(name, SpanKind::Internal, parent)
    }

    /// Starts a span of `kind`.
    #[must_use]
    pub fn span_of_kind(
        &self,
        name: &'static str,
        kind: SpanKind,
        parent: Option<&SpanContext>,
    ) -> ActiveSpan {
        self.start(kind, parent, || name.to_owned())
    }

    /// Starts a span whose name the crate makes from a route; `name` is not
    /// called when nothing is recorded.
    pub(crate) fn start(
        &self,
        kind: SpanKind,
        parent: Option<&SpanContext>,
        name: impl FnOnce() -> String,
    ) -> ActiveSpan {
        let unrecorded =
            || ActiveSpan { tracer: self.clone(), recording: None, context: parent.cloned() };
        let Some(consent) = self.consent() else { return unrecorded() };
        let Ok(context) = SpanContext::under(parent) else {
            if self.inner.lost.fetch_add(1, Ordering::Relaxed) == 0 {
                self.log(Level::Warn, "spans are lost: no random bytes to name them", &[], None);
            }
            return unrecorded();
        };
        let record = SpanRecord {
            trace_id: context.trace_id.clone(),
            span_id: context.span_id.clone(),
            parent_id: parent.map(|parent| parent.span_id.clone()),
            name: name(),
            kind,
            start_ns: now_ns(),
            end_ns: 0,
            attributes: BTreeMap::new(),
            error: None,
        };
        ActiveSpan {
            tracer: self.clone(),
            recording: Some(Recording {
                consent,
                unwinding: std::thread::panicking(),
                begun: Instant::now(),
                record: Mutex::new(record),
            }),
            context: Some(context),
        }
    }

    /// Emits a log record. A field whose key is not exported is left out,
    /// as [`ActiveSpan::set`] leaves out an attribute.
    pub fn log(
        &self,
        level: Level,
        body: &'static str,
        fields: &[(&'static str, Value)],
        span: Option<&SpanContext>,
    ) {
        let Some(consent) = self.consent() else { return };
        let record = LogRecord {
            time_ns: now_ns(),
            level,
            body: body.to_owned(),
            attributes: fields
                .iter()
                .filter(|(key, _)| self.exports(key))
                .map(|(key, value)| ((*key).to_owned(), bounded(value.clone())))
                .collect(),
            trace_id: span.map(|span| span.trace_id.clone()),
            span_id: span.map(|span| span.span_id.clone()),
        };
        for exporter in &self.inner.exporters {
            exporter.log(self.inner.service, &consent, &record);
        }
        for (key, _) in fields {
            if !self.exports(key) {
                self.leave_out(key);
            }
        }
    }
}

/// A span being recorded, and the consent it began under.
struct Recording {
    consent: Consent,
    /// Begun while a panic unwound, so in a destructor: ending during the
    /// same one is no sign that this span's code panicked.
    unwinding: bool,
    /// When it began, by a clock that nobody sets.
    begun: Instant,
    record: Mutex<SpanRecord>,
}

/// A span in progress; it ends (and is exported) when dropped. Begun
/// without consent, or ended after consent was withdrawn, it is never
/// exported. One that ends because its code panicked says so, unless it
/// already failed with a text of its own; one whose offloaded work was
/// dropped (its executor was shut down) is cancelled, and does not.
pub struct ActiveSpan {
    tracer: Tracer,
    recording: Option<Recording>,
    context: Option<SpanContext>,
}

impl ActiveSpan {
    /// Its context, for children and for propagation. A span that is not
    /// recorded passes its parent's on, and has none without a parent.
    #[must_use]
    pub const fn context(&self) -> Option<&SpanContext> {
        self.context.as_ref()
    }

    /// Whether it is recorded.
    #[cfg(feature = "server")]
    pub(crate) const fn is_recording(&self) -> bool {
        self.recording.is_some()
    }

    fn update(&self, change: impl FnOnce(&mut SpanRecord)) {
        if let Some(recording) = &self.recording {
            change(&mut recording.record.lock().unwrap_or_else(PoisonError::into_inner));
        }
    }

    /// Adds an attribute, as [`Self::set`] does.
    #[must_use]
    pub fn attribute(self, key: &'static str, value: impl Into<Value>) -> Self {
        self.set(key, value);
        self
    }

    /// Sets an attribute. One whose key is not exported is left out
    /// ([`Tracer::allowing`]): it is counted ([`Tracer::left_out`]), and a
    /// log record names the key the first time. Text past [`MAX_TEXT`] bytes
    /// is cut off.
    pub fn set(&self, key: &'static str, value: impl Into<Value>) {
        if self.recording.is_none() {
            return;
        }
        if self.tracer.exports(key) {
            self.update(|record| {
                record.attributes.insert(key.to_owned(), bounded(value.into()));
            });
        } else {
            self.tracer.leave_out(key);
        }
    }

    /// Marks it failed. `error` says what kind of failure it was; an
    /// error's own text may hold a URL or what the person typed.
    pub fn fail(&self, error: &'static str) {
        self.update(|record| record.error = Some(error.to_owned()));
    }

    /// Marks it failed until [`Self::answered`]: whatever ends it before
    /// then, its record says that no answer came.
    pub(crate) fn unanswered(&self) {
        self.fail(UNANSWERED);
    }

    /// There is an answer, whatever it says.
    pub(crate) fn answered(&self) {
        self.update(|record| record.error = None);
    }
}

impl Drop for ActiveSpan {
    fn drop(&mut self) {
        let Some(Recording { consent, unwinding, begun, record }) = self.recording.take() else {
            return;
        };
        let mut record = record.into_inner().unwrap_or_else(PoisonError::into_inner);
        // Its length, not the time of day: that may have been set meanwhile.
        let length = u64::try_from(begun.elapsed().as_nanos()).unwrap_or(u64::MAX);
        record.end_ns = record.start_ns.saturating_add(length);
        // A failure the code named itself says more.
        let unsaid = record.error.as_deref().is_none_or(|error| error == UNANSWERED);
        // Offloaded work that was dropped unwinds too, and cancels.
        if unsaid && !unwinding && std::thread::panicking() && !is_cancelling() {
            record.error = Some("panicked".to_owned());
        }
        let tracer = &self.tracer.inner;
        if consent.is_current() {
            for exporter in &tracer.exporters {
                exporter.span(tracer.service, &consent, &record);
            }
        }
    }
}

/// An `HttpService` that traces every request as a client span and sends
/// its context as `traceparent`, so the server's span joins the trace.
///
/// A span says the method, the host and the status; the URL's path and query
/// stay out of it. [`Self::route`] names the route. A request that got no
/// answer, or was dropped before one, is a failure; an answer is not one,
/// whatever its status.
///
/// The span's context takes the place of a `traceparent` the request already
/// has.
#[derive(Clone)]
pub struct TracedHttp {
    inner: Arc<dyn HttpService>,
    tracer: Tracer,
    parent: Option<SpanContext>,
    route: Option<&'static str>,
}

impl TracedHttp {
    /// Wraps `inner`.
    #[must_use]
    pub fn new(inner: Arc<dyn HttpService>, tracer: Tracer) -> Self {
        Self { inner, tracer, parent: None, route: None }
    }

    /// This service, for requests made as children of `parent`. The service
    /// it is called on, and every other one made from it, keep their own.
    #[must_use]
    pub fn within(&self, parent: Option<SpanContext>) -> Self {
        Self { parent, ..self.clone() }
    }

    /// This service, for requests to the route `pattern` (`/notes/:id`),
    /// which names their spans.
    #[must_use]
    pub fn route(&self, pattern: &'static str) -> Self {
        Self { route: Some(pattern), ..self.clone() }
    }
}

/// `request` with `context` as its one `traceparent`. It has no reason to
/// fail: the other headers were checked, and a [`SpanContext`] holds ids.
fn with_context(request: HttpRequest, context: &SpanContext) -> Result<HttpRequest, ServiceError> {
    let ours = |name: &str| name.eq_ignore_ascii_case("traceparent");
    let request = if request.headers().iter().any(|(name, _)| ours(name)) {
        // `HttpRequest` only adds headers.
        let fresh = HttpRequest::new(request.method().clone(), request.url())
            .body(request.body_bytes())
            .timeout(request.time_limit())
            .max_response_bytes(request.response_limit())
            .redirects(request.redirect_policy());
        let mut others = request.headers().iter().filter(|(name, _)| !ours(name));
        others.try_fold(fresh, |fresh, (name, value)| fresh.header(name, value))?
    } else {
        request
    };
    request.header("traceparent", context.traceparent())
}

#[async_trait::async_trait]
impl HttpService for TracedHttp {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        use crate::conventions::{
            HTTP_METHOD, HTTP_STATUS, SERVER_ADDRESS, URL_TEMPLATE, host_of, verb,
        };
        let method = verb(request.method().as_str());
        let span = self.tracer.start(SpanKind::Client, self.parent.as_ref(), || {
            self.route.map_or_else(|| method.to_owned(), |route| format!("{method} {route}"))
        });
        span.unanswered();
        span.set(HTTP_METHOD, method);
        if let Some(host) = host_of(request.url()) {
            span.set(SERVER_ADDRESS, host);
        }
        if let Some(route) = self.route {
            span.set(URL_TEMPLATE, route);
        }
        let request = match span.context() {
            Some(context) => with_context(request, context)?,
            None => request,
        };
        let result = self.inner.execute(request).await;
        match &result {
            Ok(response) => {
                span.answered();
                span.set(HTTP_STATUS, response.status());
            }
            Err(_) => span.fail("the request failed"),
        }
        result
    }
}

/// Whether the person has agreed to telemetry. It starts off; the choice is
/// kept in the state store by the caller ([`Telemetry::to_state`] /
/// [`Telemetry::from_state`]). Clones share one choice.
#[derive(Debug, Clone, Default)]
pub struct Telemetry {
    /// How often the choice has changed: odd while they agree. What was
    /// recorded under one consent is not covered by a later one.
    changes: Arc<AtomicU64>,
    watchers: Arc<Mutex<Vec<Weak<dyn Watcher>>>>,
}

/// One consent: from when the person agreed until they withdraw it. A record
/// carries the one it was made under, so an exporter that keeps records
/// cannot ask anyone else's choice about it.
#[derive(Debug, Clone)]
pub struct Consent {
    changes: Arc<AtomicU64>,
    number: u64,
}

impl Consent {
    /// Whether it is still in force. Once withdrawn it never is again: when
    /// they agree once more, that is another one.
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.changes.load(Ordering::SeqCst) == self.number
    }

    /// Whether it was given in `telemetry`, now or before.
    pub(crate) fn is_of(&self, telemetry: &Telemetry) -> bool {
        Arc::ptr_eq(&self.changes, &telemetry.changes)
    }
}

impl PartialEq for Consent {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.changes, &other.changes) && self.number == other.number
    }
}

impl Eq for Consent {}

/// Something that holds records under a consent, and hears when the choice
/// changes.
pub(crate) trait Watcher: Send + Sync {
    fn changed(&self);
}

impl Telemetry {
    /// Consent given from the start, for a process whose telemetry is about
    /// itself rather than a person at the machine: a server its operator
    /// traces, or a test.
    #[must_use]
    pub fn granted() -> Self {
        let telemetry = Self::default();
        telemetry.set_consent(true);
        telemetry
    }

    /// Records the person's choice. Withdrawing consent also drops what was
    /// recorded and not yet sent, even if they agree again.
    pub fn set_consent(&self, consent: bool) {
        let mut changes = self.changes.load(Ordering::SeqCst);
        while (changes % 2 == 1) != consent {
            let next = changes + 1;
            match self.changes.compare_exchange(changes, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => {
                    // Told with the lock released: they wake tasks (CON-9).
                    let watchers: Vec<_> = {
                        let all = self.watchers.lock().unwrap_or_else(PoisonError::into_inner);
                        all.iter().filter_map(Weak::upgrade).collect()
                    };
                    for watcher in watchers {
                        watcher.changed();
                    }
                    return;
                }
                Err(now) => changes = now,
            }
        }
    }

    /// Tells `watcher` of every change from now on, for as long as it lives.
    pub(crate) fn watch(&self, watcher: Weak<dyn Watcher>) {
        let mut all = self.watchers.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|watcher| watcher.strong_count() > 0);
        all.push(watcher);
    }

    /// Whether they agreed.
    #[must_use]
    pub fn consented(&self) -> bool {
        self.changes.load(Ordering::SeqCst) % 2 == 1
    }

    /// The consent in force, if any.
    #[must_use]
    pub fn given(&self) -> Option<Consent> {
        let number = self.changes.load(Ordering::SeqCst);
        (number % 2 == 1).then(|| Consent { changes: Arc::clone(&self.changes), number })
    }

    /// The choice, to persist.
    #[must_use]
    pub fn to_state(&self) -> Value {
        Value::Bool(self.consented())
    }

    /// The persisted choice (absent: no).
    #[must_use]
    pub fn from_state(state: Option<&Value>) -> Self {
        let telemetry = Self::default();
        telemetry.set_consent(state.and_then(Value::as_bool).unwrap_or(false));
        telemetry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Branch review O1: a clock set back during a span made it end before it
    // began, and one set forward made it hours long.
    #[test]
    fn a_span_is_as_long_as_it_took_whatever_the_clock_is_set_to() {
        const HOUR: u64 = 3_600_000_000_000;
        let exporter = crate::memory::MemoryExporter::default();
        let telemetry = Telemetry::granted();
        let tracer = Tracer::new("clock", &telemetry, vec![Box::new(exporter.clone())]);
        for set in [u64::saturating_add, u64::saturating_sub] {
            let span = tracer.span("work", None);
            // The clock was an hour from now when it began, and has been set.
            span.update(|record| record.start_ns = set(record.start_ns, HOUR));
        }
        let spans = exporter.spans();
        assert_eq!(spans.len(), 2);
        for span in spans {
            let length = span.end_ns.checked_sub(span.start_ns);
            assert!(length.is_some_and(|length| length < HOUR / 60), "{length:?}");
        }
    }
}
