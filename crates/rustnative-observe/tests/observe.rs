//! Observability (`PLAN.md` Milestone 51): one trace spans the client and
//! the server; nothing is exported without consent or by accident; metrics
//! render for Prometheus. The collector's exporter has `tests/otlp.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::RefCell;
use std::future::pending;
use std::pin::pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Waker};
use std::time::Duration;

use rustnative_core::{
    Background, Component, ComponentContext, ComponentTree, Event, HostExecutor, HostWake,
    HttpRequest, HttpResponse, HttpService, ManualClock, ManualExecutor, Method, Node, Offloaded,
    Resumed, Scheduler, ServiceError, Services, Theme,
};
use rustnative_observe::conventions::host_of;
use rustnative_observe::memory::MemoryExporter;
use rustnative_observe::metrics::MAX_SERIES;
use rustnative_observe::server::{Caller, RequestSpan, middleware};
use rustnative_observe::trace::MAX_TEXT;
use rustnative_observe::{
    Consent, Exporter, FileExporter, Flushed, Level, LogRecord, Metrics, NotATraceparent,
    OtlpExporter, SpanContext, SpanKind, SpanRecord, StdoutExporter, Telemetry, TracedHttp, Tracer,
};
use rustnative_server::local::InProcess;
use rustnative_server::{RequestContext, ServerApp, ServerError, get, post};

fn tracer(service: &'static str, exporter: &MemoryExporter) -> Tracer {
    Tracer::new(service, &Telemetry::granted(), vec![Box::new(exporter.clone())])
}

async fn hello() -> &'static str {
    "hello"
}

#[tokio::test]
async fn one_trace_spans_the_client_and_the_server() {
    let exporter = MemoryExporter::default();
    let (before, after) = middleware(tracer("server", &exporter), Caller::Trusted);
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .route("/hello", get(hello).public())
        .into_service();

    let client_tracer = tracer("client", &exporter);
    let http = TracedHttp::new(Arc::new(InProcess(service)), client_tracer.clone());
    {
        let screen = client_tracer.span("open notes", None);
        let response = http
            .within(screen.context().cloned())
            .route("/hello")
            .execute(HttpRequest::get("https://api.example.com/hello?secret=1"))
            .await
            .unwrap();
        assert_eq!(response.body_bytes(), b"hello");
        client_tracer.log(Level::Info, "loaded", &[], screen.context());
    }

    let spans = exporter.spans();
    let find = |kind: SpanKind| spans.iter().find(|span| span.kind == kind).unwrap();
    let (client, server) = (find(SpanKind::Client), find(SpanKind::Server));
    let screen = spans.iter().find(|span| span.name == "open notes").unwrap();
    assert_eq!(client.trace_id, screen.trace_id);
    assert_eq!(server.trace_id, client.trace_id, "one trace across the boundary");
    assert_eq!(server.parent_id.as_deref(), Some(client.span_id.as_str()));
    assert_eq!(client.name, "GET /hello");
    assert_eq!(client.attributes["server.address"], "api.example.com");
    assert_eq!(server.attributes["http.response.status_code"], 200);
    assert_eq!(exporter.logs()[0].trace_id.as_deref(), Some(screen.trace_id.as_str()));
}

async fn traced(span: RequestSpan) -> String {
    span.0.map_or_else(|| "untraced".to_owned(), |context| context.trace_id().to_owned())
}

// L9-F33
#[tokio::test]
async fn a_stranger_cannot_choose_the_trace_its_request_is_filed_under() {
    let claimed = "4bf92f3577b34da6a3ce929d0e0e4736";
    for (caller, joins) in [(Caller::Trusted, true), (Caller::Untrusted, false)] {
        let exporter = MemoryExporter::default();
        let (before, after) = middleware(tracer("server", &exporter), caller);
        let service = InProcess(
            ServerApp::new()
                .before(before)
                .after(after)
                .route("/trace", get(traced).public())
                .into_service(),
        );
        let request = HttpRequest::get("https://api.example.com/trace")
            .header("traceparent", format!("00-{claimed}-00f067aa0ba902b7-01"))
            .unwrap();
        let answer = service.execute(request).await.unwrap();
        let span = exporter.spans().remove(0);
        assert_eq!(span.trace_id == claimed, joins, "{caller:?}");
        assert_eq!(span.parent_id.is_some(), joins, "{caller:?}");
        assert_eq!(answer.body_bytes(), span.trace_id.as_bytes(), "the handler sees its span");
    }
}

/// Keeps each request it is sent, and answers `200`.
#[derive(Default)]
struct Seen(Mutex<Vec<HttpRequest>>);

#[async_trait::async_trait]
impl HttpService for Seen {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        self.0.lock().unwrap().push(request);
        Ok(HttpResponse::new(200, Vec::new(), Vec::new()))
    }
}

