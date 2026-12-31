//! After-middleware runs once on every answer, in the order it was added,
//! and with it the session cookie (`L9-F61` to `L9-F63`).

#![cfg(feature = "serve")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderValue, Request, StatusCode};
use rustnative_server::app::{After, Before, Outcome};
use rustnative_server::auth::session::{
    DatabaseEnded, EndedSessions, MemoryEnded, Session, Sessions,
};
use rustnative_server::auth::{Authentication, PRINCIPAL_KEY};
use rustnative_server::config::Secret;
use rustnative_server::db::Db;
use rustnative_server::{
    AppService, RequestContext, Response, Security, ServerApp, ServerError, get, post,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Which middleware ran, the outcome it was told, the status it saw.
type Seen = Arc<Mutex<Vec<(u8, Outcome, u16)>>>;

fn recorder(seen: &Seen, number: u8) -> After {
    let seen = Arc::clone(seen);
    Arc::new(move |request: &RequestContext, response: &mut Response| {
        let outcome = request.outcome().expect("told how it was answered");
        seen.lock().unwrap().push((number, outcome, response.status().as_u16()));
        response.headers_mut().append("x-after", HeaderValue::from(u16::from(number)));
    })
}

async fn panics() -> &'static str {
    assert!(!std::hint::black_box(true), "a handler bug");
    "never"
}

/// What a panic is raised with, whose own drop panics too.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's own drop");
    }
}

async fn bombs() -> &'static str {
    std::panic::panic_any(Bomb)
}

async fn stuck() -> &'static str {
    tokio::time::sleep(Duration::from_secs(30)).await;
    "never"
}

fn app(seen: &Seen, security: Security) -> AppService {
    let refuse: Before =
        Arc::new(|request: &mut RequestContext| match request.header("x-before") {
            Some("refuses") => Err(ServerError::new(StatusCode::IM_A_TEAPOT, "no")),
            Some("bombs") => std::panic::panic_any(Bomb),
            broken => {
                assert_ne!(broken, Some("panics"), "a middleware bug");
                Ok(())
            }
        });
    ServerApp::new()
        .security(security)
        .prefix("/app")
        .version("1")
        .serve_operations_publicly()
        .before(refuse)
        .before(Authentication::<String>::sessions().middleware())
        .after(recorder(seen, 1))
        .after(recorder(seen, 2))
        .route("/page", get(|| async { "page" }).public())
        .route("/bad", get(|| async { Err::<&str, _>(ServerError::bad_request("no")) }).public())
        .route("/mine", get(|| async { "mine" }).signed_in::<String>())
        .route("/write", post(|| async { "written" }).csrf_exempt().public())
        .route("/guarded", post(|| async { "written" }).public())
        .route("/panics", get(panics).public())
        .route("/bombs", get(bombs).public())
        .route("/stuck", get(stuck).public())
        .into_service()
}

fn request(method: &str, path: &str, headers: &[(&str, &str)]) -> Request<Bytes> {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.body(Bytes::new()).unwrap()
}

/// A request, its headers, and the outcome and status it ends with.
type Row<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)], Outcome, u16);

