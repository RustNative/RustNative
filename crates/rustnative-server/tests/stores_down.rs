//! A store or a policy that could not be asked is not one that says "no": the
//! request is refused, the error is told as one and logged, and nothing runs.
//! (The log is the process's: each test looks for a line of its own.)

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::error::Error;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Request, StatusCode};
use rustnative_server::auth::passkey::{ChallengeStore, MemoryChallenges, PasskeyError, Passkeys};
use rustnative_server::auth::session::{Session, SessionInfo, Sessions};
use rustnative_server::auth::{Authentication, PRINCIPAL_KEY, Policy};
use rustnative_server::config::Secret;
use rustnative_server::deferred::{Claim, DeferredStore, MemoryStore, Outcome};
use rustnative_server::{AppService, RequestContext, Response, ServerApp, ServerError, get, post};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

/// How many lines of the log have both.
fn said(what: &str, why: &str) -> usize {
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    lines.iter().filter(|line| line.contains(what) && line.contains(why)).count()
}

/// Challenges in a store of which one half can be down.
#[derive(Default)]
struct Challenges {
    held: MemoryChallenges,
    no_issue: AtomicBool,
    no_take: AtomicBool,
}

impl ChallengeStore for Challenges {
    fn issue(&self, challenge: &str, lifetime: Duration) -> Result<(), ServerError> {
        if self.no_issue.load(Ordering::Relaxed) {
            return Err(ServerError::internal("the challenges cannot be written"));
        }
        self.held.issue(challenge, lifetime)
    }
    fn take(&self, challenge: &str) -> Result<bool, ServerError> {
        if self.no_take.load(Ordering::Relaxed) {
            return Err(ServerError::internal("the challenges cannot be read"));
        }
        self.held.take(challenge)
    }
}

#[test]
fn a_passkey_ceremony_whose_store_is_down_is_an_error_and_no_refusal() {
    rustnative_core::log::set_error_log(write);
    let store = Arc::new(Challenges::default());
    let passkeys = Passkeys::new("example.com", "https://example.com")
        .with_challenge_store(Arc::clone(&store) as _);
    let session = Session::default();

    store.no_issue.store(true, Ordering::Relaxed);
    let started = passkeys.start_sign_in(&session, None);
    assert!(matches!(started, Err(PasskeyError::Store(_))), "{started:?}");
    assert_eq!(said("passkey", "the challenges cannot be written"), 1);
    let started = session.get::<serde_json::Value>("passkey");
    assert_eq!(started, None, "no challenge is out that nobody recorded");

    store.no_issue.store(false, Ordering::Relaxed);
    store.no_take.store(true, Ordering::Relaxed);
    let register = |session| passkeys.register(session, b"ada", b"{}", b"");
    passkeys.start_registration(&session, b"ada").unwrap();
    let finished = register(&session);
    assert!(matches!(finished, Err(PasskeyError::Store(_))), "{finished:?}");
    assert_eq!(said("passkey", "the challenges cannot be read"), 1);
    let failed = finished.unwrap_err();
    let told = failed.to_string();
    assert!(!told.contains("cannot be read"), "it may be sent to the browser: {told}");
    let cause = failed.source().map(ToString::to_string).unwrap_or_default();
    assert!(cause.contains("the challenges cannot be read"), "for who looks after it: {cause}");

    // The store is back: that ceremony is over all the same, and the next one
    // is refused for what the browser sent.
    store.no_take.store(false, Ordering::Relaxed);
    let again = register(&session);
    assert_eq!(again, Err(PasskeyError::Refused("no ceremony was started in this session")));
    passkeys.start_registration(&session, b"ada").unwrap();
    let refused = register(&session);
    assert!(matches!(refused, Err(PasskeyError::Refused(_))), "{refused:?}");
    assert!(refused.unwrap_err().source().is_none(), "nothing failed");
}

/// Who administers, by the header `x-answer`: `yes`, `no`, or nobody can say.
struct Admins;

impl Policy<String> for Admins {
    const NAME: &'static str = "admins";
    fn allows(_: &String, request: &RequestContext) -> Result<bool, ServerError> {
        match request.headers().get("x-answer").map(http::HeaderValue::as_bytes) {
            Some(b"yes") => Ok(true),
            Some(b"no") => Ok(false),
            _ => Err(ServerError::internal("who administers cannot be read")),
        }
    }
}