// L9-F55
#[tokio::test]
async fn requests_through_one_service_keep_their_own_parents() {
    let exporter = MemoryExporter::default();
    let tracer = tracer("client", &exporter);
    let http = TracedHttp::new(Arc::<Seen>::default(), tracer.clone());
    let (alice, bob) = (tracer.span("alice", None), tracer.span("bob", None));
    let for_alice = http.within(alice.context().cloned());
    let for_bob = http.within(bob.context().cloned());
    for service in [&for_alice, &for_bob, &http] {
        service.execute(HttpRequest::get("https://api.example.com/")).await.unwrap();
    }
    let parents: Vec<_> = exporter.spans().into_iter().map(|span| span.parent_id).collect();
    let id = |context: Option<&SpanContext>| context.map(|context| context.span_id().to_owned());
    assert_eq!(parents, [id(alice.context()), id(bob.context()), None]);
}

/// Text a person typed or saw, wherever it may turn up.
const MARKER: &str = "hunter2";

struct Unreachable;

#[async_trait::async_trait]
impl HttpService for Unreachable {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        Err(ServiceError::new(format!("cannot reach {}", request.url())))
    }
}

// L9-F33, L9d.3
#[tokio::test]
async fn no_text_a_person_typed_or_saw_is_exported_by_default() {
    let exporter = MemoryExporter::default();
    let (before, after) = middleware(tracer("server", &exporter), Caller::Trusted);
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .route(
            "/reset/:token",
            post(|| async { format!("<h1>{MARKER}</h1>") }).csrf_exempt().public(),
        )
        .into_service();
    let client = tracer("client", &exporter);
    let request = || {
        HttpRequest::new(
            Method::Post,
            format!("https://{MARKER}:{MARKER}@example.com/reset/{MARKER}?access_token={MARKER}#{MARKER}"),
        )
        .body(format!("password={MARKER}"))
    };
    let http = TracedHttp::new(Arc::new(InProcess(service)), client.clone());
    let answer = http.execute(request()).await.unwrap();
    assert!(String::from_utf8_lossy(answer.body_bytes()).contains(MARKER), "the page shows it");
    TracedHttp::new(Arc::new(Unreachable), client.clone()).execute(request()).await.unwrap_err();
    let span = client.span("save", None).attribute("note.title", MARKER);
    client.log(Level::Info, "saved", &[("note.title", MARKER.into())], span.context());
    drop(span);

    let spans = exporter.spans();
    let everything = serde_json::to_string(&(&spans, exporter.logs())).unwrap();
    assert!(!everything.contains(MARKER), "{everything}");
    assert_eq!(spans.len(), 4, "server, client, unreachable, save");
    let server = spans.iter().find(|span| span.kind == SpanKind::Server).unwrap();
    assert_eq!(server.name, "POST /reset/:token", "named by route");
    assert_eq!(server.attributes["http.route"], "/reset/:token");
    assert!(spans.iter().any(|span| span.error.as_deref() == Some("the request failed")));
}

// L9-F33 (U48 review M5): whatever holds the marker, the host does not.
#[test]
fn a_host_is_read_from_no_other_part_of_a_url() {
    let texts = [MARKER, "hunter2.example", "hun/ter2", "hun?ter2", "hun#ter2", "hun@ter2", "80"];
    let texts = texts.into_iter().chain(["hun:ter2", "x://hunter2/", "https://hunter2.example/"]);
    for text in texts {
        for url in [
            format!("https://{text}@api.test/"),
            format!("https://{text}:{text}@api.test:8080/a"),
            format!("https://bob:{text}@api.test"),
            format!("https://bob:1{text}@api.test"),
            format!("https://api.test/{text}"),
            format!("https://api.test?q={text}"),
            format!("https://api.test/?q={text}#{text}"),
            format!("https://api.test#{text}"),
            format!("https://api.test\\{text}"),
            // With an `@` it is a name and a password, and the text the host.
            format!("https://api.test:{}/", text.replace('@', "")),
            format!("/go/{text}?to={text}#{text}"),
            format!("go?to=https://{text}"),
            format!("//{text}/"),
            text.to_owned(),
            format!("ftp://{text}/"),
            format!("mailto:{text}"),
        ] {
            let host = host_of(&url);
            let known = [None, Some("api.test"), Some("api.test:80"), Some("api.test:8080")];
            // A whole URL is not a part of one.
            assert!(known.contains(&host) || url == text, "{url}: {host:?}");
        }
    }
    assert_eq!(host_of("HTTPS://bob:pw@API.test:8080/x"), Some("API.test:8080"));
    assert_eq!(host_of("http://my_service:80/"), Some("my_service:80"));
    assert_eq!(host_of("http://[2001:db8::1]:80/"), Some("[2001:db8::1]:80"));
    for url in ["https://", "https:///x", "https://a b/", "https://ü.test", "https://[hunter2]/"] {
        assert_eq!(host_of(url), None, "{url}");
    }
}

