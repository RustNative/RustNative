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
    Pull, PullReply, Push, PushReply, Record, SyncError, SyncReport, SyncServer, SyncTransport,
    SyncedCollection, Wrote,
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
    again.restore_unowned(notes.snapshot().unwrap()).unwrap();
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
    // Fifty heartbeats long, so that a machine that is busy for a while does
    // not silence Ada as well.
    let hub = LocalHub::new(Duration::from_secs(2));
    let mut room = hub.subscribe("room");
    assert_eq!(hub.publish("room", json!("hello")), 1);
    assert_eq!(room.recv().await.unwrap(), json!("hello"));

    hub.join("doc-1", "ada", json!({ "cursor": 3 }));
    hub.join("doc-1", "grace", json!({ "cursor": 9 }));
    assert_eq!(hub.members("doc-1").len(), 2);
    let silent = async {
        while hub.members("doc-1").contains_key("grace") {
            tokio::time::sleep(Duration::from_millis(40)).await;
            hub.heartbeat("doc-1", "ada");
        }
    };
    tokio::time::timeout(Duration::from_secs(30), silent).await.expect("Grace is dropped");
    assert_eq!(hub.members("doc-1").keys().collect::<Vec<_>>(), ["ada"]);
    hub.leave("doc-1", "ada");
    assert!(hub.members("doc-1").is_empty());

    // Where she has an hour, another's heartbeat takes nothing from her.
    let patient = LocalHub::new(Duration::from_secs(3600));
    patient.join("doc-1", "ada", Value::Null);
    patient.join("doc-1", "grace", Value::Null);
    patient.heartbeat("doc-1", "ada");
    assert_eq!(patient.members("doc-1").len(), 2);
}

/// A server that takes no push above `limit` bytes, and what went over the
/// wire: the bytes of each push, of its answer, and of each page.
struct Narrow {
    inner: InMemory,
    limit: usize,
    pushes: Mutex<Vec<usize>>,
    answers: Mutex<Vec<usize>>,
    /// How many pushes were over the limit.
    refused: Mutex<usize>,
}

impl Narrow {
    fn new(server: &Arc<Mutex<SyncServer>>, limit: usize) -> Self {
        let inner = InMemory::new(Arc::clone(server), "ada");
        let (pushes, answers) = (Mutex::default(), Mutex::default());
        Self { inner, limit, pushes, answers, refused: Mutex::default() }
    }

    fn largest(sizes: &Mutex<Vec<usize>>) -> usize {
        sizes.lock().unwrap().iter().copied().max().unwrap_or_default()
    }
}

#[async_trait::async_trait]
impl SyncTransport for Narrow {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        let size = serde_json::to_vec(&push).unwrap().len();
        if size > self.limit {
            *self.refused.lock().unwrap() += 1;
            return Err(SyncError::TooLarge);
        }
        self.pushes.lock().unwrap().push(size);
        let reply = self.inner.push(push).await?;
        self.answers.lock().unwrap().push(serde_json::to_vec(&reply).unwrap().len());
        Ok(reply)
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        let reply = self.inner.pull(pull).await?;
        self.answers.lock().unwrap().push(serde_json::to_vec(&reply).unwrap().len());
        Ok(reply)
    }
}

const MIB: usize = 1024 * 1024;

// Review of server and sync, 2: everything went in one push, and a page was
// bounded by its records alone. Past 1 MiB the server answered 413 for good.
#[tokio::test]
async fn what_is_larger_than_a_request_goes_in_parts_both_ways() {
    // The server's own limit, and one that nobody told the replica of.
    for limit in [MIB, 60_000] {
        let server = server(ConflictPolicy::LastWriterWins);
        let link = Narrow::new(&server, limit);
        let mut writer = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
        for n in 0..300 {
            writer.put(&note(&format!("n{n}"), "ada", &"x".repeat(10_000))).unwrap();
        }
        assert_eq!(writer.sync(&link).await.unwrap().sent, 300);
        assert_eq!(writer.pending(), 0);
        assert!(writer.too_large().is_empty());

        let mut reader = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(2)));
        assert_eq!(reader.sync(&link).await.unwrap().received, 300);
        assert_eq!(reader.list(), writer.list());
        assert!(reader.is_complete());
        let largest = Narrow::largest(&link.answers);
        assert!(largest < 600_000, "an answer had {largest} bytes");
        let pushes = link.pushes.lock().unwrap().len();
        assert!(pushes < 150, "{pushes} pushes: and not one by one");
    }
}