async fn sign_in(session: Session) -> &'static str {
    session.set(PRINCIPAL_KEY, &"ada");
    "signed in"
}

#[tokio::test]
async fn a_right_that_could_not_be_checked_is_an_error_and_lets_nobody_in() {
    rustnative_core::log::set_error_log(write);
    let ran = Arc::new(AtomicU32::new(0));
    let runs = Arc::clone(&ran);
    let admin = move || {
        let runs = Arc::clone(&runs);
        async move {
            runs.fetch_add(1, Ordering::Relaxed);
            "the admin page"
        }
    };
    let (before, after) =
        Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600)).middleware();
    let service = ServerApp::new()
        .before(before)
        .before(Authentication::<String>::sessions().middleware())
        .after(after)
        .route("/sign-in", post(sign_in).csrf_exempt().public())
        .route("/admin", get(admin).authorized::<String, Admins>())
        .into_service();
    let signed = service.handle(Request::post("/sign-in").body(Bytes::new()).unwrap(), None).await;
    let cookie = signed.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap();
    for (answer, status, runs) in [
        ("yes", StatusCode::OK, 1),
        ("no", StatusCode::FORBIDDEN, 1),
        ("cannot say", StatusCode::INTERNAL_SERVER_ERROR, 1),
    ] {
        let request = Request::get("/admin").header("cookie", cookie).header("x-answer", answer);
        let got = service.handle(request.body(Bytes::new()).unwrap(), None).await;
        assert_eq!((got.status(), ran.load(Ordering::Relaxed)), (status, runs), "{answer}");
        let body = String::from_utf8_lossy(got.body());
        assert!(!body.contains("who administers"), "the reason is the log's: {body}");
    }
    assert_eq!(said("500", "who administers cannot be read"), 1);
}

async fn who(session: Session) -> String {
    session.get(PRINCIPAL_KEY).unwrap_or_else(|| "nobody".to_owned())
}

async fn renew(session: Session) -> &'static str {
    session.renew();
    "renewed"
}

#[tokio::test]
async fn a_session_whose_revocation_could_not_be_checked_is_neither_let_in_nor_ended() {
    rustnative_core::log::set_error_log(write);
    // Which of the questions to come fails: the first, the second, or (0) none.
    let fails = Arc::new(AtomicU32::new(0));
    let asked = Arc::clone(&fails);
    let revoked = move |_: &SessionInfo| {
        let which = asked.load(Ordering::Relaxed);
        asked.store(which.saturating_sub(1), Ordering::Relaxed);
        // As another service answered: not what the browser is to be told.
        let down = || ServerError::new(StatusCode::NOT_FOUND, "the revocations cannot be read");
        if which == 1 { Err(down()) } else { Ok(false) }
    };
    let (before, after) = Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600))
        .with_revocation(Arc::new(revoked))
        .middleware();
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .route("/sign-in", post(sign_in).csrf_exempt().public())
        .route("/renew", post(renew).csrf_exempt().public())
        .route("/me", get(who).public())
        .into_service();
    let signed = service.handle(Request::post("/sign-in").body(Bytes::new()).unwrap(), None).await;
    let cookie = signed.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap();
    let name = cookie.split_inclusive('=').next().unwrap();
    // As the request comes; and as it is answered, when the old session would
    // be ended for the new one.
    for (path, question) in [("/me", 1), ("/renew", 2)] {
        fails.store(question, Ordering::Relaxed);
        let request = if path == "/me" { Request::get(path) } else { Request::post(path) };
        let request = request.header("cookie", cookie).body(Bytes::new()).unwrap();
        let down = service.handle(request, None).await;
        assert_eq!(down.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        let mut cookies = down.headers().get_all("set-cookie").iter();
        let sent = cookies.find(|sent| sent.as_bytes().starts_with(name.as_bytes()));
        assert_eq!(sent, None, "{path}: the browser keeps the session it has");
        let body = String::from_utf8_lossy(down.body());
        assert!(!body.contains("revo"), "{path}: the reason is the log's: {body}");
        let logged = said("503", "the revocations cannot be read");
        assert_eq!(logged, usize::try_from(question).unwrap(), "{path}");
        let request = Request::get("/me").header("cookie", cookie).body(Bytes::new()).unwrap();
        let back = service.handle(request, None).await;
        assert_eq!(&back.body()[..], b"ada", "{path}: signed out by a check that failed");
    }
}

