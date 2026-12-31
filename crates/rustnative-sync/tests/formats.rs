//! The sync service's frozen formats (`docs/formats.md`): a replica's
//! snapshot, which an application persists to survive a restart, and the
//! `/_sync/*` bodies, which a client and a server from different deploys
//! exchange. Each fixture is written once; a change to either shape is a new
//! version and a new fixture.

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::Arc;

use rustnative_core::{HttpRequest, HttpResponse, HttpService, ServiceError};
use rustnative_sync::http::HttpSync;
use rustnative_sync::replica::SyncTransport as _;
use rustnative_sync::{
    Access, Change, ConflictPolicy, Hlc, HlcClock, Pull, PullReply, Push, PushReply, Record,
    SyncError, SyncServer, SyncedCollection, Waited,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Note {
    id: String,
    owner: String,
    text: String,
}

impl Record for Note {
    const COLLECTION: &'static str = "notes";
    fn id(&self) -> String {
        self.id.clone()
    }
}

fn note(id: &str, text: &str) -> Note {
    Note { id: id.into(), owner: "ada".into(), text: text.into() }
}

fn frozen(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn snapshot_v1() -> Value {
    frozen(include_str!("fixtures/replica/snapshot-v1.json"))
}

fn snapshot_v2() -> Value {
    frozen(include_str!("fixtures/replica/snapshot-v2.json"))
}

/// The empty collection of `owner`, or of nobody named.
fn notes_of(owner: Option<&str>) -> SyncedCollection<Note> {
    let mut notes = SyncedCollection::new(Arc::new(HlcClock::new(1)));
    if let Some(owner) = owner {
        notes.set_owner(owner);
    }
    notes
}

fn holds_the_frozen_notes(notes: &SyncedCollection<Note>) {
    assert_eq!(notes.get("n1"), Some(note("n1", "Buy milk")));
    assert_eq!(notes.get("n2"), Some(note("n2", "Call Grace")));
    assert_eq!(notes.pending(), 1, "the unsent write is still to be sent");
}

#[test]
fn snapshot_v2_still_restores() {
    let mut notes = notes_of(Some("ada"));
    notes.restore(snapshot_v2()).unwrap();
    holds_the_frozen_notes(&notes);
    assert_eq!(notes.snapshot().unwrap(), snapshot_v2(), "it writes back what it read");
}

// It does not say whose it is, so the application has to.
#[test]
fn snapshot_v1_still_restores() {
    for owner in [Some("ada"), None] {
        let mut notes = notes_of(owner);
        assert_eq!(notes.restore(snapshot_v1()), Err(SyncError::NoOwner));
        assert_eq!((notes.list(), notes.pending()), (vec![], 0));
        notes.restore_unowned(snapshot_v1()).unwrap();
        holds_the_frozen_notes(&notes);
        let mut now = snapshot_v2();
        if owner.is_none() {
            now.as_object_mut().unwrap().remove("owner");
        }
        assert_eq!(notes.snapshot().unwrap(), now, "and says whose it is, if anybody's");
        let again = notes_of(owner).restore(now);
        assert_eq!(again, if owner.is_some() { Ok(()) } else { Err(SyncError::NoOwner) });
    }
}

#[test]
fn a_snapshot_of_another_format_is_refused_and_changes_nothing() {
    let mut notes = notes_of(Some("ada"));
    notes.restore(snapshot_v2()).unwrap();
    let refused = |notes: &mut SyncedCollection<Note>, format: Option<Value>| {
        let mut other = snapshot_v2();
        other.as_object_mut().unwrap().remove("format");
        if let Some(format) = format {
            other["format"] = format;
        }
        notes.restore(other).unwrap_err().to_string()
    };
    let newer = refused(&mut notes, Some(json!(3)));
    assert!(newer.contains("has format 3, and this version reads format 2 only"), "{newer}");
    for none in [None, Some(json!("2")), Some(json!(null))] {
        let unnumbered = refused(&mut notes, none);
        assert!(unnumbered.contains("no format number"), "{unnumbered}");
        assert!(unnumbered.contains("reads format 2 only"), "{unnumbered}");
        assert!(unnumbered.contains("Delete the file"), "{unnumbered}");
    }
    let mut odd = snapshot_v2();
    odd["owner"] = json!(7);
    assert!(matches!(notes.restore(odd), Err(SyncError::Decode(_))));
    assert_eq!(notes.snapshot().unwrap(), snapshot_v2());
}

/// Sends the frozen request to a server, and answers a replica with the
/// frozen answer: the bodies as they are on the wire, at both ends.
struct Wire {
    asked: std::sync::Mutex<Value>,
    answer: Value,
}

#[async_trait::async_trait]
impl HttpService for Wire {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        *self.asked.lock().unwrap() = serde_json::from_slice(request.body_bytes()).unwrap();
        Ok(HttpResponse::new(200, vec![], self.answer.to_string().into_bytes()))
    }
}

/// The answer to a push as a client from before 2026-12 reads it.
#[derive(serde::Deserialize)]
struct PushReplyBefore {
    accepted: Vec<Change>,
    refused: Vec<Change>,
}

#[tokio::test]
async fn protocol_v1_bodies_are_still_what_a_replica_sends_and_reads() {
    let frozen: Value = serde_json::from_str(include_str!("fixtures/protocol/v1.json")).unwrap();
    let wire = |answer: &str| {
        let wire =
            Arc::new(Wire { asked: std::sync::Mutex::default(), answer: frozen[answer].clone() });
        (HttpSync::new(Arc::clone(&wire) as _, "https://api.example", vec![]), wire)
    };
    let asked = |wire: &Wire| wire.asked.lock().unwrap().clone();

    let push: Push = serde_json::from_value(frozen["push"]["body"].clone()).unwrap();
    assert_eq!(push.epoch, 3);
    assert_eq!(push.changes[0].stamp, Hlc { wall: 1_700_000_000_500, counter: 1, replica: 1 });
    let (sync, sent) = wire("push_reply");
    let again = push.clone();
    let reply: PushReply = sync.push(push).await.unwrap();
    assert_eq!(asked(&sent), frozen["push"]);
    assert_eq!(reply.accepted[0].sequence, 6);
    assert_eq!(reply.refused[0].value, None, "a refusal it may not see reads as a deletion");
    assert_eq!(reply.epoch, 0, "a server from before 2026-12 does not say it");
    let (sync, _) = wire("push_reply_epoch");
    let with_epoch = sync.push(again).await.unwrap();
    assert_eq!((with_epoch.epoch, with_epoch.accepted[0].sequence), (3, 6));
    let body = frozen["push_reply_epoch"]["body"].clone();
    let before: PushReplyBefore = serde_json::from_value(body).unwrap();
    assert_eq!((before.accepted, before.refused), (with_epoch.accepted.clone(), vec![]));

    let pull: Pull = serde_json::from_value(frozen["pull"]["body"].clone()).unwrap();
    assert_eq!((pull.since, pull.epoch), (5, 3));
    assert_eq!(pull.filter.as_ref().unwrap().value, json!("ada"));
    let (sync, sent) = wire("pull_reply");
    let changes = sync.pull(pull.clone()).await.unwrap();
    assert_eq!(asked(&sent), frozen["pull"]);
    assert!(matches!(changes, PullReply::Changes { cursor: 7, more: true, reset: false, .. }));
    let (sync, _) = wire("pull_reply_upgrade");
    assert_eq!(sync.pull(pull).await.unwrap(), PullReply::NeedsUpgrade { minimum: 2 });

    let (sync, sent) = wire("waited");
    assert_eq!(sync.wait("notes", 7, 3).await.unwrap(), Waited { epoch: 3, sequence: 9 });
    assert_eq!(asked(&sent), frozen["wait"]);

    // What a server answers is what it read back above.
    for (key, value) in [
        ("push_reply", serde_json::to_value(&reply).unwrap()),
        ("push_reply_epoch", serde_json::to_value(&with_epoch).unwrap()),
        ("pull_reply", serde_json::to_value(&changes).unwrap()),
    ] {
        assert_eq!(value, frozen[key]["body"], "{key} writes back what it read");
    }
}

#[test]
fn server_records_v2_are_still_served() {
    let db = rustnative_server::db::Db::memory("sync-server-v2", 2).unwrap();
    db.blocking_writer()
        .unwrap()
        .execute_batch(include_str!("fixtures/replica/server-v2.sql"))
        .unwrap();
    let everyone = |server: SyncServer| {
        server.collection::<Note>(ConflictPolicy::LastWriterWins, 1, Access::Everyone)
    };
    let server = everyone(SyncServer::new()).with_database(db.clone()).unwrap();
    assert_eq!(server.epoch(), u64::MAX, "the epoch it was stored in");
    let pull =
        Pull { collection: "notes".into(), since: 1, filter: None, version: 1, epoch: u64::MAX };
    let PullReply::Changes { changes, cursor, reset, .. } = server.pull("ada", &pull).unwrap()
    else {
        unreachable!()
    };
    assert_eq!((changes.len(), cursor, reset), (1, 3, false));
    assert_eq!(changes[0].value.as_ref().unwrap()["text"], "Buy milk");

    // What a person does after putting a backup back: another epoch, and the
    // records are still known to be in format 2.
    let sql = |sql: &str| db.blocking_writer().unwrap().execute(sql, []).unwrap();
    sql("DELETE FROM _sync_server");
    let again = everyone(SyncServer::new()).with_database(db.clone()).unwrap();
    assert_ne!(again.epoch(), u64::MAX);
    sql("DELETE FROM _sync_server");
    sql("UPDATE _formats SET format = 3 WHERE name = 'sync'");
    let later = everyone(SyncServer::new()).with_database(db.clone()).err().unwrap().to_string();
    assert!(later.contains("format 3") && later.contains("reads 2"), "{later}");
}