#[tokio::test]
async fn a_record_too_large_for_the_server_is_named_and_stops_no_other() {
    let server = server(ConflictPolicy::LastWriterWins);
    let link = Narrow::new(&server, MIB);
    let mut other = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(2)));
    other.put(&note("theirs", "ada", "from another device")).unwrap();
    other.sync(&link).await.unwrap();

    let mut notes = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    for id in ["a", "m", "z"] {
        notes.put(&note(id, "ada", "small")).unwrap();
    }
    notes.put(&note("large", "ada", &"x".repeat(MIB))).unwrap();
    let report = notes.sync(&link).await.unwrap();
    assert_eq!(report.sent, 3);
    assert_eq!(notes.get("theirs").unwrap().text, "from another device");
    assert_eq!(notes.too_large().iter().collect::<Vec<_>>(), ["large"]);
    assert_eq!(notes.pending(), 1);
    assert_eq!(notes.get("large").unwrap().text.len(), MIB, "as it was written");

    // It is not sent at each sync, but once more after a restart.
    let refused = Narrow::new(&server, 0);
    notes.sync(&refused).await.unwrap();
    assert_eq!(*refused.refused.lock().unwrap(), 0);
    assert!(!notes.too_large().is_empty());
    let mut again = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    again.restore_unowned(notes.snapshot().unwrap()).unwrap();
    assert!(again.too_large().is_empty());
    again.sync(&link).await.unwrap();
    assert_eq!(again.too_large().len(), 1);

    // Nor is one named that the restored copy may not have.
    again.restore_unowned(again.snapshot().unwrap()).unwrap();
    assert!(again.too_large().is_empty());

    // One of more than a part, and less than the server's limit, goes alone.
    again.sync(&link).await.unwrap();
    assert_eq!(again.too_large().len(), 1);
    again.put(&note("large", "ada", &"x".repeat(MIB / 4 * 3))).unwrap();
    assert!(again.too_large().is_empty());
    assert_eq!(again.sync(&link).await.unwrap().sent, 1);
    assert_eq!(again.pending(), 0);
}

#[tokio::test]
async fn the_answer_to_small_writes_of_large_records_is_bounded_too() {
    let server = server(ConflictPolicy::ServerAuthority);
    let link = Narrow::new(&server, MIB);
    let mut writer = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    let mut outdated = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(2)));
    for n in 0..60 {
        writer.put(&note(&format!("n{n}"), "ada", &"x".repeat(50_000))).unwrap();
        // Made without having seen the server's.
        outdated.put(&note(&format!("n{n}"), "ada", "short")).unwrap();
    }
    writer.sync(&link).await.unwrap();
    let report = outdated.sync(&link).await.unwrap();
    assert_eq!(report.refused, 60, "every one is settled");
    assert_eq!((outdated.pending(), outdated.conflicts().len()), (0, 60));
    assert_eq!(outdated.list(), writer.list());
    let largest = Narrow::largest(&link.answers);
    assert!(largest < 600_000, "an answer had {largest} bytes");
}

fn of(owner: &str) -> Filter {
    Filter { field: "owner".into(), value: json!(owner) }
}

/// Two devices of a team: `all` has every note, `ada` those given to Ada.
fn team() -> (Arc<Mutex<SyncServer>>, SyncedCollection<Note>, SyncedCollection<Note>) {
    let server = Arc::new(Mutex::new(SyncServer::new().collection::<Note>(
        ConflictPolicy::ServerAuthority,
        1,
        Access::Everyone,
    )));
    let all = SyncedCollection::new(Arc::new(HlcClock::new(1)));
    let ada = SyncedCollection::new(Arc::new(HlcClock::new(2))).filtered(of("ada"));
    (server, all, ada)
}

fn ids(notes: &SyncedCollection<Note>) -> Vec<String> {
    notes.list().into_iter().map(|note| note.id).collect()
}

// Review of server and sync, 8: the server passed over it without a word, and
// it stayed in the first person's list as it was.
#[tokio::test]
async fn a_record_given_to_someone_else_leaves_a_filtered_replica() {
    let (server, mut all, mut ada) = team();
    let link = InMemory::new(Arc::clone(&server), "team");
    for (id, owner) in [("n1", "ada"), ("n2", "ada"), ("n3", "grace")] {
        all.put(&note(id, owner, "v1")).unwrap();
    }
    all.sync(&link).await.unwrap();
    assert_eq!(ada.sync(&link).await.unwrap().received, 2);
    all.put(&note("n1", "grace", "v2")).unwrap();
    all.put(&note("n3", "grace", "v2")).unwrap();
    all.sync(&link).await.unwrap();
    assert_eq!(ada.sync(&link).await.unwrap().received, 1, "only what it held");
    assert_eq!(ids(&ada), ["n2"]);
    let held = ada.snapshot().unwrap();
    assert!(held["records"].get("n3").is_none(), "nothing is kept of what it never had: {held}");

    // Its own write that gives one away, and one that is refused in favour of
    // a copy that is no longer Ada's.
    ada.put(&note("n2", "grace", "from ada")).unwrap();
    ada.sync(&link).await.unwrap();
    assert_eq!(ids(&ada), [""; 0]);
    all.put(&note("n4", "ada", "v1")).unwrap();
    all.sync(&link).await.unwrap();
    ada.sync(&link).await.unwrap();
    all.put(&note("n4", "grace", "v2")).unwrap();
    all.sync(&link).await.unwrap();
    ada.put(&note("n4", "ada", "mine")).unwrap();
    assert_eq!(ada.sync(&link).await.unwrap().refused, 1);
    assert_eq!(ids(&ada), [""; 0]);
    assert_eq!(ada.conflicts().len(), 1, "what she wrote is not lost");

    // A name that was taken, by one she never had: no page tells of it again.
    ada.put(&note("n3", "ada", "mine")).unwrap();
    assert_eq!(ada.sync(&link).await.unwrap().refused, 1);
    assert_eq!(ids(&ada), [""; 0]);
    assert_eq!(ada.conflicts().len(), 2);

    // Given back, it returns.
    all.put(&note("n1", "ada", "v3")).unwrap();
    all.sync(&link).await.unwrap();
    ada.sync(&link).await.unwrap();
    assert_eq!(ids(&ada), ["n1"]);
}