#[tokio::test]
async fn after_middleware_runs_once_on_every_answer() {
    use Outcome::{Answered, Interrupted, Refused, Replayed};

    let seen = Seen::default();
    let limits = || Security { rate_limit: None, body_limit: 64, ..Security::default() };
    let service = app(&seen, limits());
    let asset = rustnative_web::runtime::runtime_url("/app/_rn/");
    let rows: &[Row] = &[
        ("GET", "/app/page", &[], Answered, 200),
        ("HEAD", "/app/page", &[], Answered, 200),
        ("GET", "/app/bad", &[], Answered, 400),
        ("GET", "/app/healthz", &[], Answered, 200),
        ("GET", "/app/readyz", &[], Answered, 200),
        ("GET", "/app/metrics", &[], Answered, 200),
        ("GET", asset.as_str(), &[], Answered, 200),
        ("GET", "/app/nothing", &[], Refused, 404),
        ("GET", "/elsewhere", &[], Refused, 404),
        ("PUT", "/app/page", &[], Refused, 405),
        ("POST", "/app/_fn/x", &[("x-rn-fn-version", "0")], Refused, 409),
        ("GET", "/app/page", &[("x-before", "refuses")], Refused, 418),
        ("GET", "/app/page", &[("x-before", "panics")], Refused, 500),
        ("GET", "/app/page", &[("x-before", "bombs")], Refused, 500),
        ("GET", "/app/mine", &[], Refused, 401),
        ("POST", "/app/guarded", &[], Refused, 403),
        ("POST", "/app/write", &[("x-rn-owner", "another")], Refused, 403),
        ("POST", "/app/write", &[("idempotency-key", "")], Refused, 400),
        ("POST", "/app/write", &[("idempotency-key", "k")], Answered, 200),
        ("POST", "/app/write", &[("idempotency-key", "k")], Replayed, 200),
        ("GET", "/app/panics", &[], Interrupted, 500),
        ("GET", "/app/bombs", &[], Interrupted, 500),
        ("HEAD", asset.as_str(), &[], Answered, 200),
        ("HEAD", "/app/nothing", &[], Refused, 404),
        ("HEAD", "/app/panics", &[], Interrupted, 500),
    ];
    let check = |what: &str, response: &http::HeaderMap, outcome: Outcome, status: u16| {
        let ran = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(ran, [(1, outcome, status), (2, outcome, status)], "{what}");
        let marks: Vec<_> = response.get_all("x-after").iter().collect();
        assert_eq!(marks, ["1", "2"], "{what}");
    };
    for (method, path, headers, outcome, status) in rows {
        let response = service.handle(request(method, path, headers), None).await;
        let what = format!("{method} {path} {headers:?}");
        assert_eq!(response.status().as_u16(), *status, "{what}");
        // Re-review R12: a refused `HEAD` had the error page as its body.
        assert_eq!(response.body().is_empty(), *method == "HEAD", "{what}: its body");
        check(&what, response.headers(), *outcome, *status);
    }

    let large = Request::post("/app/write").body(Bytes::from(vec![b'x'; 65])).unwrap();
    let response = service.handle(large, None).await;
    check("too large", response.headers(), Refused, 413);

    let security = Security { rate_limit: Some((1, Duration::from_secs(60))), ..limits() };
    let limited = app(&seen, security);
    limited.handle(request("GET", "/app/page", &[]), None).await;
    seen.lock().unwrap().clear();
    let response = limited.handle(request("GET", "/app/page", &[]), None).await;
    check("too many", response.headers(), Refused, 429);
}

async fn listen(service: AppService) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(service.serve(listener, std::future::pending()));
    address
}

/// The whole answer to `request`, sent as it is.
async fn raw(address: SocketAddr, request: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let read = stream.read_to_end(&mut answer);
    tokio::time::timeout(Duration::from_secs(10), read).await.expect("an answer").unwrap();
    String::from_utf8(answer).unwrap()
}

// L9-F63: a body that was refused as it was read, and a handler that took
// too long, on the application's own listener: seen once, and counted.
#[tokio::test]
async fn an_answer_the_listener_makes_is_seen_and_counted() {
    let seen = Seen::default();
    let service = app(
        &seen,
        Security {
            rate_limit: None,
            body_limit: 64,
            body_timeout: Duration::from_millis(200),
            handler_timeout: Duration::from_millis(200),
            ..Security::default()
        },
    );
    let address = listen(service).await;
    let head = "Host: test\r\nConnection: close\r\n";
    let rows = [
        (format!("POST /app/write HTTP/1.1\r\n{head}Content-Length: 9\r\n\r\nabc"), 408),
        (
            format!(
                "POST /app/write HTTP/1.1\r\n{head}Content-Length: 65\r\n\r\n{}",
                "x".repeat(65)
            ),
            413,
        ),
        (format!("GET /app/stuck HTTP/1.1\r\n{head}\r\n"), 503),
    ];
    for (request, status) in &rows {
        let answer = raw(address, request).await;
        assert!(answer.starts_with(&format!("HTTP/1.1 {status}")), "{answer}");
        assert_eq!(answer.matches("x-after: ").count(), 2, "{answer}");
        let outcome = if *status == 503 { Outcome::Interrupted } else { Outcome::Refused };
        let ran = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(ran, [(1, outcome, *status), (2, outcome, *status)]);
    }
    let metrics = raw(address, &format!("GET /app/metrics HTTP/1.1\r\n{head}\r\n")).await;
    assert!(metrics.contains("http_requests_total 3\n"), "{metrics}");
}

