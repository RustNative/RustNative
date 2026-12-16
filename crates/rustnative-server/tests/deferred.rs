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
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderValue, Request, StatusCode, header};
use rustnative_server::auth::token::TokenSigner;
use rustnative_server::auth::{Authentication, Principal};
use rustnative_server::config::Secret;
use rustnative_server::deferred::{Limits, MemoryStore};
use rustnative_server::{AppService, Response, Security, ServerApp, State, get, post};

#[derive(Clone)]
struct Counter(Arc<AtomicU32>);

async fn apply(State(counter): State<Counter>) -> (StatusCode, String) {
    let effect = counter.0.fetch_add(1, Ordering::SeqCst) + 1;
    (StatusCode::CREATED, format!("effect {effect}"))
}

async fn slow(State(counter): State<Counter>) -> &'static str {
    counter.0.fetch_add(1, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(800)).await;
    "applied"
}

/// Fails the first time (`503`, the database is down), then applies.
async fn flaky(State(counter): State<Counter>) -> (StatusCode, &'static str) {
    if counter.0.fetch_add(1, Ordering::SeqCst) == 0 {
        (StatusCode::SERVICE_UNAVAILABLE, "down")
    } else {
        (StatusCode::OK, "applied")
    }
}

async fn whose(Principal(user): Principal<String>) -> String {
    format!("{user}'s answer")
}

async fn personal() -> Response {
    let mut response = Response::new(Bytes::from_static(b"a personal page"));
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn shared() -> Response {
    let mut response = Response::new(Bytes::from_static(b"a public page"));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=60"));
    response
}

fn routes(counter: &Counter) -> ServerApp {
    ServerApp::new()
        .state(counter.clone())
        .route("/personal", get(personal).public())
        .route("/shared", get(shared).public())
        .route("/apply", post(apply).csrf_exempt().public())
        .route("/slow", post(slow).csrf_exempt().public())
        .route("/flaky", post(flaky).csrf_exempt().public())
}

fn app(counter: &Counter) -> AppService {
    routes(counter).into_service()
}

fn write(key: &str, cookie: &str) -> Request<Bytes> {
    to("/apply", key, cookie, "")
}

fn to(path: &str, key: &str, cookie: &str, body: &str) -> Request<Bytes> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("idempotency-key", key)
        .header("cookie", cookie)
        .body(Bytes::from(body.to_owned()))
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
    let alice = Request::get("/personal").header("cookie", "user=alice").body(Bytes::new());
    let owner = service.handle(alice.unwrap(), None).await.headers()["x-rn-owner"].clone();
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
    let slow = || to("/slow", "k-1", "", "");
    let cut = tokio::time::timeout(Duration::from_millis(200), service.handle(slow(), None));
    assert!(cut.await.is_err(), "the client left");
    let meanwhile = service.handle(slow(), None).await;
    assert_eq!(meanwhile.status(), StatusCode::CONFLICT);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let after = service.handle(slow(), None).await;
    assert_eq!(after.status(), StatusCode::OK);
    assert_eq!(after.body(), "applied");
    assert_eq!(after.headers()["x-rn-replayed"], "1");
    assert_eq!(counter.0.load(Ordering::SeqCst), 1, "one effect");
}