// Its cursor is still 0 then, as if it held nothing.
#[tokio::test]
async fn a_record_leaves_a_filtered_replica_that_has_read_none_yet() {
    let (server, mut all, mut ada) = team();
    let link = InMemory::new(Arc::clone(&server), "team");
    ada.sync(&link).await.unwrap();
    ada.put(&note("n1", "ada", "v1")).unwrap();
    let offline = OnePage(link.clone(), std::sync::atomic::AtomicBool::new(true));
    assert!(ada.sync(&offline).await.is_err());
    assert_eq!((ada.pending(), ada.cursor()), (0, 0), "accepted, and nothing read");

    all.sync(&link).await.unwrap();
    all.put(&note("n1", "grace", "v2")).unwrap();
    assert_eq!(all.sync(&link).await.unwrap().refused, 0);
    ada.sync(&link).await.unwrap();
    assert_eq!(ids(&ada), [""; 0]);
}

#[tokio::test]
async fn another_filter_after_a_restore_reads_everything_again() {
    let (server, mut all, mut ada) = team();
    let link = InMemory::new(Arc::clone(&server), "team");
    for n in 0..3_000 {
        let owner = if n % 2 == 0 { "ada" } else { "grace" };
        all.put(&note(&format!("n{n:04}"), owner, "v1")).unwrap();
    }
    all.sync(&link).await.unwrap();
    ada.sync(&link).await.unwrap();
    assert_eq!(ada.list().len(), 1_500);
    ada.put(&note("n0000", "grace", "given away, not sent yet")).unwrap();

    let restored = |filter: Option<Filter>, from: &SyncedCollection<Note>| {
        let mut notes = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(2)));
        if let Some(filter) = filter {
            notes = notes.filtered(filter);
        }
        notes.restore_unowned(from.snapshot().unwrap()).unwrap();
        notes
    };
    let mut grace = restored(Some(of("grace")), &ada);
    let report = grace.sync(&link).await.unwrap();
    assert_eq!((report.sent, report.refused), (1, 0), "its base is still the server's");
    assert_eq!(grace.list().len(), 1_501);
    assert!(grace.list().iter().all(|note| note.owner == "grace"));
    assert_eq!(grace.sync(&link).await.unwrap().received, 0, "once");

    let mut everything = restored(None, &grace);
    everything.sync(&link).await.unwrap();
    assert_eq!(everything.list().len(), 3_000);

    // Cut off between two pages, with a write made meanwhile.
    let mut cut = restored(Some(of("ada")), &everything);
    let one_page = OnePage(link.clone(), std::sync::atomic::AtomicBool::new(false));
    assert!(cut.sync(&one_page).await.is_err());
    assert_eq!(cut.list().len(), 3_000, "until the last page, what it had");
    cut.put(&note("n0002", "ada", "v2")).unwrap();
    let mut cut = restored(Some(of("ada")), &cut);
    let report = cut.sync(&link).await.unwrap();
    assert_eq!((report.sent, report.refused), (1, 0));
    assert_eq!(cut.list().len(), 1_499);
    assert_eq!(cut.get("n0002").unwrap().text, "v2");
}

/// Answers one pull, and then none.
struct OnePage(InMemory, std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl SyncTransport for OnePage {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        self.0.push(push).await
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        if self.1.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(SyncError::Unreachable("offline".into()));
        }
        self.0.pull(pull).await
    }
}

type Shared = Arc<Mutex<SyncedCollection<Note>>>;
type Meanwhile = Box<dyn FnOnce(&mut SyncedCollection<Note>) + Send>;

/// Somebody uses the collection while a request is on its way: what they do
/// during the pushes, one after the other, and during the pulls.
struct Busy {
    inner: InMemory,
    notes: Shared,
    pushes: Mutex<Vec<Meanwhile>>,
    pulls: Mutex<Vec<Meanwhile>>,
    /// The line breaks before a pull is answered.
    breaks: bool,
    asked: std::sync::atomic::AtomicUsize,
}

