//! The sync endpoints push and pull as the request's principal, so the
//! collection's access rules hold over HTTP too (L9-F27).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rustnative_core::{HttpRequest, HttpResponse, HttpService, ServiceError};
use rustnative_server::app::Outcome;
use rustnative_server::auth::Principal;
use rustnative_server::{AppService, RequestContext, Response, ServerApp};
use rustnative_sync::http::HttpSync;
use rustnative_sync::replica::{Access, Operation, SyncTransport as _};
use rustnative_sync::{
    Change, ConflictPolicy, Hlc, Pull, PullReply, Push, PushReply, Record, SyncError, SyncServer,
    Wait, Waited,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Note {
    id: String,
}

impl Record for Note {
    const COLLECTION: &'static str = "notes";
    fn id(&self) -> String {
        self.id.clone()
    }
}

/// The test's stand-in for authentication: `x-user` names the principal.
fn service() -> AppService {
    let sync = Arc::new(Mutex::new(SyncServer::new().collection::<Note>(
        ConflictPolicy::LastWriterWins,
        1,
        Access::Owner,
    )));
    let app = ServerApp::new().before(Arc::new(|request: &mut RequestContext| {
        if let Some(user) = request.header("x-user").map(str::to_owned) {
            request.insert(Principal(user));
        }
        Ok(())
    }));
    rustnative_sync::http::server::mount(
        app,
        &sync,
        |router| router.csrf_exempt().signed_in::<String>(),
        |user: &String| user.clone(),
    )
    .into_service()
}

async fn post(service: &AppService, path: &str, user: Option<&str>, body: Vec<u8>) -> (u16, Bytes) {
    let mut request = http::Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if let Some(user) = user {
        request = request.header("x-user", user);
    }
    let response = service.handle(request.body(Bytes::from(body)).unwrap(), None).await;
    (response.status().as_u16(), response.into_body())
}

/// `body` as it is sent.
fn enveloped(body: &impl Serialize) -> Vec<u8> {
    json!({ "format": 1, "body": body }).to_string().into_bytes()
}

/// What an answer's envelope holds.
fn body<T: serde::de::DeserializeOwned>(answer: &[u8]) -> T {
    let mut answer: serde_json::Value = serde_json::from_slice(answer).unwrap();
    assert_eq!(answer["format"], 1, "{answer}");
    serde_json::from_value(answer["body"].take()).unwrap()
}

fn push() -> Vec<u8> {
    let change = Change {
        collection: "notes".into(),
        id: "n1".into(),
        value: Some(json!({ "id": "n1" })),
        stamp: Hlc::default(),
        version: 1,
        base: 0,
        sequence: 0,
    };
    enveloped(&Push { changes: vec![change], versions: BTreeMap::new(), epoch: 0 })
}

fn pull() -> Vec<u8> {
    enveloped(&Pull { collection: "notes".into(), since: 0, filter: None, version: 1, epoch: 0 })
}

fn wait(collection: &str, epoch: u64) -> Vec<u8> {
    enveloped(&Wait { collection: collection.into(), since: 0, epoch })
}

fn changes(answer: &[u8]) -> usize {
    match body::<PullReply>(answer) {
        PullReply::Changes { changes, .. } => changes.len(),
        PullReply::NeedsUpgrade { .. } => unreachable!(),
    }
}

// L9-F27
#[tokio::test]
async fn each_request_reads_and_writes_as_its_principal() {
    let service = service();
    let (status, answer) = post(&service, "/_sync/push", Some("alice"), push()).await;
    assert_eq!(status, 200);
    assert_eq!(body::<PushReply>(&answer).accepted.len(), 1);

    let (_, answer) = post(&service, "/_sync/pull", Some("alice"), pull()).await;
    assert_eq!(changes(&answer), 1, "alice reads her note");
    let (_, answer) = post(&service, "/_sync/pull", Some("mallory"), pull()).await;
    assert_eq!(changes(&answer), 0, "mallory does not");
    let (_, answer) = post(&service, "/_sync/push", Some("mallory"), push()).await;
    let reply = body::<PushReply>(&answer);
    assert_eq!(reply.accepted.len(), 1, "mallory's n1 is her own record");
    let (_, answer) = post(&service, "/_sync/pull", Some("alice"), pull()).await;
    assert_eq!(changes(&answer), 1, "alice still reads only hers");

    let (status, _) = post(&service, "/_sync/wait", None, wait("notes", 0)).await;
    assert_eq!(status, 401, "wait is signed in too");

    let (status, _) = post(&service, "/_sync/pull", None, pull()).await;
    assert_eq!(status, 401, "no principal, no sync");
}

/// What a panic is raised with, whose own drop panics too.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's own drop");
    }
}