#[tokio::test]
async fn a_full_record_refuses_new_keys_and_never_forgets_one_inside_its_window() {
    // Review finding 1: the record is bounded per owner, overall, and in
    // bytes, and a full record refuses new writes rather than forgetting a
    // key that may still be replayed.
    let counter = Counter(Arc::default());
    let limits = Limits { keys: 3, keys_per_owner: 2, answer_bytes: 16, answer: 1024 };
    let service =
        routes(&counter).deferred_store(Arc::new(MemoryStore::with_limits(limits))).into_service();
    for key in ["k-1", "k-2"] {
        let status = service.handle(write(key, "user=alice"), None).await.status();
        assert_eq!(status, StatusCode::CREATED);
    }
    // Alice is at her quota: a new key is refused unrun, with a time to retry.
    let full = service.handle(write("k-3", "user=alice"), None).await;
    assert_eq!(full.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(full.headers().contains_key(header::RETRY_AFTER));
    assert_eq!(counter.0.load(Ordering::SeqCst), 2);
    // Bob is not crowded out by Alice, until the whole record is full.
    let status = service.handle(write("k-1", "user=bob"), None).await.status();
    assert_eq!(status, StatusCode::CREATED);
    let full = service.handle(write("k-1", "user=carol"), None).await;
    assert_eq!(full.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(counter.0.load(Ordering::SeqCst), 3);
    // Every key is still known: replays do not run. The answer budget (16
    // bytes, two "effect N" answers) dropped Alice's first answer: its
    // replay is told the write ran, with no answer.
    let first = service.handle(write("k-1", "user=alice"), None).await;
    assert_eq!(first.status(), StatusCode::CONFLICT);
    assert_eq!(first.headers()["x-rn-replayed"], "1");
    let second = service.handle(write("k-2", "user=alice"), None).await;
    assert_eq!(second.body(), "effect 2");
    let bobs = service.handle(write("k-1", "user=bob"), None).await;
    assert_eq!(bobs.body(), "effect 3");
    assert_eq!(counter.0.load(Ordering::SeqCst), 3, "no replay ran");
}

#[tokio::test]
async fn a_key_repeated_with_another_body_is_refused() {
    let counter = Counter(Arc::default());
    let service = app(&counter);
    service.handle(to("/apply", "k-1", "", "pay 10"), None).await;
    let other = service.handle(to("/apply", "k-1", "", "pay 1000"), None).await;
    assert_eq!(other.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let other = service.handle(to("/slow", "k-1", "", "pay 10"), None).await;
    assert_eq!(other.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_write_is_not_answered_from_the_record() {
    // A 5xx is not kept: the write did not commit, and a retry runs it.
    let counter = Counter(Arc::default());
    let service = app(&counter);
    let first = service.handle(to("/flaky", "k-1", "", ""), None).await;
    assert_eq!(first.status(), StatusCode::SERVICE_UNAVAILABLE);
    let retry = service.handle(to("/flaky", "k-1", "", ""), None).await;
    assert_eq!(retry.status(), StatusCode::OK);
    assert_eq!(retry.body(), "applied");
    let replay = service.handle(to("/flaky", "k-1", "", ""), None).await;
    assert_eq!(replay.headers()["x-rn-replayed"], "1");
    assert_eq!(counter.0.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_token_clients_key_is_its_own() {
    // Review finding 5: bearer-token principals have their own owners, so
    // one user presenting another's key gets neither that answer nor a
    // replay from the other's record.
    let signer = TokenSigner::new(Secret::new([4; 32]));
    let ada = signer.issue("\"ada\"", Duration::from_secs(60));
    let bob = signer.issue("\"bob\"", Duration::from_secs(60));
    let service = ServerApp::new()
        .before(Authentication::<String>::sessions().tokens(signer).middleware())
        .route("/whose", post(whose).csrf_exempt().public())
        .into_service();
    let call = |token: &str| {
        Request::builder()
            .method("POST")
            .uri("/whose")
            .header("idempotency-key", "k-1")
            .header("authorization", format!("Bearer {token}"))
            .body(Bytes::new())
            .unwrap()
    };
    let adas = service.handle(call(&ada), None).await;
    assert_eq!(adas.body(), "ada's answer");
    let bobs = service.handle(call(&bob), None).await;
    assert_eq!(bobs.body(), "bob's answer", "not Ada's answer");
    assert!(bobs.headers().get("x-rn-replayed").is_none());
    assert_ne!(adas.headers()["x-rn-owner"], bobs.headers()["x-rn-owner"]);
}

#[tokio::test]
async fn the_owner_is_keyed_and_never_named_on_a_shared_answer() {
    // Review finding 4: the owner is an HMAC under the application's key,
    // and only answers no shared cache keeps carry it.
    let counter = Counter(Arc::default());
    let owner_under = |key: u8| {
        let service = routes(&counter).owner_key(&Secret::new([key; 32])).into_service();
        async move {
            let request =
                Request::get("/personal").header("cookie", "user=alice").body(Bytes::new());
            service.handle(request.unwrap(), None).await.headers()["x-rn-owner"].clone()
        }
    };
    assert_eq!(owner_under(1).await, owner_under(1).await, "stable under one key");
    assert_ne!(owner_under(1).await, owner_under(2).await, "keyed");
    let service = app(&counter);
    let request = Request::get("/shared").header("cookie", "user=alice").body(Bytes::new());
    let public = service.handle(request.unwrap(), None).await;
    assert!(public.headers().get("x-rn-owner").is_none(), "a shareable answer names no owner");
}

#[tokio::test]
async fn a_key_is_not_forgotten_when_many_writes_follow_it() {
    // Review finding 1, with the default record: 5 000 writes after Alice's
    // never make the server forget her key.
    let counter = Counter(Arc::default());
    // No rate limit: 5 000 writes from one test client.
    let service = routes(&counter)
        .security(Security { rate_limit: None, ..Security::default() })
        .into_service();
    service.handle(write("alice-1", "user=alice"), None).await;
    for n in 0..5_000 {
        service.handle(write(&format!("k-{n}"), &format!("user=u{}", n % 50)), None).await;
    }
    let before = counter.0.load(Ordering::SeqCst);
    let replay = service.handle(write("alice-1", "user=alice"), None).await;
    assert_eq!(replay.headers()["x-rn-replayed"], "1");
    assert_eq!(counter.0.load(Ordering::SeqCst), before, "the replay did not run");
}