impl Busy {
    fn new(inner: &InMemory, notes: &Shared) -> Self {
        Self {
            inner: inner.clone(),
            notes: Arc::clone(notes),
            pushes: Mutex::default(),
            pulls: Mutex::default(),
            breaks: false,
            asked: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn during_push(self, act: impl FnOnce(&mut SyncedCollection<Note>) + Send + 'static) -> Self {
        self.pushes.lock().unwrap().push(Box::new(act));
        self
    }

    fn during_pull(self, act: impl FnOnce(&mut SyncedCollection<Note>) + Send + 'static) -> Self {
        self.pulls.lock().unwrap().push(Box::new(act));
        self
    }

    async fn meanwhile(&self, acts: &Mutex<Vec<Meanwhile>>) {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // First, so that a second sync has asked for its turn by then.
        tokio::task::yield_now().await;
        let act = {
            let mut acts = acts.lock().unwrap();
            (!acts.is_empty()).then(|| acts.remove(0))
        };
        if let Some(act) = act {
            act(&mut self.notes.try_lock().expect("the collection is free while a request waits"));
        }
    }
}

#[async_trait::async_trait]
impl SyncTransport for Busy {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        self.meanwhile(&self.pushes).await;
        self.inner.push(push).await
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        self.meanwhile(&self.pulls).await;
        if self.breaks {
            return Err(SyncError::Unreachable("offline".into()));
        }
        self.inner.pull(pull).await
    }
}

fn shared(replica: u64) -> Shared {
    Arc::new(Mutex::new(SyncedCollection::new(Arc::new(HlcClock::new(replica)))))
}

fn text(notes: &Shared, id: &str) -> Option<String> {
    notes.lock().unwrap().get(id).map(|note| note.text)
}

// Review of server and sync, 12: a sync held the collection for as long as the
// network took, and what a person wrote meanwhile had nowhere to go.
#[tokio::test]
async fn what_is_written_while_a_sync_waits_stays_and_goes_with_the_next() {
    let server = server(ConflictPolicy::ServerAuthority);
    let link = InMemory::new(Arc::clone(&server), "ada");
    let notes = shared(1);
    for id in ["edited", "deleted", "other"] {
        notes.lock().unwrap().put(&note(id, "ada", "v1")).unwrap();
    }
    let busy = Busy::new(&link, &notes)
        .during_push(|notes| {
            assert_eq!(notes.get("edited").unwrap().text, "v1", "it can be read");
            notes.put(&note("edited", "ada", "v2")).unwrap();
            notes.delete("deleted");
        })
        .during_pull(|notes| notes.put(&note("other", "ada", "v2")).unwrap());
    let report = SyncedCollection::sync_shared(&notes, &busy).await.unwrap();
    assert_eq!((report.sent, report.refused), (3, 0));
    let written = |id| text(&notes, id);
    assert_eq!(written("edited").as_deref(), Some("v2"));
    assert_eq!(written("deleted"), None);
    assert_eq!(written("other").as_deref(), Some("v2"));
    assert_eq!(notes.lock().unwrap().pending(), 3);

    let report = SyncedCollection::sync_shared(&notes, &link).await.unwrap();
    assert_eq!((report.sent, report.refused), (3, 0), "each is based on what the first sync sent");
    assert_eq!(notes.lock().unwrap().conflicts(), []);
    let other = shared(2);
    SyncedCollection::sync_shared(&other, &link).await.unwrap();
    assert_eq!(other.lock().unwrap().list(), notes.lock().unwrap().list());
}

// The reading that a new server asks for made the newer write one that is
// based on nothing: it was refused, though nobody else had written.
#[tokio::test]
async fn what_is_written_during_the_first_sync_with_a_new_server_is_based_on_it() {
    let notes = shared(1);
    let old = InMemory::new(server(ConflictPolicy::ServerAuthority), "ada");
    notes.lock().unwrap().put(&note("n1", "ada", "v0")).unwrap();
    SyncedCollection::sync_shared(&notes, &old).await.unwrap();

    let link = InMemory::new(server(ConflictPolicy::ServerAuthority), "ada");
    for id in ["n1", "n2"] {
        notes.lock().unwrap().put(&note(id, "ada", "v1")).unwrap();
    }
    let busy = Busy::new(&link, &notes)
        .during_push(|notes| notes.put(&note("n1", "ada", "v2")).unwrap())
        .during_pull(|notes| notes.put(&note("n2", "ada", "v2")).unwrap());
    let report = SyncedCollection::sync_shared(&notes, &busy).await.unwrap();
    assert_eq!((report.sent, report.refused), (2, 0));
    let report = SyncedCollection::sync_shared(&notes, &link).await.unwrap();
    assert_eq!((report.sent, report.refused), (2, 0));
    assert_eq!(notes.lock().unwrap().conflicts(), []);
}

/// Ada's notes on this device: with `synced`, `n1` has been to a server that is
/// gone since.
async fn filtered_to_ada(synced: bool) -> Shared {
    let notes: Shared =
        Arc::new(Mutex::new(SyncedCollection::new(Arc::new(HlcClock::new(1))).filtered(of("ada"))));
    if synced {
        let old = InMemory::new(server(ConflictPolicy::ServerAuthority), "ada");
        notes.lock().unwrap().put(&note("n1", "ada", "v0")).unwrap();
        SyncedCollection::sync_shared(&notes, &old).await.unwrap();
    }
    notes
}

// A server that is read from the start says nothing of a record that the
// filter does not want, and a deletion is passed over: the next write of it was
// based on nothing, and refused, though nobody else had written.
#[tokio::test]
async fn a_write_after_one_the_filter_does_not_want_is_based_on_it() {
    let given = || note("n1", "grace", "v1");
    for synced in [true, false] {
        for deletes in [true, false] {
            for when in ["push", "pull", "later"] {
                let case = format!("synced: {synced}, deletes: {deletes}, during: {when}");
                let notes = filtered_to_ada(synced).await;
                let link = InMemory::new(server(ConflictPolicy::ServerAuthority), "ada");
                if deletes {
                    notes.lock().unwrap().delete("n1");
                } else {
                    notes.lock().unwrap().put(&given()).unwrap();
                }
                let owner = if deletes { "ada" } else { "grace" };
                let again = move |notes: &mut SyncedCollection<Note>| {
                    notes.put(&note("n1", owner, "v2")).unwrap();
                };
                let busy = Busy::new(&link, &notes);
                let busy = match when {
                    "push" => busy.during_push(again),
                    "pull" => busy.during_pull(again),
                    _ => busy,
                };
                let report = SyncedCollection::sync_shared(&notes, &busy).await.unwrap();
                assert_eq!((report.sent, report.refused), (1, 0), "{case}");
                if when == "later" {
                    assert_eq!(notes.lock().unwrap().list(), [], "{case}");
                    again(&mut notes.lock().unwrap());
                }
                let report = SyncedCollection::sync_shared(&notes, &link).await.unwrap();
                assert_eq!((report.sent, report.refused), (1, 0), "{case}");
                assert_eq!(notes.lock().unwrap().conflicts(), [], "{case}");
            }
        }
    }
}

/// Pushes go to one server and pulls to another: the first was replaced.
struct Replaced {
    pushes: Busy,
    pulls: InMemory,
}

#[async_trait::async_trait]
impl SyncTransport for Replaced {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        self.pushes.push(push).await
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        self.pulls.pull(pull).await
    }
}