// L9-F33 (U48 review M7, L12): one `traceparent`, and the request otherwise
// as it was.
#[tokio::test]
async fn a_traceparent_the_request_has_is_replaced() {
    let seen = Arc::new(Seen::default());
    let exporter = MemoryExporter::default();
    let http = TracedHttp::new(seen.clone(), tracer("app", &exporter));
    let old = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let request = HttpRequest::new(Method::Post, "https://api.test/")
        .body("body")
        .timeout(Duration::from_secs(3))
        .header("Traceparent", old)
        .and_then(|request| request.header("accept", "text/plain"))
        .unwrap();
    http.execute(request).await.unwrap();
    let sent = seen.0.lock().unwrap().remove(0);
    let span = exporter.spans().remove(0);
    let ours = format!("00-{}-{}-01", span.trace_id, span.span_id);
    let header = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    assert_eq!(sent.headers(), [header("accept", "text/plain"), header("traceparent", &ours)]);
    assert_eq!((sent.body_bytes(), sent.time_limit()), (&b"body"[..], Duration::from_secs(3)));
}

/// Never answers.
struct Silent;

#[async_trait::async_trait]
impl HttpService for Silent {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
        pending().await
    }
}

// U48 review M8: the timeout is in `tests/runtime.rs`, which serves.
#[tokio::test]
async fn a_span_without_an_answer_says_so() {
    let exporter = MemoryExporter::default();
    let (before, after) = middleware(tracer("server", &exporter), Caller::Untrusted);
    let app = ServerApp::new()
        .before(before)
        .before(Arc::new(|request: &mut RequestContext| {
            if request.path() == "/refused" { Err(ServerError::not_found()) } else { Ok(()) }
        }))
        .after(after)
        .route("/refused", get(hello).public())
        .route("/panics", get(panics).public());
    let service = InProcess(app.into_service());
    for (path, status, error) in [
        // Refused, which is an answer (U47 runs after-middleware on it).
        ("/refused", 404, None),
        ("/panics", 500, Some("panicked")),
    ] {
        let answer = service.execute(HttpRequest::get(path)).await.unwrap();
        assert_eq!(answer.status(), status);
        let span = exporter.spans().pop().unwrap();
        assert_eq!((&*span.name, span.error.as_deref()), (&*format!("GET {path}"), error));
        assert_eq!(span.attributes["http.response.status_code"], status);
    }

    // A client's request, dropped before its answer.
    let http = TracedHttp::new(Arc::new(Silent), tracer("client", &exporter));
    let request = http.execute(HttpRequest::get("https://api.test/"));
    tokio::select! {
        biased;
        _ = request => panic!("it never answers"),
        () = async {} => {}
    }
    let span = exporter.spans().pop().unwrap();
    assert_eq!(span.kind, SpanKind::Client);
    assert!(span.error.unwrap().contains("cancelled"));
}

/// Records a span when it is dropped.
struct Farewell(Tracer);

impl Drop for Farewell {
    fn drop(&mut self) {
        drop(self.0.span("farewell", None));
    }
}

// U48 re-review R11
#[test]
fn only_a_span_whose_code_panicked_says_so() {
    let exporter = MemoryExporter::default();
    let tracer = tracer("app", &exporter);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _farewell = Farewell(tracer.clone());
        let _open = tracer.span("open", None);
        let failed = tracer.span("failed", None);
        failed.fail("the disk is full");
        panic!("a mistake");
    }))
    .unwrap_err();
    let said: Vec<_> = exporter
        .spans()
        .into_iter()
        .map(|span| (span.name, span.error.unwrap_or_default()))
        .collect();
    let said: Vec<_> = said.iter().map(|(name, error)| (&**name, &**error)).collect();
    assert_eq!(said, [("failed", "the disk is full"), ("open", "panicked"), ("farewell", "")]);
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

async fn offloads() -> &'static str {
    dropped_work().await;
    "counted"
}

// U48, with U35's T7: the answer and the span both say that the request was
// cancelled, and the next panic on that thread is one. In a middleware the
// answer says so, and the span has that answer.
#[tokio::test]
async fn a_handler_whose_offloaded_work_was_dropped_is_cancelled_and_did_not_panic() {
    let exporter = MemoryExporter::default();
    let (before, after) = middleware(tracer("server", &exporter), Caller::Untrusted);
    let app = ServerApp::new()
        .before(before)
        .before(Arc::new(|request: &mut RequestContext| {
            if request.path() == "/middleware" {
                let mut work = pin!(dropped_work());
                let polled = work.as_mut().poll(&mut Context::from_waker(Waker::noop()));
                panic!("the dropped work did not unwind: {}", polled.is_ready());
            }
            Ok(())
        }))
        .after(after)
        .route("/middleware", get(hello).public())
        .route("/offloads", get(offloads).public())
        .route("/panics", get(panics).public());
    let service = InProcess(app.into_service());
    for (path, status, error) in [
        ("/offloads", 503, "ended before an answer: cancelled or timed out"),
        ("/middleware", 503, "server error"),
        ("/panics", 500, "panicked"),
    ] {
        let answer = service.execute(HttpRequest::get(path)).await.unwrap();
        assert_eq!(answer.status(), status, "{path}");
        let span = exporter.spans().pop().unwrap();
        assert_eq!((&*span.name, span.error.as_deref()), (&*format!("GET {path}"), Some(error)));
    }
}