// Re-review R10: a client that hung up took the deadline with it, so the
// handler ran on without end and after-middleware never saw the request.
#[tokio::test]
async fn a_client_that_hangs_up_does_not_take_the_deadline_with_it() {
    struct Dropped(Arc<AtomicBool>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let seen = Seen::default();
    let started = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let (starts, drops) = (Arc::clone(&started), Arc::clone(&dropped));
    let service = ServerApp::new()
        .security(Security { handler_timeout: Duration::from_millis(400), ..Security::default() })
        .serve_operations_publicly()
        .after(recorder(&seen, 1))
        .route(
            "/stuck",
            get(move || {
                let (starts, held) = (Arc::clone(&starts), Dropped(Arc::clone(&drops)));
                async move {
                    let _held = held;
                    starts.notify_one();
                    stuck().await
                }
            })
            .public(),
        )
        .into_service();
    let address = listen(service.clone()).await;
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream.write_all(b"GET /stuck HTTP/1.1\r\nHost: test\r\n\r\n").await.unwrap();
    started.notified().await;
    drop(stream);
    for _ in 0..100 {
        if !seen.lock().unwrap().is_empty() && dropped.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(dropped.load(Ordering::SeqCst), "the handler runs on after its deadline");
    assert_eq!(*seen.lock().unwrap(), [(1, Outcome::Interrupted, 503)]);
    // Re-review 2, S4: it was in no metric. It is counted just after
    // after-middleware has seen it.
    let mut metrics = String::new();
    for _ in 0..100 {
        let answer = service.handle(request("GET", "/metrics", &[]), None).await;
        metrics = String::from_utf8(answer.body().to_vec()).unwrap();
        if !metrics.contains("http_server_errors_total 0\n") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(metrics.contains("http_server_errors_total 1\n"), "not counted: {metrics}");
}

// Re-review 2, S4: `serve` waited for connections only, so it cut off the
// handler of a client that had gone away.
#[tokio::test]
async fn shutting_down_waits_for_a_handler_whose_client_has_left() {
    let started = Arc::new(tokio::sync::Notify::new());
    let finished = Arc::new(AtomicBool::new(false));
    let (begin, done) = (Arc::clone(&started), Arc::clone(&finished));
    let service = ServerApp::new()
        .route(
            "/work",
            get(move || {
                let (begin, done) = (Arc::clone(&begin), Arc::clone(&done));
                async move {
                    begin.notify_one();
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    done.store(true, Ordering::SeqCst);
                    "done"
                }
            })
            .public(),
        )
        .into_service();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let served = tokio::spawn(service.serve(listener, async move {
        stopped.await.unwrap();
    }));
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream.write_all(b"GET /work HTTP/1.1\r\nHost: test\r\n\r\n").await.unwrap();
    started.notified().await;
    drop(stream);
    // The listener sees that the client has left.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!finished.load(Ordering::SeqCst), "still at work");
    stop.send(()).unwrap();
    served.await.unwrap().unwrap();
    assert!(finished.load(Ordering::SeqCst), "cut off with its client gone");
}

// Re-review 2, S1: a write that ran out of time may have had its effect.
#[tokio::test]
async fn a_write_that_ran_out_of_time_is_repeated_as_interrupted() {
    let service = ServerApp::new()
        .security(Security { handler_timeout: Duration::from_millis(200), ..Security::default() })
        .route("/stall", post(stuck).csrf_exempt().public())
        .into_service();
    let address = listen(service).await;
    let write = "POST /stall HTTP/1.1\r\nHost: test\r\nConnection: close\r\nIdempotency-Key: k\r\nContent-Length: 0\r\n\r\n";
    let first = raw(address, write).await;
    assert!(first.starts_with("HTTP/1.1 503"), "{first}");
    // The key is settled when the cancelled handler is dropped, a moment
    // after the answer.
    let mut again = raw(address, write).await;
    for _ in 0..50 {
        if !again.contains("retry-after: ") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        again = raw(address, write).await;
    }
    assert!(again.starts_with("HTTP/1.1 409"), "{again}");
    assert!(again.contains("x-rn-first-status: interrupted\r\n"), "{again}");
}

#[tokio::test]
async fn a_refusal_stays_one_and_a_success_may_become_an_error() {
    let to = |status: StatusCode| -> After {
        Arc::new(move |_: &RequestContext, response: &mut Response| {
            *response.status_mut() = status;
        })
    };
    let answered = |after: After, path: &'static str| async move {
        let service = ServerApp::new()
            .after(after)
            .route("/", get(|| async { "ok" }).public())
            .into_service();
        service.handle(request("GET", path, &[]), None).await.status()
    };
    assert_eq!(answered(to(StatusCode::OK), "/nothing").await, StatusCode::NOT_FOUND);
    assert_eq!(answered(to(StatusCode::FOUND), "/nothing").await, StatusCode::NOT_FOUND);
    assert_eq!(answered(to(StatusCode::GONE), "/nothing").await, StatusCode::GONE);
    assert_eq!(answered(to(StatusCode::BAD_GATEWAY), "/").await, StatusCode::BAD_GATEWAY);

    let broken: After = Arc::new(|_: &RequestContext, _: &mut Response| {
        assert!(!std::hint::black_box(true), "a middleware bug");
    });
    assert_eq!(answered(broken, "/").await, StatusCode::INTERNAL_SERVER_ERROR);
}

/// What the session half of these tests serves. `x-end` ends the session
/// before the handler, as a check of a disabled account does.
/// `/in-then-late` runs on for as long as `held` is locked.
fn with_sessions(sessions: Sessions, held: &Arc<tokio::sync::Mutex<()>>) -> AppService {
    let (before, after) = sessions.middleware();
    let end: Before = Arc::new(|request: &mut RequestContext| {
        if request.header("x-end").is_some() {
            drop(request.value::<Session>().expect("a session").clear());
        }
        Ok(())
    });
    let held = Arc::clone(held);
    ServerApp::new()
        .security(Security {
            rate_limit: None,
            handler_timeout: Duration::from_millis(200),
            ..Security::default()
        })
        .before(before)
        .after(after)
        .before(end)
        .before(Authentication::<String>::sessions().middleware())
        .route(
            "/in",
            get(|session: Session| async move {
                session.set(PRINCIPAL_KEY, &"Ada");
                "in"
            })
            .public(),
        )
        .route("/mine", get(|| async { "mine" }).signed_in::<String>())
        .route("/admin", get(|| async { "admin" }).signed_in::<u8>())
        .route(
            "/in-then-panics",
            get(|session: Session| async move {
                session.set(PRINCIPAL_KEY, &"Ada");
                panics().await
            })
            .public(),
        )
        .route(
            "/in-then-late",
            get(move |session: Session| {
                let held = Arc::clone(&held);
                async move {
                    session.set(PRINCIPAL_KEY, &"Ada");
                    // Holds its thread, so no cancellation stops it; and says
                    // so to the runtime, or it may hold the one that keeps
                    // the time, and no deadline passes until it is done.
                    tokio::task::block_in_place(|| drop(held.blocking_lock()));
                    session.set("more", &1);
                    "late"
                }
            })
            .public(),
        )
        .into_service()
}

fn sessions(key: u8) -> Sessions {
    Sessions::new(&Secret::new([key; 32]), Duration::from_secs(3600))
}

/// The session cookie an answer sets: `Some("")` where it removes it.
fn cookie(response: &http::Response<Bytes>) -> Option<String> {
    let cookies = response.headers().get_all("set-cookie").iter();
    let own = cookies.filter_map(|value| value.to_str().unwrap().strip_prefix("__Host-session="));
    own.map(|value| value.split(';').next().unwrap().to_owned()).next_back()
}

// L9-F61, L9-F62
#[tokio::test]
async fn a_refusal_or_a_crash_carries_what_was_done_before_the_handler() {
    let held = Arc::default();
    let service = with_sessions(sessions(1), &held);
    let signed_in = service.handle(request("GET", "/in", &[]), None).await;
    let sealed = format!("__Host-session={}", cookie(&signed_in).expect("signed in"));

    // A dead session's cookie stayed in the browser after the 401, and after
    // a crash.
    let ended = [("cookie", sealed.as_str()), ("x-end", "1")];
    for (path, status) in [("/mine", 401), ("/in-then-panics", 500)] {
        let response = service.handle(request("GET", path, &ended), None).await;
        assert_eq!(response.status().as_u16(), status, "{path}");
        assert_eq!(cookie(&response).as_deref(), Some(""), "{path}: the cookie is removed");
    }

    // What the handler did before it crashed is not kept.
    let crashed = service.handle(request("GET", "/in-then-panics", &[]), None).await;
    assert_eq!(crashed.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(cookie(&crashed), None, "nobody is signed in by a 500");

    // A session under the previous key was sealed anew, and that was lost
    // when the request was then refused.
    let signed_in = service.handle(request("GET", "/in", &[]), None).await;
    let sealed = format!("__Host-session={}", cookie(&signed_in).expect("signed in"));
    let rotated = sessions(2).with_previous_keys(&[Secret::new([1; 32])]);
    let service = with_sessions(rotated, &held);
    let refused =
        service.handle(request("GET", "/admin", &[("cookie", sealed.as_str())]), None).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    let resealed = cookie(&refused).expect("sealed anew");
    assert!(!resealed.is_empty() && !sealed.ends_with(&resealed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handler_that_runs_on_after_its_503_signs_no_one_in() {
    let held = Arc::default();
    let address = listen(with_sessions(sessions(1), &held)).await;
    let running = held.lock().await;
    let answer =
        raw(address, "GET /in-then-late HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n").await;
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    assert!(!answer.contains("__Host-session="), "{answer}");
    drop(running);
}

// U48's `RequestContext::route`, for an answer made in the handler's place.
#[tokio::test]
async fn after_middleware_is_told_which_route_answered() {
    let routes = Arc::new(Mutex::new(Vec::new()));
    let saw = Arc::clone(&routes);
    let service = ServerApp::new()
        .after(Arc::new(move |request: &RequestContext, _: &mut Response| {
            saw.lock().unwrap().push(request.route().to_owned());
        }))
        .route("/item/:id", get(|| async { "item" }).public())
        .route("/panics/:id", get(panics).public())
        .into_service();
    for (path, route) in [("/item/7", "/item/:id"), ("/panics/7", "/panics/:id"), ("/no/7", "")] {
        service.handle(request("GET", path, &[]), None).await;
        assert_eq!(std::mem::take(&mut *routes.lock().unwrap()), [route], "{path}");
    }
}

/// A store of ended sessions that can be made to fail.
#[derive(Default)]
struct Failing {
    ended: MemoryEnded,
    reads: AtomicBool,
    writes: AtomicBool,
}

#[async_trait::async_trait]
impl EndedSessions for Failing {
    async fn end(&self, key: &str, until: u64) -> Result<(), ServerError> {
        if self.writes.load(Ordering::SeqCst) {
            return Err(ServerError::internal("down"));
        }
        self.ended.end(key, until).await
    }

    fn has_ended(&self, key: &str) -> Result<bool, ServerError> {
        if self.reads.load(Ordering::SeqCst) {
            return Err(ServerError::internal("down"));
        }
        self.ended.has_ended(key)
    }
}

/// Writes that sign in and out, and how often signing out ran.
fn with_failing(store: &Arc<Failing>) -> (AppService, Arc<AtomicU32>) {
    signs_in_and_out(Arc::clone(store) as _)
}

fn signs_in_and_out(store: Arc<dyn EndedSessions>) -> (AppService, Arc<AtomicU32>) {
    let (before, after) = sessions(1).with_ended(store).middleware();
    let ran = Arc::new(AtomicU32::new(0));
    let runs = Arc::clone(&ran);
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .before(Authentication::<String>::sessions().middleware())
        .route(
            "/in",
            post(|session: Session| async move {
                session.sign_in(&"Ada");
                "in"
            })
            .csrf_exempt()
            .public(),
        )
        .route(
            "/out",
            post(move |session: Session| {
                runs.fetch_add(1, Ordering::SeqCst);
                async move {
                    session.clear();
                    "out"
                }
            })
            .csrf_exempt()
            .public(),
        )
        .route("/mine", get(|| async { "mine" }).signed_in::<String>())
        .into_service();
    (service, ran)
}

// Re-review R4: the write's success was recorded before the session was
// ended, so a retry was told of a sign-out that had failed.
#[tokio::test]
async fn a_repeated_write_is_never_told_of_a_success_that_did_not_hold() {
    let store = Arc::new(Failing::default());
    let (service, ran) = with_failing(&store);
    let send = |path: &'static str, key: &'static str, sealed: String| {
        let headers = [("idempotency-key", key), ("cookie", sealed.as_str())];
        let request = request("POST", path, &headers);
        let service = service.clone();
        async move { service.handle(request, None).await }
    };
    let signed_in = send("/in", "in", String::new()).await;
    assert_eq!(signed_in.status(), StatusCode::OK);
    let sealed = format!("__Host-session={}", cookie(&signed_in).expect("signed in"));
    // Its cookie is not repeated, so neither is its success.
    let again = send("/in", "in", String::new()).await;
    assert_eq!(again.status(), StatusCode::CONFLICT, "a sign-in without its cookie");
    assert_eq!(again.headers()["x-rn-replayed"], "1");
    assert_eq!(again.headers()["x-rn-first-status"], "200");

    store.writes.store(true, Ordering::SeqCst);
    let failed = send("/out", "out", sealed.clone()).await;
    assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(cookie(&failed), None, "still signed in, and the browser still says so");
    // Named "nobody", the service worker would drop her pages and her calls.
    assert!(signed_in.headers().contains_key("x-rn-owner"));
    assert!(!failed.headers().contains_key("x-rn-owner"), "it is not known who is there");
    store.writes.store(false, Ordering::SeqCst);
    let retry = send("/out", "out", sealed.clone()).await;
    assert_eq!(retry.status(), StatusCode::CONFLICT, "told of a sign-out that did not hold");
    assert_eq!(retry.headers()["x-rn-replayed"], "1");
    assert_eq!(retry.headers()["x-rn-first-status"], "500");
    assert_eq!(ran.load(Ordering::SeqCst), 1, "the write ran once");

    let out = send("/out", "out again", sealed.clone()).await;
    assert_eq!(out.status(), StatusCode::OK);
    assert_eq!(cookie(&out).as_deref(), Some(""));
    let copy = service.handle(request("GET", "/mine", &[("cookie", sealed.as_str())]), None).await;
    assert_eq!(copy.status(), StatusCode::UNAUTHORIZED);
}

// Re-review R9: with the store down everyone was answered as signed out,
// and a page that changed the session took their cookie away.
#[tokio::test]
async fn a_session_that_cannot_be_checked_is_an_error_not_a_sign_out() {
    let store = Arc::new(Failing::default());
    let (service, _) = with_failing(&store);
    let signed_in = service.handle(request("POST", "/in", &[]), None).await;
    let sealed = format!("__Host-session={}", cookie(&signed_in).expect("signed in"));
    store.reads.store(true, Ordering::SeqCst);
    for (method, path) in [("GET", "/mine"), ("POST", "/in")] {
        let response =
            service.handle(request(method, path, &[("cookie", sealed.as_str())]), None).await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR, "{path}");
        assert_eq!(cookie(&response), None, "{path}: the cookie stays");
    }
    store.reads.store(false, Ordering::SeqCst);
    let back = service.handle(request("GET", "/mine", &[("cookie", sealed.as_str())]), None).await;
    assert_eq!(back.status(), StatusCode::OK);
}

// L9-F40: a sign-out waited for the database's writer on the runtime's
// thread, and every other request of that thread with it.
#[tokio::test]
async fn a_sign_out_that_waits_to_write_holds_up_no_other_request() {
    let db = Db::memory("after-sign-out-waits", 2).unwrap();
    let (service, _) = signs_in_and_out(Arc::new(DatabaseEnded::new(db.clone()).unwrap()));
    let signed_in = service.handle(request("POST", "/in", &[]), None).await;
    let sealed = format!("__Host-session={}", cookie(&signed_in).expect("signed in"));
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (say, holds) = std::sync::mpsc::channel();
    let writes = db.clone();
    let holder = std::thread::spawn(move || {
        let _held = writes.blocking_writer().unwrap();
        say.send(()).unwrap();
        released.recv().unwrap_err();
    });
    holds.recv().unwrap();
    let signs_out = {
        let (service, sealed) = (service.clone(), sealed.clone());
        tokio::spawn(async move {
            service.handle(request("POST", "/out", &[("cookie", sealed.as_str())]), None).await
        })
    };
    while db.writers_waiting() == 0 {
        assert!(!signs_out.is_finished(), "it did not wait for the writer");
        tokio::task::yield_now().await;
    }
    let other = service.handle(request("GET", "/mine", &[("cookie", sealed.as_str())]), None).await;
    assert_eq!(other.status(), StatusCode::OK, "answered meanwhile, and still signed in");
    drop(release);
    holder.join().unwrap();
    let out = signs_out.await.unwrap();
    assert_eq!(out.status(), StatusCode::OK);
    assert_eq!(cookie(&out).as_deref(), Some(""));
    let copy = service.handle(request("GET", "/mine", &[("cookie", sealed.as_str())]), None).await;
    assert_eq!(copy.status(), StatusCode::UNAUTHORIZED);
}