/// The keys of writes, in a store of which one half can be down.
#[derive(Default)]
struct Keys {
    held: MemoryStore,
    no_claim: AtomicBool,
    no_settle: AtomicBool,
}

impl DeferredStore for Keys {
    fn claim(
        &self,
        owner: &str,
        bucket: &str,
        key: &str,
        fingerprint: [u8; 32],
    ) -> Result<Claim, ServerError> {
        if self.no_claim.load(Ordering::Relaxed) {
            // As a store's own server may answer: for a client, this would be
            // the answer to its write, which it then drops.
            return Err(ServerError::new(StatusCode::NOT_FOUND, "the keys cannot be read"));
        }
        self.held.claim(owner, bucket, key, fingerprint)
    }
    fn settle(&self, owner: &str, key: &str, outcome: Outcome) -> Result<(), ServerError> {
        if self.no_settle.load(Ordering::Relaxed) {
            return Err(ServerError::internal("the keys cannot be written"));
        }
        self.held.settle(owner, key, outcome)
    }
}

async fn send(service: &AppService, key: &str) -> Response {
    let request = Request::post("/pay").header("idempotency-key", key).header("cookie", "user=ada");
    service.handle(request.body(Bytes::new()).unwrap(), None).await
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).map(|value| value.to_str().unwrap())
}

#[tokio::test]
async fn a_write_whose_key_could_not_be_looked_up_does_not_run_and_stays_queued() {
    rustnative_core::log::set_error_log(write);
    let paid = Arc::new(AtomicU32::new(0));
    let pays = Arc::clone(&paid);
    let pay = move || {
        let pays = Arc::clone(&pays);
        async move { format!("payment {}", pays.fetch_add(1, Ordering::Relaxed) + 1) }
    };
    let keys = Arc::new(Keys::default());
    let service = ServerApp::new()
        .deferred_store(Arc::clone(&keys) as _)
        .route("/pay", post(pay).csrf_exempt().public())
        .into_service();

    assert_eq!(send(&service, "k-1").await.status(), StatusCode::OK);
    keys.no_claim.store(true, Ordering::Relaxed);
    // One that ran before and one that did not: nobody can tell them apart.
    for key in ["k-1", "k-2"] {
        let down = send(&service, key).await;
        assert_eq!(down.status(), StatusCode::SERVICE_UNAVAILABLE, "{key}");
        assert!(header(down.headers(), "retry-after").is_some(), "{key}: it is to come again");
        assert_eq!(header(down.headers(), "x-rn-replayed"), None, "{key}: no answer to the write");
        assert!(header(down.headers(), "x-rn-owner").is_some(), "{key}: whose it is, is known");
        let body = String::from_utf8_lossy(down.body());
        assert!(!body.contains("the keys"), "the reason is the log's: {body}");
    }
    assert_eq!(paid.load(Ordering::Relaxed), 1, "nothing ran");
    assert_eq!(said("did not run", "the keys cannot be read"), 2);

    keys.no_claim.store(false, Ordering::Relaxed);
    let again = send(&service, "k-1").await;
    assert_eq!(&again.body()[..], b"payment 1", "the first answer once more");
    // An end that cannot be recorded costs the client no answer, and no later
    // attempt runs the write again.
    keys.no_settle.store(true, Ordering::Relaxed);
    let second = send(&service, "k-2").await;
    assert_eq!((second.status(), &second.body()[..]), (StatusCode::OK, &b"payment 2"[..]));
    assert_eq!(said("stays claimed", "the keys cannot be written"), 1);
    assert_eq!(send(&service, "k-2").await.status(), StatusCode::CONFLICT, "still running");
    assert_eq!(paid.load(Ordering::Relaxed), 2);
}
