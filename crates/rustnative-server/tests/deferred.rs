//! Deferred writes (`rustnative_server::deferred`): a write repeating its
//! idempotency key runs once, and a write queued under another owner is
//! refused before it runs (`L7-F6`, `L8-F8`; indicators U30, U33).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderValue, Request, StatusCode, header};
use rustnative_core::{Component, Event, Node};
use rustnative_server::app::{After, Outcome};
use rustnative_server::auth::session::{Session, Sessions};
use rustnative_server::auth::token::TokenSigner;
use rustnative_server::auth::{Authentication, PRINCIPAL_KEY, Principal};
use rustnative_server::config::Secret;
use rustnative_server::deferred::{Limits, MemoryStore};
use rustnative_server::{
    AppService, IntoResponse, Json, Path, Redirect, RequestContext, Response, Security, ServerApp,
    State, get, post,
};
use rustnative_web::{Head, Page};
use tokio::sync::Notify;

#[derive(Clone)]
struct Counter(Arc<AtomicU32>);

async fn apply(State(counter): State<Counter>) -> (StatusCode, String) {
    let effect = counter.0.fetch_add(1, Ordering::SeqCst) + 1;
    (StatusCode::CREATED, format!("effect {effect}"))
}

/// Between a test and the first run of `/held`.
#[derive(Clone, Default)]
struct Gate {
    began: Arc<Notify>,
    open: Arc<Notify>,
}

