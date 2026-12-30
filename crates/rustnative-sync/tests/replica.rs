//! The sync service (`PLAN.md` Milestone 55): local-first writes offline,
//! convergence after reconnecting, each conflict policy, partial
//! replication, schema versioning, server push, and presence.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustnative_sync::{
    Access, Change, Channel, ConflictPolicy, Filter, Hlc, HlcClock, InMemory, LocalHub, Presence,
    Pull, PullReply, Push, Record, SyncError, SyncServer, SyncedCollection,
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

fn note(id: &str, owner: &str, text: &str) -> Note {
    Note { id: id.into(), owner: owner.into(), text: text.into() }
}

fn server(policy: ConflictPolicy) -> Arc<Mutex<SyncServer>> {
    Arc::new(Mutex::new(SyncServer::new().collection::<Note>(policy, 1, Access::Owner)))
}

// The later-written edit wins whichever device syncs first (review m1).
#[tokio::test]
async fn two_offline_devices_converge_on_the_later_written_edit() {
    for phone_first in [false, true] {
        let server = server(ConflictPolicy::LastWriterWins);
        let (laptop, phone) =
            (InMemory::new(Arc::clone(&server), "ada"), InMemory::new(Arc::clone(&server), "ada"));
        let mut on_laptop = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
        let mut on_phone = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(2)));
        on_laptop.put(&note("n1", "ada", "Buy milk")).unwrap();
        on_laptop.sync(&laptop).await.unwrap();
        on_phone.sync(&phone).await.unwrap();

        laptop.set_online(false);
        phone.set_online(false);
        on_laptop.put(&note("n1", "ada", "Buy oat milk")).unwrap();
        // The phone's edit is written later.
        std::thread::sleep(Duration::from_millis(5));
        on_phone.put(&note("n1", "ada", "Buy oat milk and bread")).unwrap();
        on_phone.put(&note("n2", "ada", "Call Grace")).unwrap();
        assert!(matches!(on_laptop.sync(&laptop).await, Err(SyncError::Unreachable(_))));
        assert_eq!(on_laptop.get("n1").unwrap().text, "Buy oat milk", "reads are local offline");
        assert_eq!(on_laptop.pending(), 1, "nothing lost");

        laptop.set_online(true);
        phone.set_online(true);
        if phone_first {
            on_phone.sync(&phone).await.unwrap();
            on_laptop.sync(&laptop).await.unwrap();
        } else {
            on_laptop.sync(&laptop).await.unwrap();
            on_phone.sync(&phone).await.unwrap();
            on_laptop.sync(&laptop).await.unwrap();
        }
        on_phone.sync(&phone).await.unwrap();
        assert_eq!(on_laptop.list(), on_phone.list(), "converged");
        let text = on_laptop.get("n1").unwrap().text;
        assert_eq!(
            text, "Buy oat milk and bread",
            "the later-written edit (phone first: {phone_first})"
        );
        assert_eq!(on_laptop.list().len(), 2);
    }
}

#[tokio::test]
async fn server_authority_refuses_an_outdated_write() {
    let server = server(ConflictPolicy::ServerAuthority);
    let transport = InMemory::new(Arc::clone(&server), "ada");
    let mut first = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    let mut second = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(2)));
    first.put(&note("n1", "ada", "v1")).unwrap();
    first.sync(&transport).await.unwrap();
    second.sync(&transport).await.unwrap();
    first.put(&note("n1", "ada", "first's edit")).unwrap();
    first.sync(&transport).await.unwrap();
    second.put(&note("n1", "ada", "second's edit, from v1")).unwrap();
    let report = second.sync(&transport).await.unwrap();
    assert_eq!(report.refused, 1);
    assert_eq!(second.get("n1").unwrap().text, "first's edit", "the server's copy");
}

