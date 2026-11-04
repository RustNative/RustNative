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
use rustnative_server::auth::Principal;
use rustnative_server::{AppService, RequestContext, ServerApp};
use rustnative_sync::replica::Access;
use rustnative_sync::{
    Change, ConflictPolicy, Hlc, Pull, PullReply, Push, PushReply, Record, SyncServer,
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
    serde_json::to_vec(&Push { changes: vec![change], versions: BTreeMap::new(), epoch: 0 })
        .unwrap()
}

fn pull() -> Vec<u8> {
    serde_json::to_vec(&Pull {
        collection: "notes".into(),
        since: 0,
        filter: None,
        version: 1,
        epoch: 0,
    })
    .unwrap()
}

fn changes(body: &[u8]) -> usize {
    match serde_json::from_slice::<PullReply>(body).unwrap() {
        PullReply::Changes { changes, .. } => changes.len(),
        PullReply::NeedsUpgrade { .. } => unreachable!(),
    }
}

// L9-F27
#[tokio::test]
async fn each_request_reads_and_writes_as_its_principal() {
    let service = service();
    let (status, body) = post(&service, "/_sync/push", Some("alice"), push()).await;
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_slice::<PushReply>(&body).unwrap().accepted.len(), 1);

    let (_, body) = post(&service, "/_sync/pull", Some("alice"), pull()).await;
    assert_eq!(changes(&body), 1, "alice reads her note");
    let (_, body) = post(&service, "/_sync/pull", Some("mallory"), pull()).await;
    assert_eq!(changes(&body), 0, "mallory does not");
    let (_, body) = post(&service, "/_sync/push", Some("mallory"), push()).await;
    let reply = serde_json::from_slice::<PushReply>(&body).unwrap();
    assert_eq!(reply.accepted.len(), 1, "mallory's n1 is her own record");
    let (_, body) = post(&service, "/_sync/pull", Some("alice"), pull()).await;
    assert_eq!(changes(&body), 1, "alice still reads only hers");

    let wait = http::Request::builder()
        .method("GET")
        .uri("/_sync/wait?since=0&epoch=0")
        .body(Bytes::new())
        .unwrap();
    assert_eq!(service.handle(wait, None).await.status().as_u16(), 401, "wait is signed in too");

    let (status, _) = post(&service, "/_sync/pull", None, pull()).await;
    assert_eq!(status, 401, "no principal, no sync");
}