// U48, with U35's T7: offloaded work its executor drops unwinds whoever
// awaits it, and that is a cancellation.
#[test]
fn a_span_whose_offloaded_work_was_dropped_does_not_say_it_panicked() {
    let exporter = MemoryExporter::default();
    let tracer = tracer("app", &exporter);
    let mut work = pin!(async {
        let _span = tracer.span("count", None);
        dropped_work().await
    });
    let mut context = Context::from_waker(Waker::noop());
    let polled = rustnative_core::panic::catch(true, || work.as_mut().poll(&mut context));
    assert!(polled.is_err(), "the refused work unwound its awaiter");
    let span = exporter.spans().pop().unwrap();
    assert_eq!((&*span.name, span.error.as_deref()), ("count", None));
}

async fn panics() -> &'static str {
    panic!("a handler's mistake")
}

// U48 review L13: any token can be a method.
#[tokio::test]
async fn a_method_http_does_not_define_is_not_named() {
    let exporter = MemoryExporter::default();
    let http = TracedHttp::new(Arc::<Seen>::default(), tracer("app", &exporter));
    let method = Method::parse(MARKER).unwrap();
    http.execute(HttpRequest::new(method, "https://api.test/")).await.unwrap();
    let span = exporter.spans().remove(0);
    assert_eq!(
        (&*span.name, &span.attributes["http.request.method"]),
        ("_OTHER", &"_OTHER".into())
    );
}

// U48 review M11: two applications below prefixes are told apart by their
// services, not by the route.
#[tokio::test]
async fn a_route_leaves_out_the_mount_prefix() {
    let exporter = MemoryExporter::default();
    let (before, after) = middleware(tracer("server", &exporter), Caller::Untrusted);
    let app = ServerApp::new().prefix("/app").before(before).after(after);
    let service = InProcess(app.route("/notes/:id", get(hello).public()).into_service());
    service.execute(HttpRequest::get("/app/notes/7")).await.unwrap();
    assert_eq!(exporter.spans()[0].name, "GET /notes/:id");
}

// U48 review M10: one bound for every exporter.
#[test]
fn an_attributes_text_is_cut_at_its_bound() {
    let exporter = MemoryExporter::default();
    let tracer = tracer("app", &exporter).allowing(&["text", "list", "short"]);
    let text = "é".repeat(1000);
    let fields = [
        ("text", format!("x{text}").into()),
        ("list", vec![text.clone()].into()),
        ("short", vec![1, 2].into()),
    ];
    tracer.log(Level::Info, "long", &fields, None);
    drop(tracer.span("long", None).attribute("text", text));
    let log = exporter.logs().remove(0);
    assert_eq!(log.attributes["text"], format!("x{}", "é".repeat(511)), "whole characters");
    assert!(log.attributes["list"].as_str().unwrap().len() <= MAX_TEXT);
    assert_eq!(log.attributes["short"], serde_json::json!([1, 2]));
    assert_eq!(exporter.spans()[0].attributes["text"], "é".repeat(512));
}

#[test]
fn an_attribute_is_exported_once_its_key_is_named() {
    let exporter = MemoryExporter::default();
    let tracer = tracer("app", &exporter).allowing(&["rows"]).allowing(&["pages"]);
    let fields = [("rows", 12.into()), ("pages", 2.into()), ("title", "x".into())];
    tracer.log(Level::Info, "loaded", &fields, None);
    let log = exporter.logs().remove(0);
    assert_eq!(log.attributes.keys().collect::<Vec<_>>(), ["pages", "rows"]);
}

// L9-F33: left out, but not silently.
#[test]
fn an_attribute_left_out_is_counted_and_its_key_named_once() {
    let exporter = MemoryExporter::default();
    let tracer = tracer("app", &exporter);
    for _ in 0..3 {
        drop(tracer.span("save", None).attribute("note.title", MARKER));
        tracer.log(Level::Info, "saved", &[("note.author", MARKER.into())], None);
    }
    assert_eq!(tracer.left_out(), 6);
    let named: Vec<_> = exporter
        .logs()
        .into_iter()
        .filter_map(|log| {
            let key = log.attributes.get("rustnative.telemetry.left_out")?.as_str()?;
            Some((log.level, key.to_owned()))
        })
        .collect();
    assert_eq!(
        named,
        [(Level::Warn, "note.title".to_owned()), (Level::Warn, "note.author".to_owned())]
    );
    let everything = serde_json::to_string(&(exporter.spans(), exporter.logs())).unwrap();
    assert!(!everything.contains(MARKER), "the value is never named: {everything}");
    // Again under a consent of its own (U48 review L9).
    let telemetry = Telemetry::granted();
    let tracer = Tracer::new("app", &telemetry, vec![Box::new(exporter.clone())]);
    let said = |tracer: &Tracer| {
        let before = exporter.logs().len();
        drop(tracer.span("save", None).attribute("note.title", MARKER));
        exporter.logs().len() - before
    };
    assert_eq!((said(&tracer), said(&tracer)), (1, 0));
    telemetry.set_consent(false);
    telemetry.set_consent(true);
    assert_eq!(said(&tracer), 1);
}

