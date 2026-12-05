//! Deferred writes (`rustnative_server::deferred`): a write repeating its
//! idempotency key runs once, and a write queued under another owner is
//! refused before it runs (`L7-F6`, `L8-F8`; indicators U30, U33).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use bytes::Bytes;
use http::{Request, StatusCode};
use rustnative_server::{AppService, ServerApp, State, get, post};
use rustnative_web::pwa::Pwa;

#[derive(Clone)]
struct Counter(Arc<AtomicU32>);

async fn apply(State(counter): State<Counter>) -> (StatusCode, String) {
    let effect = counter.0.fetch_add(1, Ordering::SeqCst) + 1;
    (StatusCode::CREATED, format!("effect {effect}"))
}

async fn slow(State(counter): State<Counter>) -> &'static str {
    counter.0.fetch_add(1, Ordering::SeqCst);
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    "applied"
}

async fn page() -> &'static str {
    "a page"
}

fn app(counter: &Counter) -> AppService {
    ServerApp::new()
        .state(counter.clone())
        .route("/", get(page).public())
        .route("/apply", post(apply).csrf_exempt().public())
        .route("/slow", post(slow).csrf_exempt().public())
        .pwa(Pwa::new("Deferred"))
        .into_service()
}

fn write(key: &str, cookie: &str) -> Request<Bytes> {
    Request::builder()
        .method("POST")
        .uri("/apply")
        .header("idempotency-key", key)
        .header("cookie", cookie)
        .body(Bytes::new())
        .unwrap()
}

#[tokio::test]
async fn a_write_whose_answer_was_lost_runs_once_when_it_is_sent_again() {
    // U30: the first attempt ran and its answer never reached the client;
    // the client sends the write again with the same key.
    let counter = Counter(Arc::default());
    let service = app(&counter);
    let first = service.handle(write("k-1", "user=alice"), None).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let again = service.handle(write("k-1", "user=alice"), None).await;
    assert_eq!(counter.0.load(Ordering::SeqCst), 1, "one effect");
    assert_eq!(again.status(), StatusCode::CREATED);
    assert_eq!(again.body(), "effect 1", "the first attempt's answer");
    assert_eq!(again.headers()["x-rn-replayed"], "1");

    // Another key is another write; the same key of another owner too.
    service.handle(write("k-2", "user=alice"), None).await;
    service.handle(write("k-1", "user=bob"), None).await;
    assert_eq!(counter.0.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_write_queued_under_one_owner_never_runs_for_another() {
    // U33: Alice's write was queued; Bob is signed in when it is sent.
    let counter = Counter(Arc::default());
    let service = app(&counter);
    let alice = Request::get("/").header("cookie", "user=alice").body(Bytes::new()).unwrap();
    let owner = service.handle(alice, None).await.headers()["x-rn-owner"].clone();
    let mut queued = write("k-1", "user=bob; __Host-csrf=t");
    queued.headers_mut().insert("x-rn-owner", owner.clone());
    let refused = service.handle(queued, None).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert_eq!(counter.0.load(Ordering::SeqCst), 0, "nothing ran");
    assert_ne!(refused.headers()["x-rn-owner"], owner, "the answer names the owner now");

    // Under Alice it runs; the CSRF cookie does not change the owner.
    let mut sent = write("k-1", "__Host-csrf=u; user=alice");
    sent.headers_mut().insert("x-rn-owner", owner);
    assert_eq!(service.handle(sent, None).await.status(), StatusCode::CREATED);
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_unusable_idempotency_key_is_refused() {
    let counter = Counter(Arc::default());
    let service = app(&counter);
    let long = "k".repeat(200);
    assert_eq!(service.handle(write(&long, ""), None).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(counter.0.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_whose_client_left_is_not_run_again() {
    // The client went away while the write ran (its answer lost): the run
    // goes on, a repeat meanwhile is refused unrun, and a repeat after it
    // gets its answer.
    let counter = Counter(Arc::default());
    let service = app(&counter);
    let slow = || {
        Request::builder()
            .method("POST")
            .uri("/slow")
            .header("idempotency-key", "k-1")
            .body(Bytes::new())
            .unwrap()
    };
    let cut =
        tokio::time::timeout(std::time::Duration::from_millis(200), service.handle(slow(), None));
    assert!(cut.await.is_err(), "the client left");
    let meanwhile = service.handle(slow(), None).await;
    assert_eq!(meanwhile.status(), StatusCode::CONFLICT);
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let after = service.handle(slow(), None).await;
    assert_eq!(after.status(), StatusCode::OK);
    assert_eq!(after.body(), "applied");
    assert_eq!(after.headers()["x-rn-replayed"], "1");
    assert_eq!(counter.0.load(Ordering::SeqCst), 1, "one effect");
}