/// With `/held`, whose first run says when it began and answers `first` only
/// once the test opens the gate; later runs answer "ran again" at once.
fn holding(counter: &Counter, gate: &Gate, first: StatusCode) -> AppService {
    let (runs, gate) = (counter.clone(), gate.clone());
    let held = move || {
        let (runs, gate) = (runs.clone(), gate.clone());
        async move {
            if runs.0.fetch_add(1, Ordering::SeqCst) > 0 {
                return (StatusCode::OK, "ran again");
            }
            gate.began.notify_one();
            gate.open.notified().await;
            (first, "the first run")
        }
    };
    unlimited(counter).route("/held", post(held).csrf_exempt().public()).into_service()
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
async fn every_cookie_of_every_line_tells_one_owner_from_another() {
    let service = app(&Counter(Arc::default()));
    let owner = async |lines: &[&[u8]]| {
        let request = lines.iter().fold(Request::get("/personal"), |request, line| {
            request.header("cookie", HeaderValue::from_bytes(line).unwrap())
        });
        let answer = service.handle(request.body(Bytes::new()).unwrap(), None).await;
        answer.headers()["x-rn-owner"].clone()
    };
    let alice = owner(&[b"theme=dark; user=alice"]).await;
    // HTTP/2 may give each cookie its own line, in any order.
    assert_eq!(owner(&[b"theme=dark", b"user=alice"]).await, alice);
    assert_eq!(owner(&[b"user=alice", b"__Host-csrf=t", b"theme=dark"]).await, alice);
    assert_ne!(owner(&[b"theme=dark", b"user=bob"]).await, alice);
    // Bytes that are no text tell people apart as others do.
    assert_ne!(owner(&[b"a=\xff; user=alice"]).await, owner(&[b"a=\xff; user=bob"]).await);
    assert_ne!(owner(&[b"user=\xc3\xa9"]).await, owner(&[b"user=\xc3\xa8"]).await);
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
    let (counter, gate) = (Counter(Arc::default()), Gate::default());
    let service = holding(&counter, &gate, StatusCode::OK);
    let held = || to("/held", "k-1", "", "");
    // Dropped, as a client that leaves drops it, once the run has begun.
    tokio::select! {
        early = service.handle(held(), None) => panic!("answered early: {early:?}"),
        () = gate.began.notified() => {}
    }
    let meanwhile = service.handle(held(), None).await;
    assert_eq!(meanwhile.status(), StatusCode::CONFLICT);
    // Not an answer: the client keeps the write and tries again.
    assert!(meanwhile.headers().contains_key(header::RETRY_AFTER));
    for header in ["x-rn-replayed", "x-rn-first-status"] {
        assert!(!meanwhile.headers().contains_key(header), "{header}: there is no first answer");
    }
    gate.open.notify_one();
    // Nobody is told when the run ends: ask until it has.
    let mut after = service.handle(held(), None).await;
    while after.headers().contains_key(header::RETRY_AFTER) {
        tokio::time::sleep(Duration::from_millis(20)).await;
        after = service.handle(held(), None).await;
    }
    assert_eq!(after.status(), StatusCode::OK);
    assert_eq!(after.body(), "the first run");
    assert_eq!(after.headers()["x-rn-replayed"], "1");
    assert_eq!(counter.0.load(Ordering::SeqCst), 1, "one effect");
}

/// A service with no rate limit: these tests send thousands of writes
/// from one test client.
fn unlimited(counter: &Counter) -> ServerApp {
    routes(counter).security(Security { rate_limit: None, ..Security::default() })
}

fn peer(address: [u8; 4]) -> SocketAddr {
    SocketAddr::from((address, 4000))
}

#[tokio::test]
async fn a_signed_in_person_past_a_thousand_writes_still_has_each_run() {
    // Re-review R1: a busy person (autosave, chat) makes more than a
    // thousand writes inside the window; every live one runs, and the
    // first can still be replayed.
    let signer = TokenSigner::new(Secret::new([4; 32]));
    let ada = signer.issue("\"ada\"", Duration::from_secs(600));
    let counter = Counter(Arc::default());
    let service = unlimited(&counter)
        .before(Authentication::<String>::sessions().tokens(signer).middleware())
        .into_service();
    let call = |key: &str| {
        let mut request = write(key, "");
        request.headers_mut().insert("authorization", format!("Bearer {ada}").parse().unwrap());
        request
    };
    for n in 0..1_500 {
        let answer = service.handle(call(&format!("k-{n}")), Some(peer([10, 0, 0, 1]))).await;
        assert_eq!(answer.status(), StatusCode::CREATED, "write {n} ran");
    }
    let replay = service.handle(call("k-0"), Some(peer([10, 0, 0, 1]))).await;
    assert_eq!(replay.headers()["x-rn-replayed"], "1");
    assert_eq!(counter.0.load(Ordering::SeqCst), 1_500);
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Clerk {
    may: std::collections::HashSet<String>,
}

// The owner was made of the person as read from the token and written again:
// a set comes in another order each time, so each request was somebody else's.
#[tokio::test]
async fn a_person_with_a_set_of_rights_is_one_owner_by_a_token() {
    let signer = TokenSigner::new(Secret::new([4; 32]));
    let clerk = Clerk { may: (0..8).map(|n| format!("right {n}")).collect() };
    let token = signer.issue(serde_json::to_string(&clerk).unwrap(), Duration::from_secs(600));
    let counter = Counter(Arc::default());
    let service = unlimited(&counter)
        .before(Authentication::<Clerk>::sessions().tokens(signer).middleware())
        .into_service();
    for _ in 0..5 {
        let mut request = write("one", "");
        request.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        service.handle(request, Some(peer([10, 0, 0, 1]))).await;
    }
    assert_eq!(counter.0.load(Ordering::SeqCst), 1, "the same write ran again");
}

#[tokio::test]
async fn one_anonymous_client_cannot_stop_another_writing() {
    // Re-review R1: everyone not signed in shares one owner; a client
    // flooding it does not refuse another's writes.
    let counter = Counter(Arc::default());
    let service = unlimited(&counter).into_service();
    for n in 0..1_200 {
        service.handle(write(&format!("flood-{n}"), ""), Some(peer([10, 0, 0, 1]))).await;
    }
    let other = service.handle(write("mine", ""), Some(peer([10, 0, 0, 2]))).await;
    assert_eq!(other.status(), StatusCode::CREATED, "the other client's write ran");
    let replay = service.handle(write("mine", ""), Some(peer([10, 0, 0, 2]))).await;
    assert_eq!(replay.headers()["x-rn-replayed"], "1");
    assert_eq!(counter.0.load(Ordering::SeqCst), 1_201);
}

#[tokio::test]
async fn a_full_record_forgets_the_flooding_clients_keys_not_anothers() {
    // Re-review R1: a client rotating a cookie (a new owner each request)
    // fills a small record; the live write of another client still runs,
    // its key is the one kept, and the flood's oldest keys are forgotten
    // (counted, and named on the answers that made room).
    let counter = Counter(Arc::default());
    let store = Arc::new(MemoryStore::with_limits(Limits {
        keys: 20,
        answer_bytes: 1 << 20,
        answer: 1024,
    }));
    let service = unlimited(&counter).deferred_store(Arc::clone(&store) as _).into_service();
    for n in 0..10 {
        service
            .handle(write(&format!("f-{n}"), &format!("junk={n}")), Some(peer([10, 0, 0, 1])))
            .await;
    }
    let mine = service.handle(write("mine", "user=bea"), Some(peer([10, 0, 0, 2]))).await;
    assert_eq!(mine.status(), StatusCode::CREATED);
    let mut forgot = 0;
    for n in 10..200 {
        let answer = service
            .handle(write(&format!("f-{n}"), &format!("junk={n}")), Some(peer([10, 0, 0, 1])))
            .await;
        assert_eq!(answer.status(), StatusCode::CREATED, "the flood is not refused either");
        forgot += usize::from(answer.headers().contains_key("x-rn-dedupe-forgot"));
    }
    let late = service.handle(write("late", "user=cy"), Some(peer([10, 0, 0, 3]))).await;
    assert_eq!(late.status(), StatusCode::CREATED, "a live write runs on a full record");
    let replay = service.handle(write("mine", "user=bea"), Some(peer([10, 0, 0, 2]))).await;
    assert_eq!(replay.headers()["x-rn-replayed"], "1", "the other client's key was kept");
    assert_eq!(store.stats().keys, 20);
    assert_eq!(store.stats().forgotten, 182);
    assert_eq!(forgot, 181, "the answers that made room say so");
    assert_eq!(counter.0.load(Ordering::SeqCst), 202);
}

#[tokio::test]
async fn a_key_repeated_with_another_body_is_refused() {
    let counter = Counter(Arc::default());
    let service = app(&counter);
    service.handle(to("/apply", "k-1", "", "pay 10"), None).await;
    let other = service.handle(to("/apply", "k-1", "", "pay 1000"), None).await;
    assert_eq!(other.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let other = service.handle(to("/flaky", "k-1", "", "pay 10"), None).await;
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

/// Answers as `kind` says: a status, then `-cookie`, `-large` (too large to
/// keep), `-panics`, or `-made500` and the like, which `made` acts on.
async fn answers(State(counter): State<Counter>, Path(kind): Path<String>) -> Response {
    counter.0.fetch_add(1, Ordering::SeqCst);
    let (status, how) = kind.split_once('-').unwrap_or((kind.as_str(), ""));
    assert_ne!(how, "panics", "a handler bug");
    let body = if how == "large" { "x".repeat(70_000) } else { "the answer".to_owned() };
    let mut response = Response::new(Bytes::from(body));
    *response.status_mut() = status.parse().unwrap();
    if how == "cookie" {
        response.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_static("a=b"));
    }
    response
}

fn answering(counter: &Counter) -> AppService {
    let made: After = Arc::new(|request: &RequestContext, response: &mut Response| {
        let status =
            request.path().split_once("-made").map(|(_, status)| status.parse::<StatusCode>());
        if let (Some(status), Some(Outcome::Answered)) = (status, request.outcome()) {
            *response.status_mut() = status.unwrap();
        }
    });
    routes(counter)
        .after(made)
        .route("/answers/:kind", post(answers).csrf_exempt().public())
        .into_service()
}

// Re-review 2, S1: one `409` stood for a success, a refusal and a failure,
// and a client took all three for a success. This is the table in
// `docs/server.md`, row by row.
#[tokio::test]
async fn a_repeat_gets_the_first_answer_or_its_status() {
    const WHOLE: Option<&str> = Some("the answer");
    // What the first attempt gets, and then what a repeat is told, gets, and
    // reads (`None`: some text for people).
    let rows = [
        ("200", 200, "200", 200, WHOLE),
        ("200-cookie", 200, "200", 409, None),
        ("200-large", 200, "200", 409, None),
        ("303", 303, "303", 409, None),
        ("422", 422, "422", 422, WHOLE),
        ("422-cookie", 422, "422", 422, WHOLE),
        ("422-large", 422, "422", 409, None),
        ("409", 409, "409", 409, WHOLE),
        ("409-large", 409, "409", 409, Some("")),
        ("200-made500", 500, "500", 409, None),
        ("200-made403", 403, "403", 403, WHOLE),
        ("200-made429", 429, "429", 429, WHOLE),
        ("200-panics", 500, "interrupted", 409, None),
    ];
    for (kind, first, told, status, body) in rows {
        let counter = Counter(Arc::default());
        let service = answering(&counter);
        let send = || service.handle(to(&format!("/answers/{kind}"), "k-1", "", ""), None);
        assert_eq!(send().await.status().as_u16(), first, "{kind}: the first answer");
        // The same however often it is asked.
        for _ in 0..2 {
            let repeat = send().await;
            assert_eq!(repeat.status().as_u16(), status, "{kind}: what a repeat gets");
            let headers = repeat.headers();
            assert_eq!(headers["x-rn-replayed"], "1", "{kind}");
            assert_eq!(headers["x-rn-first-status"], told, "{kind}: what a repeat is told");
            assert!(!headers.contains_key(header::SET_COOKIE), "{kind}: no cookie");
            assert!(!headers.contains_key(header::RETRY_AFTER), "{kind}: it is an answer");
            match body {
                Some(body) => assert_eq!(repeat.body(), body, "{kind}: what a repeat reads"),
                None => assert!(!repeat.body().is_empty(), "{kind}: what a person reads"),
            }
        }
        assert_eq!(counter.0.load(Ordering::SeqCst), 1, "{kind}: it ran once");
    }
}

// Re-review 2, S1: a kept `429` was all that a client which waits and repeats
// ever got, so the writes queued behind it never left.
#[tokio::test]
async fn a_write_told_to_come_back_later_runs_when_it_does() {
    for kind in ["408", "425", "429", "503"] {
        let counter = Counter(Arc::default());
        let service = answering(&counter);
        for ran in 1..=2 {
            let answer = service.handle(to(&format!("/answers/{kind}"), "k", "", ""), None).await;
            assert_eq!(answer.status().as_str(), kind);
            assert!(!answer.headers().contains_key("x-rn-replayed"), "{kind}: a new answer");
            assert_eq!(counter.0.load(Ordering::SeqCst), ran, "{kind}: it runs again");
        }
    }
}

/// A component with a bug: it cannot be made.
enum Broken {}

impl Component for Broken {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        panic!("a bug in a page")
    }
    fn props(&self) -> &() {
        match *self {}
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        match *self {}
    }
    fn update(&mut self, _: Event) {}
}

// Re-review 3, T2: the handler was done, the crate could make no response of
// what it returned, and the `500` for that released the key: each retry
// committed again.
#[tokio::test]
async fn a_write_whose_answer_could_not_be_made_does_not_run_again() {
    async fn json(State(counter): State<Counter>) -> impl IntoResponse {
        counter.0.fetch_add(1, Ordering::SeqCst);
        // A JSON object's keys are strings.
        (StatusCode::CREATED, Json(BTreeMap::from([((1, 2), 3)])))
    }
    async fn redirect(State(counter): State<Counter>) -> Redirect {
        counter.0.fetch_add(1, Ordering::SeqCst);
        Redirect::see_other("//elsewhere.example")
    }
    async fn page(State(counter): State<Counter>) -> Page {
        counter.0.fetch_add(1, Ordering::SeqCst);
        Page::new::<Broken>(Head::new("Broken", "A page that does not render."), ())
    }
    for kind in ["json", "redirect", "page"] {
        let counter = Counter(Arc::default());
        let service = routes(&counter)
            .route("/json", post(json).csrf_exempt().public())
            .route("/redirect", post(redirect).csrf_exempt().public())
            .route("/page", post(page).csrf_exempt().public())
            .into_service();
        let send = || service.handle(to(&format!("/{kind}"), "k-1", "", ""), None);
        let first = send().await;
        assert_eq!(first.status(), StatusCode::INTERNAL_SERVER_ERROR, "{kind}: the first answer");
        assert!(!first.headers().contains_key("x-rn-replayed"), "{kind}: it is not a repeat");
        let repeat = send().await;
        assert_eq!(repeat.status().as_u16(), 409, "{kind}: what a repeat gets");
        assert_eq!(repeat.headers()["x-rn-replayed"], "1", "{kind}");
        assert_eq!(repeat.headers()["x-rn-first-status"], "500", "{kind}");
        assert_eq!(counter.0.load(Ordering::SeqCst), 1, "{kind}: it ran once");
    }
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
async fn a_write_made_signed_out_never_runs_for_who_is_signed_in() {
    // The review of dafe2165: two processes share a session, and one signs in.
    let signer = TokenSigner::new(Secret::new([4; 32]));
    let token = format!("Bearer {}", signer.issue("\"ada\"", Duration::from_secs(60)));
    let sessions = Sessions::new(&Secret::new([5; 32]), Duration::from_secs(60));
    let (before, after) = sessions.middleware();
    let counter = Counter(Arc::default());
    let sign_in = |session: Session| async move {
        session.set(PRINCIPAL_KEY, &"ada");
        "signed in"
    };
    let service = routes(&counter)
        .before(before)
        .after(after)
        .before(Authentication::<String>::sessions().tokens(signer).middleware())
        .route("/sign-in", post(sign_in).csrf_exempt().public())
        .into_service();
    let signed_in = service.handle(to("/sign-in", "k-0", "", ""), None).await;
    let cookie = signed_in.headers()["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let send = |key: &str, cookie: &str, token: Option<&str>, says_so: bool| {
        let mut write = write(key, cookie);
        if let Some(token) = token {
            write.headers_mut().insert("authorization", token.parse().unwrap());
        }
        if says_so {
            write.headers_mut().insert("x-rn-signed-out", HeaderValue::from_static("1"));
        }
        service.handle(write, None)
    };
    for (cookie, token) in [(cookie.as_str(), None), ("", Some(token.as_str()))] {
        let refused = send("k-1", cookie, token, true).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{token:?}");
        assert!(refused.headers().contains_key("x-rn-owner"), "it names the owner now");
    }
    assert_eq!(counter.0.load(Ordering::SeqCst), 0, "nothing ran");

    assert_eq!(send("k-1", "", None, true).await.status(), StatusCode::CREATED, "no one is");
    // A client of your own that says nothing is taken at its session.
    assert_eq!(send("k-1", &cookie, None, false).await.status(), StatusCode::CREATED);
    assert_eq!(counter.0.load(Ordering::SeqCst), 2);

    // Without sessions or tokens the server cannot tell who is signed in.
    let mut unknown = write("k-3", "user=ada");
    unknown.headers_mut().insert("x-rn-signed-out", HeaderValue::from_static("1"));
    assert_eq!(app(&counter).handle(unknown, None).await.status(), StatusCode::CREATED);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_still_running_when_replayed_runs_once_its_first_run_fails() {
    // Re-review R3: the replay arrives while the first run goes on and is
    // told "not yet" (`409`, `Retry-After`); the first run then fails, so
    // the key is released, and the client's retry runs the write.
    let (counter, gate) = (Counter(Arc::default()), Gate::default());
    let service = holding(&counter, &gate, StatusCode::SERVICE_UNAVAILABLE);
    let held = || to("/held", "k-1", "", "");
    let first = tokio::spawn({
        let service = service.clone();
        async move { service.handle(held(), None).await.status() }
    });
    gate.began.notified().await;
    let meanwhile = service.handle(held(), None).await;
    assert_eq!(meanwhile.status(), StatusCode::CONFLICT, "a repeat while the first run goes on");
    assert!(meanwhile.headers().contains_key(header::RETRY_AFTER));
    gate.open.notify_one();
    assert_eq!(first.await.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
    let retry = service.handle(held(), None).await;
    assert_eq!(retry.status(), StatusCode::OK);
    assert_eq!(retry.body(), "ran again");
    assert_eq!(counter.0.load(Ordering::SeqCst), 2, "the failed run and the retry");
}

#[tokio::test]
async fn a_shared_answer_with_a_private_lookalike_names_no_owner() {
    // Re-review R7: Cache-Control is read directive by directive.
    let service = ServerApp::new()
        .route(
            "/lookalike",
            get(|| async {
                let mut response = Response::new(Bytes::from_static(b"public"));
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=60, x-not-private=1"),
                );
                response
            })
            .public(),
        )
        .into_service();
    let answer = service.handle(Request::get("/lookalike").body(Bytes::new()).unwrap(), None).await;
    assert!(answer.headers().get("x-rn-owner").is_none());
}