#[test]
fn traceparent_round_trips_and_rejects_garbage() {
    let sent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let context = SpanContext::from_traceparent(sent).unwrap();
    assert_eq!(context.traceparent(), sent, "sent on as it came");
    assert_eq!(context.span_id(), "00f067aa0ba902b7");
    // L9-F33: the flag says what the caller said, not always `01`.
    let unsampled = sent.replace("7-01", "7-00");
    assert_eq!(
        SpanContext::from_traceparent(&unsampled).unwrap().traceparent(),
        unsampled,
        "the flag"
    );
    // It is stored as the same text, and read by the same rules.
    let stored = serde_json::to_value(&context).unwrap();
    assert_eq!(stored, sent);
    assert_eq!(serde_json::from_value::<SpanContext>(stored).unwrap(), context);
    serde_json::from_value::<SpanContext>(MARKER.into()).unwrap_err();
    let error: NotATraceparent = SpanContext::try_from(MARKER.to_owned()).unwrap_err();
    assert_eq!(error.to_string(), "not a traceparent");
    let later = "cc-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-more";
    assert_eq!(SpanContext::from_traceparent(later), Some(context));
    for garbage in [
        "nonsense",
        "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
        "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-zz",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-more",
        "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
    ] {
        assert_eq!(SpanContext::from_traceparent(garbage), None, "{garbage}");
    }
}

/// An endpoint no test may reach.
struct Forbidden;

#[async_trait::async_trait]
impl HttpService for Forbidden {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
        panic!("sent without consent")
    }
}

/// Stands for any exporter, an application's own among them.
struct Untouchable;

impl Exporter for Untouchable {
    fn span(&self, _: &'static str, _: &Consent, _: &SpanRecord) {
        panic!("exported without consent")
    }
    fn log(&self, _: &'static str, _: &Consent, _: &LogRecord) {
        panic!("exported without consent")
    }
}

/// Removes the log at `path`, and what stays beside it.
fn remove_log(path: &std::path::Path) {
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(path.with_extension("log.lock")).unwrap();
}

// Task 8.6, L9d.1
#[tokio::test]
async fn no_exporter_is_reached_without_consent() {
    let telemetry = Telemetry::from_state(None);
    let executor = ManualExecutor::new();
    let clock = Arc::new(executor.clone());
    let otlp = OtlpExporter::new(Arc::new(Forbidden), "https://no.test", &telemetry, clock, 1);
    let path = std::env::temp_dir().join(format!("rn-observe-consent-{}.log", std::process::id()));
    let file = Arc::new(FileExporter::open(&path, 1 << 20).unwrap());
    let exporters: Vec<Box<dyn Exporter>> =
        vec![Box::new(Untouchable), Box::new(otlp.clone()), Box::new(Arc::clone(&file))];
    let tracer = Tracer::new("app", &telemetry, exporters);

    // Begun without consent, ended with it: still not exported.
    let early = tracer.span("begun before", None);
    drop(tracer.span("off", None));
    tracer.log(Level::Info, "off", &[], None);
    telemetry.set_consent(true);
    drop(early);
    let given = telemetry.given().unwrap();
    // Begun with consent, ended without it.
    let late = tracer.span("ended after", None);
    telemetry.set_consent(false);
    drop(late);
    // Handed to the collector's exporter by something other than a tracer.
    let kept = MemoryExporter::default();
    drop(self::tracer("app", &kept).span("direct", None));
    otlp.span("app", &given, &kept.spans()[0]);
    file.span("app", &given, &kept.spans()[0]);
    assert_eq!(otlp.flush(Duration::from_secs(1)).await, Flushed::default());
    // Were anything held, it would be sent within the minute.
    executor.run_until_stalled();
    executor.advance(Duration::from_secs(60));

    drop((tracer, file));
    let written = std::fs::metadata(&path).unwrap().len();
    remove_log(&path);
    assert_eq!(written, 0, "no file write either");
}

/// Set for the process that [`standard_output_gets_nothing_without_consent`]
/// starts: this test binary again, whose standard output it reads.
const WRITES_TO_STDOUT: &str = "RUSTNATIVE_OBSERVE_STDOUT";