// The number a server gave is the one of somebody's write on another server.
#[tokio::test]
async fn a_write_is_not_based_on_the_number_another_server_gave() {
    for synced in [true, false] {
        let notes = filtered_to_ada(synced).await;
        let first = InMemory::new(server(ConflictPolicy::ServerAuthority), "ada");
        let second = InMemory::new(server(ConflictPolicy::ServerAuthority), "ada");
        let mut theirs = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(2)));
        theirs.put(&note("n1", "grace", "theirs")).unwrap();
        theirs.sync(&second).await.unwrap();

        notes.lock().unwrap().put(&note("n1", "grace", "v1")).unwrap();
        let pushes = Busy::new(&first, &notes)
            .during_push(|notes| notes.put(&note("n1", "grace", "v2")).unwrap());
        let replaced = Replaced { pushes, pulls: second.clone() };
        let report = SyncedCollection::sync_shared(&notes, &replaced).await.unwrap();
        assert_eq!((report.sent, report.refused), (1, 0), "synced: {synced}");
        let report = SyncedCollection::sync_shared(&notes, &second).await.unwrap();
        assert_eq!((report.sent, report.refused), (0, 1), "synced: {synced}");
        assert_eq!(notes.lock().unwrap().conflicts().len(), 1, "synced: {synced}");
        theirs.sync(&second).await.unwrap();
        assert_eq!(theirs.get("n1").unwrap().text, "theirs", "synced: {synced}");
    }
}

/// A server from before 2026-12: its answer to a push does not say the epoch.
struct Before(Busy);

#[async_trait::async_trait]
impl SyncTransport for Before {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        self.0.push(push).await.map(|reply| PushReply { epoch: 0, ..reply })
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        self.0.pull(pull).await
    }
}

// It is asked as before, and nothing is taken for its number that may be
// another's: the write is refused there still, and kept as a conflict.
#[tokio::test]
async fn a_server_that_does_not_say_its_epoch_is_synced_with_as_before() {
    for (owner, refused) in [("ada", 0), ("grace", 1)] {
        for synced in [true, false] {
            let notes = filtered_to_ada(synced).await;
            let link = InMemory::new(server(ConflictPolicy::ServerAuthority), "ada");
            notes.lock().unwrap().put(&note("n1", owner, "v1")).unwrap();
            let before = Before(
                Busy::new(&link, &notes)
                    .during_push(move |notes| notes.put(&note("n1", owner, "v2")).unwrap()),
            );
            SyncedCollection::sync_shared(&notes, &before).await.unwrap();
            let report = SyncedCollection::sync_shared(&notes, &before).await.unwrap();
            assert_eq!((report.sent, report.refused), (1 - refused, refused), "{owner}, {synced}");
            assert_eq!(notes.lock().unwrap().conflicts().len(), refused, "{owner}, {synced}");
        }
    }
}

// Given to someone else between the push and the first page, which is silent
// about it then: what was written here is not shown as if it were still so.
#[tokio::test]
async fn a_record_given_away_during_the_first_sync_is_not_shown() {
    for synced in [true, false] {
        let notes = filtered_to_ada(synced).await;
        let kept = server(ConflictPolicy::ServerAuthority);
        let link = InMemory::new(Arc::clone(&kept), "ada");
        notes.lock().unwrap().put(&note("n1", "ada", "v1")).unwrap();
        let busy = Busy::new(&link, &notes).during_pull(move |_| {
            let mut kept = kept.lock().unwrap();
            let change = Change {
                collection: "notes".into(),
                id: "n1".into(),
                value: Some(json!(note("n1", "grace", "theirs"))),
                stamp: Hlc::default(),
                version: 1,
                base: 1,
                sequence: 0,
            };
            let epoch = kept.epoch();
            let push =
                Push { changes: vec![change], versions: [("notes".to_owned(), 1)].into(), epoch };
            assert_eq!(kept.push("ada", push).unwrap().accepted.len(), 1);
        });
        SyncedCollection::sync_shared(&notes, &busy).await.unwrap();
        assert_eq!(notes.lock().unwrap().list(), [], "synced: {synced}");
        // Somebody else did write now.
        notes.lock().unwrap().put(&note("n1", "ada", "v2")).unwrap();
        let report = SyncedCollection::sync_shared(&notes, &link).await.unwrap();
        assert_eq!((report.sent, report.refused), (0, 1), "synced: {synced}");
    }
}

