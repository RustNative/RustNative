//! The serverless shapes (`PLAN.md` Web milestone K): the application
//! answers a function runtime's invocations, whole and streamed pages
//! included, on the invocation's one thread; an invocation past its
//! deadline is refused; the host's limits reach the request; work an
//! invocation spawned does not outlive it.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs, reason = "tests")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustnative_core::{Component, ComponentContext, Event, Node};
use rustnative_server::serverless::{HostLimits, lambda};
use rustnative_server::{ServerApp, get};
use rustnative_web::{Head, Page, Strategy, pending};
use serde_json::{Value, json};

struct Slow {
    notes: Option<Vec<String>>,
}

impl Component for Slow {
    type Props = ();
    type Message = Vec<String>;
    fn new((): ()) -> Self {
        Self { notes: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, notes: Vec<String>) {
        self.notes = Some(notes);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, Vec<String>>) -> Node {
        if self.notes.is_none() && context.task_scope().task_count() == 0 {
            context.spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                vec!["first".to_owned(), "second".to_owned()]
            });
        }
        let list = self.notes.as_ref().map(|notes| {
            Node::column(
                "list",
                notes
                    .iter()
                    .enumerate()
                    .map(|(i, note)| Node::label(format!("n{i}"), note.clone())),
            )
        });
        let limits = rustnative_web::request(context).map(|request| request.limits().clone());
        let deadline = limits.and_then(|limits| limits.deadline).map_or(0, |d| d.as_secs());
        Node::column(
            "page",
            [
                Node::label("title", "Notes"),
                Node::label("deadline", format!("{deadline}")),
                pending(context, "notes", list, || Node::label("loading", "Loading…")),
            ],
        )
    }
}

fn app(spawned: Arc<AtomicBool>) -> ServerApp {
    let head = || Head::new("Notes", "Your notes, on every device you use them on.");
    ServerApp::new()
        .route("/whole", get(move || async move { Page::new::<Slow>(head(), ()) }).public())
        .route(
            "/stream",
            get(move || async move { Page::new::<Slow>(head(), ()).strategy(Strategy::Streamed) })
                .public(),
        )
        .route(
            "/spawn",
            get(move || {
                let spawned = Arc::clone(&spawned);
                async move {
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        spawned.store(true, Ordering::SeqCst);
                    });
                    "started"
                }
            })
            .public(),
        )
}

fn now_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

fn read_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    let length = head
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    (head.lines().next().unwrap().to_owned(), body)
}

/// A runtime API that hands out one invocation and returns what the
/// function posted back: the path it posted to, and the body.
fn invoke(
    event: &Value,
    deadline_ms: u64,
    service: &rustnative_server::AppService,
) -> (String, Value) {
    invoke_with(
        &event.to_string(),
        &format!("lambda-runtime-deadline-ms: {deadline_ms}\r\n"),
        service,
    )
}

/// [`invoke`], with the event's text and the host's own headers as given.
fn invoke_with(
    event: &str,
    headers: &str,
    service: &rustnative_server::AppService,
) -> (String, Value) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = listener.local_addr().unwrap().to_string();
    let answer = format!(
        "HTTP/1.1 200 OK\r\nlambda-runtime-aws-request-id: abc\r\n{headers}content-length: {}\r\n\r\n{event}",
        event.len()
    );
    let host = std::thread::spawn(move || {
        let (mut next, _) = listener.accept().unwrap();
        let (line, _) = read_request(&mut next);
        assert!(line.starts_with("GET /2018-06-01/runtime/invocation/next"));
        next.write_all(answer.as_bytes()).unwrap();
        drop(next);
        let (mut posted, _) = listener.accept().unwrap();
        let (line, body) = read_request(&mut posted);
        posted.write_all(b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n").unwrap();
        (line, serde_json::from_slice(&body).unwrap())
    });
    lambda::next(&api, service, None).unwrap();
    host.join().unwrap()
}

fn http_event(path: &str) -> Value {
    json!({
        "version": "2.0",
        "rawPath": path,
        "rawQueryString": "",
        "headers": { "accept": "text/html" },
        "requestContext": { "http": { "method": "GET", "sourceIp": "10.0.0.1" } },
        "isBase64Encoded": false,
    })
}

#[test]
fn pages_are_answered_whole_on_the_invocations_thread() {
    let service = app(Arc::default()).into_service();
    for path in ["/whole", "/stream"] {
        let (line, reply) = invoke(&http_event(path), now_ms() + 30_000, &service);
        assert!(line.contains("/invocation/abc/response"), "{line}");
        assert_eq!(reply["statusCode"], 200, "{path}");
        let body = reply["body"].as_str().unwrap();
        assert!(body.contains("first") && body.contains("second"), "{path}: {body}");
        // The deadline the host gave reached the page as a limit.
        assert!(body.contains(">29<") || body.contains(">30<"), "{path}: {body}");
    }
}

#[test]
fn an_invocation_past_its_deadline_is_refused() {
    let service = app(Arc::default()).into_service();
    let (line, error) = invoke(&http_event("/whole"), now_ms().saturating_sub(1), &service);
    assert!(line.contains("/invocation/abc/error"), "{line}");
    assert_eq!(error["errorType"], "DeadlineExceeded");
}

#[test]
fn work_an_invocation_spawned_does_not_outlive_it() {
    let spawned = Arc::new(AtomicBool::new(false));
    let service = app(Arc::clone(&spawned)).into_service();
    let (_, reply) = invoke(&http_event("/spawn"), now_ms() + 30_000, &service);
    assert_eq!(reply["body"], "started");
    std::thread::sleep(Duration::from_millis(300));
    assert!(!spawned.load(Ordering::SeqCst), "the task outlived its invocation");
}