// The request is answered, as after any other panic of the application's.
#[tokio::test]
async fn an_access_rule_whose_panic_panics_is_an_answer() {
    let rule = |_: &str, _: &str, _: Operation| -> bool { std::panic::panic_any(Bomb) };
    let sync = SyncServer::new().collection::<Note>(
        ConflictPolicy::LastWriterWins,
        1,
        Access::Rule(Arc::new(rule)),
    );
    let outcomes = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&outcomes);
    let app = ServerApp::new()
        .before(Arc::new(|request: &mut RequestContext| {
            request.insert(Principal("alice".to_owned()));
            Ok(())
        }))
        .after(Arc::new(move |request: &RequestContext, _: &mut Response| {
            seen.lock().unwrap().push(request.outcome());
        }));
    let service = rustnative_sync::http::server::mount(
        app,
        &Arc::new(Mutex::new(sync)),
        |router| router.csrf_exempt().signed_in::<String>(),
        |user: &String| user.clone(),
    )
    .into_service();
    assert_eq!(post(&service, "/_sync/push", None, push()).await.0, 500);
    assert_eq!(*outcomes.lock().unwrap(), [Some(Outcome::Answered)]);
}

// L9-F27, the rest: a wait is one collection's and one principal's, and its
// answer carries the epoch. The clock is tokio's, paused: the 25 seconds of
// the window pass once nothing else can happen.
#[tokio::test(start_paused = true)]
async fn a_wait_ends_when_its_principal_has_something_to_read() {
    let service = Arc::new(service());
    let ask = |user: &'static str, collection: &'static str, epoch| {
        let service = Arc::clone(&service);
        async move {
            let asked = wait(collection, epoch);
            let (status, answer) = post(&service, "/_sync/wait", Some(user), asked).await;
            assert_eq!(status, 200);
            body::<Waited>(&answer)
        }
    };
    let second = std::time::Duration::from_secs(1);
    let answer = tokio::time::timeout(second, ask("alice", "notes", 0)).await;
    let Waited { epoch, sequence } = answer.expect("another epoch is answered at once");
    assert_eq!(sequence, 0);
    assert_ne!(epoch, 0, "and named");

    let waiting = [("alice", "notes"), ("mallory", "notes"), ("alice", "unserved")]
        .map(|(user, collection)| tokio::spawn(ask(user, collection, epoch)));
    // Until all three wait.
    tokio::time::sleep(second).await;
    let (status, _) = post(&service, "/_sync/push", Some("alice"), push()).await;
    assert_eq!(status, 200);
    let [alice, mallory, unserved] = waiting;
    let told = tokio::time::timeout(second, alice).await.expect("alice is told at once");
    assert_eq!(told.unwrap(), Waited { epoch, sequence: 1 });
    tokio::time::sleep(22 * second).await;
    assert!(!mallory.is_finished() && !unserved.is_finished(), "they wait out the window");
    let nothing = Waited { epoch, sequence: 0 };
    assert_eq!(mallory.await.unwrap(), nothing, "mallory learns nothing");
    assert_eq!(unserved.await.unwrap(), nothing);
}