#[test]
fn standard_output_gets_nothing_without_consent() {
    let name = "standard_output_gets_nothing_without_consent";
    if std::env::var_os(WRITES_TO_STDOUT).is_some() {
        return write_to_stdout();
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture"])
        .env(WRITES_TO_STDOUT, "1")
        .output()
        .unwrap();
    let written = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{written}{}", String::from_utf8_lossy(&output.stderr));
    // The records of the exporter among the lines of the test's own. The name
    // of the test is on the line that the first record is written to.
    let records: Vec<&str> =
        written.lines().filter_map(|line| line.get(line.find("{\"")?..)).collect();
    let named = |name: &str| records.iter().filter(|record| record.contains(name)).count();
    assert_eq!((named("with consent"), named("without")), (2, 0), "{written}");
    assert_eq!(records.len(), 2, "nothing else: {written}");
}

/// What the process above does: a span and a log record with consent, and the
/// rest without it.
fn write_to_stdout() {
    let telemetry = Telemetry::from_state(None);
    let stdout = Arc::new(StdoutExporter::new().unwrap());
    let written = || assert!(stdout.flush(Duration::from_secs(60)));
    let tracer = Tracer::new("app", &telemetry, vec![Box::new(Arc::clone(&stdout))]);
    drop(tracer.span("without: never given", None));
    tracer.log(Level::Info, "without: never given", &[], None);
    telemetry.set_consent(true);
    let given = telemetry.given().unwrap();
    drop(tracer.span("with consent", None));
    tracer.log(Level::Info, "with consent", &[], None);
    written(); // a record that still waits is dropped with the consent
    let late = tracer.span("without: ended after", None);
    telemetry.set_consent(false);
    drop(late);
    tracer.log(Level::Info, "without: withdrawn", &[], None);
    // Handed over by something other than a tracer, under the consent that
    // was withdrawn.
    let kept = MemoryExporter::default();
    let direct = self::tracer("app", &kept);
    drop(direct.span("without: direct", None));
    direct.log(Level::Info, "without: direct", &[], None);
    stdout.span("app", &given, &kept.spans()[0]);
    stdout.log("app", &given, &kept.logs()[0]);
    written();
}

// L9-F33
#[test]
fn a_log_file_is_replaced_when_full_and_counts_what_it_could_not_write() {
    let directory = std::env::temp_dir().join(format!("rn-observe-file-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("app.log");
    let telemetry = Telemetry::granted();
    let file = Arc::new(FileExporter::open(&path, 1000).unwrap());
    let written = || assert!(file.flush(Duration::from_secs(60)));
    let tracer = Tracer::new("app", &telemetry, vec![Box::new(Arc::clone(&file))]);
    for _ in 0..100 {
        tracer.log(Level::Info, "a line", &[], None);
    }
    written();
    let old = directory.join("app.log.1");
    let size = |path| std::fs::metadata(path).unwrap().len();
    assert!(size(&path) <= 1000 && size(&old) <= 1000, "{} and {}", size(&path), size(&old));
    let newest = std::fs::read_to_string(&path).unwrap();
    assert!(newest.lines().all(|line| serde_json::from_str::<serde_json::Value>(line).is_ok()));
    assert_eq!(file.lost(), 0);

    // A directory where the full file should go: the records are counted.
    std::fs::remove_file(&old).unwrap();
    std::fs::create_dir_all(old.join("in the way")).unwrap();
    for _ in 0..100 {
        tracer.log(Level::Info, "a line", &[], None);
    }
    assert!(!file.flush(Duration::from_secs(60)), "it says that some are missing");
    let lost = file.lost();
    // Room again: the next line says how many are missing, and only it.
    std::fs::remove_dir_all(&old).unwrap();
    tracer.log(Level::Info, "back", &[], None);
    tracer.log(Level::Info, "after", &[], None);
    written();
    let text = std::fs::read_to_string(&path).unwrap();
    let told: Vec<_> = text.lines().filter(|line| line.contains("telemetry.lost")).collect();
    assert_eq!(told.len(), 1, "{text}");
    assert!(told[0].contains(&format!("\"rustnative.telemetry.lost\":{lost}")), "{}", told[0]);
    assert_eq!(file.lost(), lost);
    drop((tracer, file));
    std::fs::remove_dir_all(&directory).unwrap();
    assert!(lost > 0, "a line that cannot be written is counted");
}

// U48 re-review R8
#[test]
fn a_line_an_earlier_process_did_not_finish_spoils_no_other() {
    let path = std::env::temp_dir().join(format!("rn-observe-torn-{}.log", std::process::id()));
    std::fs::write(&path, "{\"service\":\"app\"}\n{\"service\":").unwrap();
    for body in ["first", "second"] {
        let telemetry = Telemetry::granted();
        let file = FileExporter::open(&path, 1 << 20).unwrap();
        let tracer = Tracer::new("app", &telemetry, vec![Box::new(file)]);
        tracer.log(Level::Info, body, &[], None);
    }
    let text = std::fs::read_to_string(&path).unwrap();
    remove_log(&path);
    let whole = |line: &&str| serde_json::from_str::<serde_json::Value>(line).is_ok();
    let count = text.lines().filter(whole).count();
    assert_eq!((count, text.lines().count()), (3, 4), "one line is not whole: {text}");
}

// U48 review L3: the two replaced the file under each other.
#[test]
fn a_file_another_exporter_writes_to_is_refused() {
    let name = format!("rn-observe-claimed-{}.log", std::process::id());
    let path = std::env::temp_dir().join(&name);
    let first = FileExporter::open(&path, 1 << 20).unwrap();
    // By another way to it, too.
    let around = std::env::temp_dir().join(".").join(&name);
    let refused = [&path, &around].map(|path| FileExporter::open(path, 1 << 20).is_err());
    drop(first);
    // By a link to it, before there is a file.
    #[cfg(unix)]
    {
        let link = path.with_extension("link");
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let through = FileExporter::open(&link, 1 << 20);
        let refused = FileExporter::open(&path, 1 << 20).is_err();
        std::fs::remove_file(&link).unwrap();
        assert!(through.is_ok() && refused, "{:?}", through.err());
    }
    let after = FileExporter::open(&path, 1 << 20).is_ok();
    remove_log(&path);
    assert_eq!((refused, after), ([true, true], true), "until the first is gone");
}

/// Where this test's program, started by itself, writes its log.
const LOG_OF_ANOTHER: &str = "RN_OBSERVE_LOG_OF_ANOTHER";

// U48 review L3, between processes: on Linux and macOS each of the two
// replaced the file the other was writing to.
#[test]
fn a_file_another_process_writes_to_is_refused_until_that_process_is_gone() {
    use std::io::{BufRead as _, Read as _};
    use std::process::{Command, Stdio};
    if let Some(path) = std::env::var_os(LOG_OF_ANOTHER) {
        let file = FileExporter::open(path, 300).unwrap();
        println!("writing");
        // Until its parent is done, or gone.
        std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
        return drop(file);
    }
    let directory = std::env::temp_dir().join(format!("rn-observe-other-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("app.log");
    for killed in [false, true] {
        let mut other = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("a_file_another_process_writes_to_is_refused_until_that_process_is_gone")
            .env(LOG_OF_ANOTHER, &path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = std::io::BufReader::new(other.stdout.take().unwrap()).lines();
        assert!(said.any(|line| line.unwrap().ends_with("writing")), "it opened the file");
        let refused = FileExporter::open(&path, 300).err().map(|error| error.kind());
        // While that process has moved the full log away and not made the new
        // one yet, there is no file, and this one makes none.
        let full = directory.join("app.log.1");
        std::fs::rename(&path, &full).unwrap();
        let between = FileExporter::open(&path, 300).is_err() && !path.exists();
        std::fs::rename(&full, &path).unwrap();
        if killed {
            other.kill().unwrap();
        }
        drop(other.stdin.take());
        // Read to its end, so that it never writes to a closed pipe.
        assert_eq!(said.last().is_some(), !killed);
        assert_eq!(other.wait().unwrap().success(), !killed);
        assert!(refused.is_some(), "the file was opened by two processes");
        assert!(between, "nothing is made in the place of a log being replaced");
        FileExporter::open(&path, 300).unwrap();
    }
    std::fs::remove_dir_all(&directory).unwrap();
}

// Nobody can replace a file where none can be made, so none is asked for.
#[cfg(unix)]
#[test]
fn a_log_in_a_directory_that_takes_no_other_file_is_written_to() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = std::env::temp_dir().join(format!("rn-observe-closed-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("app.log");
    std::fs::write(&path, "").unwrap();
    let mode = |mode| {
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o500);
    // Root may write anywhere, and has no such directory.
    let closed = std::fs::write(directory.join("other"), "").is_err();
    let opened = FileExporter::open(&path, 300).err();
    mode(0o700);
    // What is at the lock's name and cannot be locked is no such directory.
    std::fs::write(directory.join("elsewhere"), "").unwrap();
    std::fs::remove_file(directory.join("app.log.lock")).ok();
    std::os::unix::fs::symlink(directory.join("elsewhere"), directory.join("app.log.lock"))
        .unwrap();
    let through_a_link = FileExporter::open(&path, 300).is_err();
    std::fs::remove_dir_all(&directory).unwrap();
    assert!(opened.is_none(), "{opened:?}, closed: {closed}");
    assert!(through_a_link, "no link is followed");
}

// Only a directory that takes no other file is one: whatever else is wrong
// with the lock is said, and which file it is.
#[cfg(unix)]
#[test]
fn a_log_whose_lock_cannot_be_made_or_opened_is_refused_and_says_so() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = std::env::temp_dir().join(format!("rn-observe-locks-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let refused = |name: &str| {
        let error = FileExporter::open(directory.join(name), 300).err();
        error.is_some_and(|error| error.to_string().contains(&format!("{name}.lock")))
    };
    // As long as a name may be, `.1` and all: `.lock` is longer.
    let long = refused(&"a".repeat(252));
    // Another user's, left behind. Root opens it all the same.
    let lock = directory.join("app.log.lock");
    std::fs::write(&lock, "").unwrap();
    std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o000)).unwrap();
    let root = std::fs::OpenOptions::new().write(true).open(&lock).is_ok();
    let another = root || refused("app.log");
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!((long, another), (true, true));
}

// U48 review L1, L2: a rotated log stays as private as it was, and what is
// not a file of its own is never moved.
#[cfg(unix)]
#[test]
fn a_replaced_log_keeps_its_permissions_and_a_link_is_not_replaced() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let directory = std::env::temp_dir().join(format!("rn-observe-mode-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let (path, link) = (directory.join("app.log"), directory.join("link.log"));
    std::fs::write(&path, "").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&path, &link).unwrap();
    let fill = |path: &std::path::Path| {
        let telemetry = Telemetry::granted();
        let file = FileExporter::open(path, 300).unwrap();
        let tracer = Tracer::new("app", &telemetry, vec![Box::new(file)]);
        for _ in 0..10 {
            tracer.log(Level::Info, "a line", &[], None);
        }
    };
    let old = directory.join("app.log.1");
    fill(&link);
    let kept = std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink();
    let moved = old.exists() || directory.join("link.log.1").exists();
    fill(&path);
    let mode =
        |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let modes = (mode(&path), mode(&old));
    // As a process leaves it that stops before it makes the new file.
    std::fs::remove_file(&path).unwrap();
    drop(FileExporter::open(&path, 300).unwrap());
    let next = mode(&path);
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(next, 0o600, "made after the full one was moved");
    assert!(kept && !moved, "the link is written through, not moved");
    assert_eq!(modes, (0o600, 0o600));
}

// U48 review L1: on Windows a log's own access list stays with its name.
#[cfg(windows)]
#[test]
fn a_replaced_log_keeps_its_access_list() {
    let directory = std::env::temp_dir().join(format!("rn-observe-list-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("app.log");
    std::fs::write(&path, "").unwrap();
    let icacls = |arguments: &[&str]| {
        let output = std::process::Command::new("icacls").arg(&path).args(arguments).output();
        String::from_utf8_lossy(&output.unwrap().stdout).into_owned()
    };
    // Its owner alone, by an entry of its own. The reset marks what the folder
    // handed down as inherited, or some folders' entries would stay.
    icacls(&["/reset"]);
    icacls(&["/inheritance:r", "/grant:r", "*S-1-3-4:F"]);
    let old = icacls(&[]);
    let telemetry = Telemetry::granted();
    let file = FileExporter::open(&path, 300).unwrap();
    let tracer = Tracer::new("app", &telemetry, vec![Box::new(file)]);
    for _ in 0..10 {
        tracer.log(Level::Info, "a line", &[], None);
    }
    drop(tracer);
    let (new, moved) = (icacls(&[]), directory.join("app.log.1").exists());
    // As a process leaves it that stops before it makes the new file.
    std::fs::remove_file(&path).unwrap();
    drop(FileExporter::open(&path, 300).unwrap());
    let next = icacls(&[]);
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(old.matches(":(").count(), 1, "others are on the list: {old}");
    assert_eq!(next, old, "made after the full one was moved");
    assert!(moved, "the log was full: {old}");
    assert_eq!(new, old);
}

#[test]
fn metrics_render_for_prometheus() {
    let metrics = Metrics::new();
    metrics.counter("renders_total", &[]).unwrap().add(3);
    metrics.counter("jobs_total", &[("kind", "a \"b\"\n")]).unwrap().add(1);
    let latency = metrics.histogram("render_ms", &[], &[1.0, 5.0, 16.0]).unwrap();
    for value in [0.5, 4.0, 30.0] {
        latency.record(value);
    }
    // L9-F33: a value that is not a number does not spoil the sum for good.
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        latency.record(value);
    }
    let text = metrics.prometheus();
    assert!(text.contains("\nrenders_total 3\n"), "{text}");
    assert!(text.contains("\njobs_total{kind=\"a \\\"b\\\"\\n\"} 1\n"), "{text}");
    assert!(text.contains("\nrender_ms_bucket{le=\"5\"} 2\n"), "{text}");
    assert!(text.contains("\nrender_ms_bucket{le=\"+Inf\"} 3\n"), "{text}");
    assert!(text.contains("\nrender_ms_sum 34.5\nrender_ms_count 3\n"), "{text}");
}

// L9-F33 (U48 review M6): a wrong name is refused, not rewritten into one
// that another metric may have.
#[test]
fn a_metric_asked_for_wrongly_is_refused() {
    let metrics = Metrics::new();
    metrics.counter("a_b", &[]).unwrap().add(1);
    metrics.histogram("ms", &[], &[1.0]).unwrap().record(0.5);
    let shown = metrics.prometheus();
    for name in ["a b", "9lives", "", "a{x=\"1\"}\nfake 9"] {
        metrics.counter(name, &[]).unwrap_err();
        metrics.histogram(name, &[], &[1.0]).unwrap_err();
    }
    metrics.counter("c", &[("le", "1")]).unwrap_err();
    metrics.counter("c", &[("a b", "1")]).unwrap_err();
    metrics.counter("c", &[("a", "1"), ("a", "2")]).unwrap_err();
    metrics.counter("ms", &[]).unwrap_err();
    metrics.histogram("a_b", &[], &[1.0]).unwrap_err();
    metrics.histogram("ms", &[], &[2.0]).unwrap_err();
    metrics.histogram("h", &[], &[2.0, 1.0]).unwrap_err();
    // Series with one name (re-review R12): `ms_count` is of `ms`.
    metrics.counter("ms_count", &[]).expect_err("a histogram has that series");
    let other = Metrics::new();
    other.counter("s_sum", &[]).unwrap();
    other.histogram("s", &[], &[1.0]).unwrap_err();
    assert_eq!(metrics.prometheus(), shown);
}

// U48 review M6: what is past the bound is still counted.
#[test]
fn a_metrics_label_sets_are_bounded() {
    let metrics = Metrics::new();
    for number in 0..MAX_SERIES + 5 {
        let value: &'static str = number.to_string().leak();
        metrics.counter("hits", &[("page", value)]).unwrap().add(1);
    }
    let text = metrics.prometheus();
    assert_eq!(text.lines().count(), 1 + MAX_SERIES + 1);
    assert!(text.contains("\nhits{otel_metric_overflow=\"true\"} 5\n"), "{text}");
}