#[tokio::test]
async fn what_is_written_during_a_push_is_based_on_it_also_when_the_pull_fails() {
    let link = InMemory::new(server(ConflictPolicy::ServerAuthority), "ada");
    let notes = shared(1);
    notes.lock().unwrap().put(&note("n1", "ada", "v1")).unwrap();
    SyncedCollection::sync_shared(&notes, &link).await.unwrap();

    notes.lock().unwrap().put(&note("n1", "ada", "v2")).unwrap();
    let mut busy =
        Busy::new(&link, &notes).during_push(|notes| notes.put(&note("n1", "ada", "v3")).unwrap());
    busy.breaks = true;
    SyncedCollection::sync_shared(&notes, &busy).await.unwrap_err();
    let report = SyncedCollection::sync_shared(&notes, &link).await.unwrap();
    assert_eq!((report.sent, report.refused), (1, 0));
    assert_eq!(text(&notes, "n1").as_deref(), Some("v3"));
}

// Everything is read again for another filter, but from the same server: the
// copy a write was made on is still the server's.
#[tokio::test]
async fn what_is_written_while_another_filter_is_read_keeps_its_base() {
    let link = InMemory::new(server(ConflictPolicy::ServerAuthority), "ada");
    let mut before = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    before.put(&note("n1", "ada", "v1")).unwrap();
    before.sync(&link).await.unwrap();

    let mut filtered = SyncedCollection::new(Arc::new(HlcClock::new(1))).filtered(of("ada"));
    filtered.restore_unowned(before.snapshot().unwrap()).unwrap();
    let notes: Shared = Arc::new(Mutex::new(filtered));
    let busy =
        Busy::new(&link, &notes).during_pull(|notes| notes.put(&note("n1", "ada", "v2")).unwrap());
    let report = SyncedCollection::sync_shared(&notes, &busy).await.unwrap();
    assert_eq!((report.sent, report.refused), (0, 0));
    let report = SyncedCollection::sync_shared(&notes, &link).await.unwrap();
    assert_eq!((report.sent, report.refused), (1, 0));
}

#[tokio::test]
async fn an_answer_to_an_older_write_does_not_settle_the_newer_one() {
    let server = server(ConflictPolicy::ServerAuthority);
    let link = InMemory::new(Arc::clone(&server), "ada");
    let (notes, theirs) = (shared(1), shared(2));
    theirs.lock().unwrap().put(&note("n1", "ada", "theirs")).unwrap();
    SyncedCollection::sync_shared(&theirs, &link).await.unwrap();

    // Refused, while there is a newer one.
    notes.lock().unwrap().put(&note("n1", "ada", "mine")).unwrap();
    let busy = Busy::new(&link, &notes)
        .during_push(|notes| notes.put(&note("n1", "ada", "mine, longer")).unwrap());
    let report = SyncedCollection::sync_shared(&notes, &busy).await.unwrap();
    assert_eq!((report.sent, report.refused), (0, 0));
    assert_eq!(text(&notes, "n1").as_deref(), Some("mine, longer"));
    assert_eq!(notes.lock().unwrap().pending(), 1);
    // The newer one was not based on theirs either.
    let report = SyncedCollection::sync_shared(&notes, &link).await.unwrap();
    assert_eq!((report.sent, report.refused), (0, 1));
    assert_eq!(text(&notes, "n1").as_deref(), Some("theirs"));
    let conflicts = notes.lock().unwrap().conflicts();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].wrote, Wrote::Record(note("n1", "ada", "mine, longer")));

    // The server had taken it, and only its answer was lost.
    notes.lock().unwrap().put(&note("n2", "ada", "v1")).unwrap();
    let lost = LostAnswer(link.clone());
    SyncedCollection::sync_shared(&notes, &lost).await.unwrap_err();
    let busy =
        Busy::new(&link, &notes).during_push(|notes| notes.put(&note("n2", "ada", "v2")).unwrap());
    SyncedCollection::sync_shared(&notes, &busy).await.unwrap();
    let report = SyncedCollection::sync_shared(&notes, &link).await.unwrap();
    assert_eq!((report.sent, report.refused), (1, 0));

    // Too large as it was, and shortened since.
    let narrow = Arc::new(Narrow::new(&server, 1_000));
    notes.lock().unwrap().put(&note("n3", "ada", &"x".repeat(2_000))).unwrap();
    let shortens = Shortens(Arc::clone(&narrow), Arc::clone(&notes));
    SyncedCollection::sync_shared(&notes, &shortens).await.unwrap();
    assert!(notes.lock().unwrap().too_large().is_empty());
    let report = SyncedCollection::sync_shared(&notes, &*narrow).await.unwrap();
    assert_eq!((report.sent, notes.lock().unwrap().pending()), (1, 0));
}

/// Hands each push on, and loses the answer.
struct LostAnswer(InMemory);