/// A server of a later release, which answers every request with this status
/// and this body.
struct Later(u16, &'static str);
#[async_trait::async_trait]
impl HttpService for Later {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let body = format!(r#"{{"format":2,"body":{}}}"#, self.1);
        Ok(HttpResponse::new(self.0, vec![], body.into_bytes()))
    }
}

// OWED Task 1.9: an application and a server of different releases.
#[tokio::test]
async fn a_body_of_another_format_is_refused_by_both_ends() {
    let service = service();
    let later = |body: Vec<u8>| {
        let text = String::from_utf8(body).unwrap();
        text.replace("\"format\":1", "\"format\":2").into_bytes()
    };
    for (path, asked) in
        [("/_sync/push", push()), ("/_sync/pull", pull()), ("/_sync/wait", wait("notes", 0))]
    {
        let (status, answer) = post(&service, path, Some("alice"), later(asked.clone())).await;
        let said = String::from_utf8(answer.to_vec()).unwrap();
        assert_eq!(status, 415, "{path}: {said}");
        assert!(said.contains("format 2") && said.contains("reads format 1"), "{path}: {said}");
        // The one no release wrote: the body alone.
        let mut asked: serde_json::Value = serde_json::from_slice(&asked).unwrap();
        let bare = asked["body"].take().to_string().into_bytes();
        let (status, answer) = post(&service, path, Some("alice"), bare).await;
        let said = String::from_utf8(answer.to_vec()).unwrap();
        assert!(status == 415 && said.contains("names no format"), "{path}: {status} {said}");
    }
    let (_, answer) = post(&service, "/_sync/pull", Some("alice"), pull()).await;
    assert_eq!(changes(&answer), 0, "nothing of it was stored");

    let typed = r#"{"text":"typed"}"#;
    // One that reads as this format's may mean something else.
    let fits = r#"{"epoch":0,"sequence":7}"#;
    for (status, body, said) in [
        (200, typed, "in format 2"),
        (200, fits, "in format 2"),
        (415, typed, "sync bodies in format 1"),
    ] {
        let sync = HttpSync::new(Arc::new(Later(status, body)), "https://api.example", vec![]);
        let error = sync.wait("notes", 0, 0).await.unwrap_err().to_string();
        assert!(error.contains(said) && !error.contains("typed"), "{error}");
    }
}

/// The application, as a client that is signed in reaches it.
struct Reached(AppService);

#[async_trait::async_trait]
impl HttpService for Reached {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let path = request.url().trim_start_matches("https://api.example").to_owned();
        let body = request.body_bytes().to_vec();
        let (status, body) = post(&self.0, &path, Some("alice"), body).await;
        Ok(HttpResponse::new(status, vec![], body.to_vec()))
    }
}

// Review of server and sync, 2: it was said to be unreachable.
#[tokio::test]
async fn a_request_the_server_finds_too_large_is_told_as_that() {
    let sync = HttpSync::new(Arc::new(Reached(service())), "https://api.example", vec![]);
    let push = |bytes: usize| {
        let mut push: Push = body(&push());
        push.changes[0].value = Some(json!({ "id": "n1", "text": "x".repeat(bytes) }));
        push
    };
    assert_eq!(sync.push(push(2 * 1024 * 1024)).await, Err(SyncError::TooLarge));
    assert_eq!(sync.push(push(600_000)).await.unwrap().accepted.len(), 1, "of the usual limit");
}

/// A server that answers every request with a value of the wrong type.
struct Odd;

#[async_trait::async_trait]
impl HttpService for Odd {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
        Ok(HttpResponse::new(200, vec![], br#""typed""#.to_vec()))
    }
}

// U46, after U36 N2: the error quoted the answer.
#[tokio::test]
async fn an_answer_that_does_not_decode_is_not_quoted() {
    let sync = HttpSync::new(Arc::new(Odd), "https://api.example", vec![]);
    let pull = Pull { collection: "notes".into(), since: 0, filter: None, version: 1, epoch: 0 };
    let pulled = sync.pull(pull).await.unwrap_err().to_string();
    let waited = sync.wait("notes", 0, 0).await.unwrap_err().to_string();
    for error in [pulled, waited] {
        assert!(error.contains("Data error at line 1") && !error.contains("typed"), "{error}");
    }
}