// Review of server and sync, 1: the second one was sent as if it were based on
// nothing, so it was refused, and the server's copy took the place of both.
#[tokio::test]
async fn edits_made_between_two_syncs_are_based_on_the_copy_the_first_was() {
    let server = server(ConflictPolicy::ServerAuthority);
    let transport = InMemory::new(Arc::clone(&server), "ada");
    let mut notes = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    notes.put(&note("n1", "ada", "v1")).unwrap();
    notes.sync(&transport).await.unwrap();

    notes.put(&note("n1", "ada", "v2")).unwrap();
    notes.put(&note("n1", "ada", "v3")).unwrap();
    assert_eq!(notes.sync(&transport).await.unwrap().refused, 0);
    assert_eq!(notes.get("n1").unwrap().text, "v3");

    notes.put(&note("n1", "ada", "v4")).unwrap();
    notes.delete("n1");
    assert_eq!(notes.sync(&transport).await.unwrap().refused, 0);
    assert!(notes.get("n1").is_none());

    // Over a restart as well.
    notes.put(&note("n1", "ada", "v5")).unwrap();
    let mut again = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    again.restore(notes.snapshot().unwrap()).unwrap();
    again.put(&note("n1", "ada", "v6")).unwrap();
    assert_eq!(again.sync(&transport).await.unwrap().refused, 0);
    assert_eq!(again.get("n1").unwrap().text, "v6");
    assert_eq!(again.conflicts(), []);
}

#[tokio::test]
async fn a_merge_policy_combines_both_writes() {
    let merge: ConflictPolicy =
        ConflictPolicy::Merge(Arc::new(|server: &Value, client: &Value| {
            let mut merged = server.clone();
            let text = format!(
                "{} / {}",
                server["text"].as_str().unwrap_or(""),
                client["text"].as_str().unwrap_or("")
            );
            merged["text"] = json!(text);
            merged
        }));
    let server = server(merge);
    let transport = InMemory::new(Arc::clone(&server), "ada");
    let mut first = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    let mut second = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(2)));
    first.put(&note("n1", "ada", "eggs")).unwrap();
    second.put(&note("n1", "ada", "flour")).unwrap();
    first.sync(&transport).await.unwrap();
    second.sync(&transport).await.unwrap();
    first.sync(&transport).await.unwrap();
    assert_eq!(first.get("n1").unwrap().text, "eggs / flour");
    assert_eq!(first.list(), second.list());
}

#[tokio::test]
async fn a_replica_holds_only_what_its_filter_selects() {
    let server = server(ConflictPolicy::LastWriterWins);
    let transport = InMemory::new(Arc::clone(&server), "ada");
    let mut everyone = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    everyone.put(&note("n1", "ada", "Ada's")).unwrap();
    everyone.put(&note("n2", "grace", "Grace's")).unwrap();
    everyone.sync(&transport).await.unwrap();
    let mut grace = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(2)))
        .filtered(Filter { field: "owner".into(), value: json!("grace") });
    grace.sync(&transport).await.unwrap();
    assert_eq!(grace.list(), vec![note("n2", "grace", "Grace's")]);
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct NoteV2 {
    id: String,
    owner: String,
    title: String,
    pinned: bool,
}

impl Record for NoteV2 {
    const COLLECTION: &'static str = "notes";
    const VERSION: u32 = 2;
    fn id(&self) -> String {
        self.id.clone()
    }
    fn upgrade(from: u32, mut value: Value) -> Result<Value, rustnative_core::AppError> {
        if from == 1 {
            value["title"] = value["text"].take();
            value["pinned"] = json!(false);
            Ok(value)
        } else {
            Err(format!("no upgrade from {from}").into())
        }
    }
}