#[async_trait::async_trait]
impl SyncTransport for LostAnswer {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        self.0.push(push).await?;
        Err(SyncError::Unreachable("the answer was lost".into()))
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        self.0.pull(pull).await
    }
}

/// The person shortens the note `n3` while it is on its way.
struct Shortens(Arc<Narrow>, Shared);

#[async_trait::async_trait]
impl SyncTransport for Shortens {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        self.1.lock().unwrap().put(&note("n3", "ada", "short")).unwrap();
        self.0.push(push).await
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        self.0.pull(pull).await
    }
}

#[tokio::test]
async fn syncs_of_one_collection_take_turns() {
    let server = server(ConflictPolicy::ServerAuthority);
    let link = InMemory::new(Arc::clone(&server), "ada");
    let notes = shared(1);
    notes.lock().unwrap().put(&note("n1", "ada", "v1")).unwrap();
    let busy = Busy::new(&link, &notes);
    let (first, second) = tokio::join!(
        SyncedCollection::sync_shared(&notes, &busy),
        SyncedCollection::sync_shared(&notes, &busy),
    );
    assert_eq!((first.unwrap().sent, second.unwrap()), (1, SyncReport::default()));
    assert_eq!(busy.asked.load(std::sync::atomic::Ordering::SeqCst), 3, "a push and two pulls");

    // One that is given up leaves its turn to the next.
    let mut given_up = Box::pin(SyncedCollection::sync_shared(&notes, &busy));
    std::future::poll_fn(|context| {
        assert!(given_up.as_mut().poll(context).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    drop(given_up);
    let next = SyncedCollection::sync_shared(&notes, &link);
    tokio::time::timeout(Duration::from_secs(10), next).await.unwrap().unwrap();
}

// Another person signs in while a request of the first one's is under way.
#[tokio::test]
async fn a_collection_put_in_the_place_of_another_gets_none_of_its_answers() {
    let server = server(ConflictPolicy::ServerAuthority);
    let link = InMemory::new(Arc::clone(&server), "ada");
    let theirs = || {
        let mut file = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(2)));
        file.put(&note("n2", "grace", "hers")).unwrap();
        let mut opened = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(2)));
        opened.restore_unowned(file.snapshot().unwrap()).unwrap();
        opened
    };
    let mine = || {
        let notes = shared(1);
        let saved = notes.lock().unwrap().snapshot().unwrap();
        notes.lock().unwrap().restore_unowned(saved).unwrap();
        notes.lock().unwrap().put(&note("n1", "ada", "mine")).unwrap();
        notes
    };
    for pushes in [true, false] {
        let (notes, opened) = (mine(), theirs());
        let busy = Busy::new(&link, &notes);
        let busy = if pushes {
            busy.during_push(move |notes| *notes = opened)
        } else {
            busy.during_pull(move |notes| *notes = opened)
        };
        // The second one waits for the turn of a collection that is gone then.
        let (first, second) = tokio::join!(
            SyncedCollection::sync_shared(&notes, &busy),
            SyncedCollection::sync_shared(&notes, &busy),
        );
        first.unwrap();
        assert_eq!(second.unwrap(), SyncReport::default());
        let asked = busy.asked.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(asked, if pushes { 1 } else { 2 }, "nothing is sent for the new one");
        let notes = notes.lock().unwrap();
        assert_eq!((ids(&notes), notes.pending(), notes.epoch()), (vec!["n2".to_owned()], 1, 0));
    }
    let mut ada = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(3)));
    ada.sync(&link).await.unwrap();
    assert_eq!(ids(&ada), ["n1"], "and none of hers is on the server as Ada's");
}

// Review of the mends for security: the first person's sync went on after the
// next one had been named, over the first one's transport. It read her records
// into his copy, and sent what he had written by then as hers.
#[tokio::test]
async fn naming_another_owner_ends_the_sync_of_the_one_before() {
    let link = InMemory::new(server(ConflictPolicy::ServerAuthority), "ada");
    for pushes in [true, false] {
        let notes = shared(1);
        notes.lock().unwrap().set_owner("ada");
        notes.lock().unwrap().put(&note("n1", "ada", "mine")).unwrap();
        let his = |notes: &mut SyncedCollection<Note>| {
            notes.set_owner("bob");
            notes.put(&note("n2", "bob", "his")).unwrap();
        };
        let busy = Busy::new(&link, &notes);
        let busy = if pushes { busy.during_push(his) } else { busy.during_pull(his) };
        // The second one waits for its turn, and is Ada's as well.
        let (first, second) = tokio::join!(
            SyncedCollection::sync_shared(&notes, &busy),
            SyncedCollection::sync_shared(&notes, &busy),
        );
        first.unwrap();
        assert_eq!(second.unwrap(), SyncReport::default());
        let asked = busy.asked.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(asked, if pushes { 1 } else { 2 }, "nothing is asked for him as her");
        let notes = notes.lock().unwrap();
        assert_eq!((ids(&notes), notes.pending(), notes.epoch()), (vec!["n2".to_owned()], 1, 0));
    }
    let mut ada = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(3)));
    ada.sync(&link).await.unwrap();
    assert_eq!(ids(&ada), ["n1"], "and none of his is on the server as hers");
}

