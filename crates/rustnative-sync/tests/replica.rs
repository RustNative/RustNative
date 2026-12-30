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
    Pull, PullReply, Push, PushReply, Record, SyncError, SyncServer, SyncTransport,
    SyncedCollection,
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
    again.restore(notes.snapshot().unwrap()).unwrap();
    assert!(again.too_large().is_empty());
    again.sync(&link).await.unwrap();
    assert_eq!(again.too_large().len(), 1);

    // Nor is one named that the restored copy may not have.
    again.restore(again.snapshot().unwrap()).unwrap();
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
        notes.restore(from.snapshot().unwrap()).unwrap();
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