#[test]
fn limits_default_to_none_off_a_host() {
    assert_eq!(HostLimits::default().deadline, None);
}

// L9-F23: an HTTP event whose body is not the base64 it claims is the
// client's mistake, answered 400, not an unknown event.
#[test]
fn an_http_event_with_a_bad_base64_body_is_a_bad_request() {
    let service = app(Arc::default()).into_service();
    let mut event = http_event("/whole");
    event["isBase64Encoded"] = json!(true);
    event["body"] = json!("not base64 at all!");
    let (line, reply) = invoke(&event, now_ms() + 30_000, &service);
    assert!(line.contains("/invocation/abc/response"), "{line}");
    assert_eq!(reply["statusCode"], 400);
}

// L9-F23: a body past the host's response limit is refused here, collected
// only up to the limit.
#[test]
fn a_response_past_the_hosts_limit_is_refused() {
    let service = ServerApp::new()
        .route("/big", get(|| async { "x".repeat(7 * 1024 * 1024) }).public())
        .into_service();
    let request = http::Request::get("/big").body(bytes::Bytes::new()).unwrap();
    let limits = HostLimits { response_bytes: Some(6 * 1024 * 1024), ..HostLimits::default() };
    let response = rustnative_server::serverless::answer(&service, request, limits);
    assert_eq!(response.status(), 500);
}

// L9-F23: an event that is not JSON was handed on as `null`; the host is
// told which it is.
#[test]
fn an_event_that_is_not_json_is_reported_as_one() {
    let service = app(Arc::default()).into_service();
    let deadline = format!("lambda-runtime-deadline-ms: {}\r\n", now_ms() + 30_000);
    let (line, error) = invoke_with("{\"version\":", &deadline, &service);
    assert!(line.contains("/invocation/abc/error"), "{line}");
    assert_eq!(error["errorType"], "InvalidEvent");
}

// L9-F23: no deadline from the host was no deadline at all.
#[test]
fn an_invocation_without_a_deadline_gets_the_longest_there_is() {
    let service = app(Arc::default()).into_service();
    let far = format!("lambda-runtime-deadline-ms: {}\r\n", u64::MAX);
    for headers in ["", far.as_str(), "lambda-runtime-deadline-ms: soon\r\n"] {
        let (_, reply) = invoke_with(&http_event("/whole").to_string(), headers, &service);
        let body = reply["body"].as_str().unwrap();
        assert!(body.contains(">900<") || body.contains(">899<"), "{headers:?}: {body}");
    }
}

// Review M17: the limit was held to the body, and the host's is on the
// reply, which carries it in base64.
#[test]
fn a_reply_the_host_would_refuse_once_encoded_is_a_500() {
    let service = ServerApp::new()
        .route(
            "/image",
            get(|| async {
                rustnative_server::Response::new(bytes::Bytes::from(vec![0xff_u8; 5 * 1024 * 1024]))
            })
            .public(),
        )
        .into_service();
    let (line, reply) = invoke(&http_event("/image"), now_ms() + 30_000, &service);
    assert!(line.contains("/invocation/abc/response"), "{line}");
    assert_eq!(reply["statusCode"], 500);
    assert!(reply.to_string().len() < 6 * 1024 * 1024);
}

/// Sets its flag when it is dropped.
struct Dropped(Arc<AtomicBool>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

// Review M18: a handler that never ends had until the host ended the process.
#[test]
fn a_handler_that_does_not_end_is_answered_before_the_deadline() {
    let stopped = Arc::new(AtomicBool::new(false));
    let handlers = Arc::clone(&stopped);
    let service = ServerApp::new()
        .route(
            "/forever",
            get(move || {
                let held = Dropped(Arc::clone(&handlers));
                async move {
                    let _held = held;
                    std::future::pending::<&'static str>().await
                }
            })
            .public(),
        )
        .into_service();
    let (answered, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        answered.send(invoke(&http_event("/forever"), now_ms() + 300, &service)).unwrap();
    });
    let (line, reply) = answer.recv_timeout(Duration::from_secs(2)).expect("an answer in time");
    assert!(line.contains("/invocation/abc/response"), "{line}");
    assert_eq!(reply["statusCode"], 503);
    assert!(stopped.load(Ordering::SeqCst), "the handler was dropped");
}

// Review M14, M15, L12: the same reading of a head as the splitter's, and
// the same headers on a refusal as the listener's.
#[test]
fn an_event_s_framing_is_read_as_everywhere() {
    let service = ServerApp::new()
        .route(
            "/seen",
            get(|headers: http::HeaderMap| async move {
                let mut names: Vec<_> = headers.keys().map(ToString::to_string).collect();
                names.sort();
                names.join(",")
            })
            .public(),
        )
        .into_service();
    let mut event = http_event("/seen");
    event["headers"] =
        json!({ "accept": "text/html", "connection": "x-hop", "x-hop": "1", "te": "trailers" });
    let (_, reply) = invoke(&event, now_ms() + 30_000, &service);
    assert_eq!(reply["body"], "accept");
    event["headers"] = json!({ "content-length": "3", "transfer-encoding": "chunked" });
    let (_, reply) = invoke(&event, now_ms() + 30_000, &service);
    assert_eq!(reply["statusCode"], 400);
    assert_eq!(reply["headers"]["x-content-type-options"], "nosniff");
}

// L9-F23: the body limit of the listener did not hold here.
#[test]
fn a_request_past_the_body_limit_is_refused() {
    let service = app(Arc::default()).into_service();
    let large = bytes::Bytes::from(vec![b'x'; 1024 * 1024 + 1]);
    let request = http::Request::post("/whole").body(large).unwrap();
    let response = rustnative_server::serverless::answer(&service, request, HostLimits::default());
    assert_eq!(response.status(), 413);
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
}