#[tokio::test]
async fn an_answer_from_before_a_restore_is_not_taken() {
    let server = server(ConflictPolicy::ServerAuthority);
    let link = InMemory::new(Arc::clone(&server), "ada");
    let (notes, theirs) = (shared(1), shared(2));
    let empty = notes.lock().unwrap().snapshot().unwrap();
    theirs.lock().unwrap().put(&note("n1", "ada", "v1")).unwrap();
    SyncedCollection::sync_shared(&theirs, &link).await.unwrap();
    SyncedCollection::sync_shared(&notes, &link).await.unwrap();
    theirs.lock().unwrap().put(&note("n2", "ada", "v1")).unwrap();
    SyncedCollection::sync_shared(&theirs, &link).await.unwrap();

    let busy =
        Busy::new(&link, &notes).during_pull(move |notes| notes.restore_unowned(empty).unwrap());
    let report = SyncedCollection::sync_shared(&notes, &busy).await.unwrap();
    assert_eq!(report.received, 2, "both are read for the copy that was restored");
    assert_eq!(notes.lock().unwrap().list(), theirs.lock().unwrap().list());
}

// A snapshot said nothing of whose it was. The next person at the device saw
// the first one's records, and the next sync sent the first one's edits as
// theirs.
#[tokio::test]
async fn a_snapshot_is_taken_by_nobody_but_its_owner() {
    let server =
        SyncServer::new().collection::<Note>(ConflictPolicy::LastWriterWins, 1, Access::Owner);
    let server = Arc::new(Mutex::new(server));
    let of = |owner: Option<&str>| {
        let mut notes = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
        if let Some(owner) = owner {
            notes.set_owner(owner);
        }
        notes
    };
    let mut ada = of(Some("ada"));
    ada.put(&note("n1", "ada", "sent")).unwrap();
    ada.sync(&InMemory::new(Arc::clone(&server), "ada")).await.unwrap();
    ada.put(&note("n2", "ada", "not sent yet")).unwrap();
    let kept = ada.snapshot().unwrap();

    let mut bob = of(Some("bob"));
    assert_eq!(bob.restore(kept.clone()), Err(SyncError::AnotherOwner));
    assert_eq!(bob.restore_unowned(kept.clone()), Err(SyncError::AnotherOwner), "it does say");
    assert_eq!(of(None).restore(kept.clone()), Err(SyncError::AnotherOwner));
    assert_eq!((bob.list(), bob.pending()), (vec![], 0));
    bob.sync(&InMemory::new(Arc::clone(&server), "bob")).await.unwrap();
    bob.put(&note("n1", "bob", "his")).unwrap();
    bob.sync(&InMemory::new(Arc::clone(&server), "bob")).await.unwrap();
    assert_eq!(bob.list(), [note("n1", "bob", "his")]);

    // Hers is all there when she comes back, and goes out as hers.
    let mut again = of(Some("ada"));
    again.restore(kept).unwrap();
    assert_eq!((again.list().len(), again.pending()), (2, 1));
    again.sync(&InMemory::new(Arc::clone(&server), "ada")).await.unwrap();
    assert_eq!((again.list().len(), again.pending()), (2, 0));

    // One made before anybody was named is nobody's in particular.
    let mut early = of(None);
    early.put(&note("n9", "ada", "early")).unwrap();
    let unowned = early.snapshot().unwrap();
    assert_eq!(bob.restore(unowned.clone()), Err(SyncError::NoOwner));
    assert_eq!(bob.list(), [note("n1", "bob", "his")]);
    // Nor is it taken in silence where nobody is named: an application that
    // people sign in to, and that forgot to say who, would show it to anybody.
    let mut nobody = of(None);
    let refused = nobody.restore(unowned.clone()).unwrap_err();
    assert_eq!(refused, SyncError::NoOwner);
    let said = refused.to_string();
    assert!(said.contains("`set_owner`") && said.contains("`restore_unowned`"), "{said}");
    assert_eq!((nobody.list(), nobody.pending()), (vec![], 0));
    nobody.restore_unowned(unowned.clone()).unwrap();
    assert_eq!(nobody.list(), [note("n9", "ada", "early")]);
    again.restore_unowned(unowned).unwrap();
    assert_eq!(again.list(), [note("n9", "ada", "early")]);
}

// As `QueryClient::set_owner` has it.
#[tokio::test]
async fn naming_the_first_owner_keeps_what_is_there_and_another_one_starts_over() {
    let server =
        SyncServer::new().collection::<Note>(ConflictPolicy::LastWriterWins, 1, Access::Owner);
    let server = Arc::new(Mutex::new(server));
    let mut notes = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    notes.put(&note("n1", "ada", "before she signed in")).unwrap();
    notes.set_owner("ada");
    notes.set_owner("ada");
    assert_eq!((notes.list().len(), notes.pending()), (1, 1));
    notes.sync(&InMemory::new(Arc::clone(&server), "ada")).await.unwrap();
    notes.put(&note("n2", "ada", "not sent")).unwrap();

    notes.set_owner("bob");
    assert_eq!((notes.list(), notes.pending(), notes.cursor()), (vec![], 0, 0));
    notes.sync(&InMemory::new(Arc::clone(&server), "bob")).await.unwrap();
    assert_eq!(notes.list(), []);
}