// L9-F34: a pushed record the server cannot bring up to its schema is
// refused, never stored as it is, and holds up none of the others.
#[test]
fn a_write_that_cannot_be_upgraded_is_refused_by_itself() {
    let mut server =
        SyncServer::new().collection::<NoteV2>(ConflictPolicy::LastWriterWins, 0, Access::Owner);
    let mut push = |wall: u64, writes: &[(&str, u32, Value)]| {
        let changes = writes.iter().map(|(id, version, value)| Change {
            collection: "notes".into(),
            id: (*id).into(),
            value: Some(value.clone()),
            stamp: Hlc { wall, ..Hlc::default() },
            version: *version,
            base: 0,
            sequence: 0,
        });
        let push = Push { changes: changes.collect(), versions: [].into(), epoch: 0 };
        let reply = server.push("ada", push).unwrap();
        let pull = Pull {
            collection: "notes".into(),
            since: 0,
            filter: None,
            version: 2,
            epoch: server.epoch(),
        };
        let PullReply::Changes { changes, .. } = server.pull("ada", &pull).unwrap() else {
            unreachable!("the reader is at the server's version")
        };
        let told = |changes: Vec<Change>| -> Vec<(String, Option<Value>)> {
            changes.into_iter().map(|change| (change.id, change.value)).collect()
        };
        (told(reply.accepted), told(reply.refused), told(changes))
    };
    let old = |id: &str| json!({ "id": id, "owner": "ada", "text": "Older than any upgrade" });
    let new = json!({ "id": "n1", "owner": "ada", "title": "Kept", "pinned": true });
    let kept = vec![("n1".to_owned(), Some(new.clone()))];
    let (accepted, refused, stored) = push(1, &[("n0", 0, old("n0")), ("n1", 2, new)]);
    assert_eq!(accepted, kept, "the write behind it is taken");
    assert_eq!(refused, [("n0".to_owned(), None)], "there is no such record");
    assert_eq!(stored, kept);
    // Of a record the server has, its writer is told what it is.
    let (accepted, refused, stored) = push(2, &[("n1", 0, old("n1"))]);
    assert_eq!((accepted, refused, stored), (vec![], kept.clone(), kept));
}

#[tokio::test]
async fn clients_at_different_schema_versions_share_data() {
    // The server runs version 2 and still reads version 1 clients' writes.
    let server = Arc::new(Mutex::new(SyncServer::new().collection::<NoteV2>(
        ConflictPolicy::LastWriterWins,
        1,
        Access::Owner,
    )));
    let transport = InMemory::new(Arc::clone(&server), "ada");
    let mut old_client = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    old_client.put(&note("n1", "ada", "From the old app")).unwrap();
    old_client.sync(&transport).await.unwrap();
    let mut new_client = SyncedCollection::<NoteV2>::new(Arc::new(HlcClock::new(2)));
    new_client.sync(&transport).await.unwrap();
    assert_eq!(new_client.get("n1").unwrap().title, "From the old app", "upgraded on the way in");

    // A server that no longer serves version 1 tells the old client so.
    let strict = Arc::new(Mutex::new(SyncServer::new().collection::<NoteV2>(
        ConflictPolicy::LastWriterWins,
        2,
        Access::Owner,
    )));
    let result = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(3)))
        .sync(&InMemory::new(strict, "ada"))
        .await;
    assert_eq!(result, Err(SyncError::NeedsUpgrade(2)));
}

#[tokio::test]
async fn the_server_pushes_a_signal_when_something_changes() {
    let server = server(ConflictPolicy::LastWriterWins);
    let changed = server.lock().unwrap().subscribe("ada", "notes").unwrap();
    let transport = InMemory::new(Arc::clone(&server), "ada");
    let mut writer = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    writer.put(&note("n1", "ada", "hi")).unwrap();
    writer.sync(&transport).await.unwrap();
    assert!(changed.has_changed().unwrap(), "a waiting replica wakes and syncs");
}

#[tokio::test]
async fn presence_follows_heartbeats_and_channels_deliver() {
    let hub = LocalHub::new(Duration::from_millis(80));
    let mut room = hub.subscribe("room");
    assert_eq!(hub.publish("room", json!("hello")), 1);
    assert_eq!(room.recv().await.unwrap(), json!("hello"));

    hub.join("doc-1", "ada", json!({ "cursor": 3 }));
    hub.join("doc-1", "grace", json!({ "cursor": 9 }));
    assert_eq!(hub.members("doc-1").len(), 2);
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(40)).await;
        hub.heartbeat("doc-1", "ada");
    }
    let members = hub.members("doc-1");
    assert_eq!(members.keys().collect::<Vec<_>>(), ["ada"], "Grace stopped heartbeating");
    hub.leave("doc-1", "ada");
    assert!(hub.members("doc-1").is_empty());
}
