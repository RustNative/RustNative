//! The sync server decides who reads and writes each record, bounds the
//! conflict metadata a client sends, keeps clients seeing through its own
//! restart, and settles every write it is sent (L9-F27, L9-F28, L9-F34).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rustnative_sync::replica::{Access, Operation};
use rustnative_sync::{
    Change, ConflictPolicy, Hlc, HlcClock, InMemory, Pull, PullReply, Push, Record, SyncError,
    SyncServer, SyncedCollection,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Note {
    id: String,
    text: String,
}

impl Record for Note {
    const COLLECTION: &'static str = "notes";
    fn id(&self) -> String {
        self.id.clone()
    }
}

fn note(id: &str, text: &str) -> Note {
    Note { id: id.into(), text: text.into() }
}

fn server(policy: ConflictPolicy, access: Access) -> Arc<Mutex<SyncServer>> {
    Arc::new(Mutex::new(SyncServer::new().collection::<Note>(policy, 1, access)))
}

fn replica(id: u64) -> SyncedCollection<Note> {
    SyncedCollection::new(Arc::new(HlcClock::new(id)))
}

fn change(id: &str, text: &str, stamp: Hlc, base: u64) -> Change {
    Change {
        collection: "notes".into(),
        id: id.into(),
        value: Some(json!({ "id": id, "text": text })),
        stamp,
        version: 1,
        base,
        sequence: 0,
    }
}

// L9-F27; review M3: under `Owner`, ids are per principal, so a write to
// an id someone else uses is answered exactly like a write to an unused one.
#[tokio::test]
async fn another_user_can_neither_read_nor_overwrite_an_owners_record() {
    for policy in [ConflictPolicy::ServerAuthority, ConflictPolicy::LastWriterWins] {
        let server = server(policy, Access::Owner);
        let (alice_link, mallory_link) = (
            InMemory::new(Arc::clone(&server), "alice"),
            InMemory::new(Arc::clone(&server), "mallory"),
        );
        let (mut alice, mut mallory) = (replica(1), replica(2));
        alice.put(&note("n1", "alice's secret")).unwrap();
        alice.sync(&alice_link).await.unwrap();

        mallory.sync(&mallory_link).await.unwrap();
        assert_eq!(mallory.list(), Vec::new(), "mallory reads nothing of alice's");

        mallory.put(&note("n1", "pwned")).unwrap();
        mallory.put(&note("unused", "x")).unwrap();
        let report = mallory.sync(&mallory_link).await.unwrap();
        assert_eq!((report.sent, report.refused), (2, 0), "a taken id reads as a free one");
        assert_eq!(mallory.get("n1").unwrap().text, "pwned", "in mallory's own namespace");

        alice.sync(&alice_link).await.unwrap();
        assert_eq!(alice.get("n1").unwrap().text, "alice's secret", "alice's is untouched");
        assert_eq!(alice.get("unused"), None);
        alice.put(&note("n1", "alice's edit")).unwrap();
        let report = alice.sync(&alice_link).await.unwrap();
        assert_eq!(report.sent, 1, "the owner can still write");
        assert_eq!(alice.get("n1").unwrap().text, "alice's edit");
    }
}

// L9-F27
#[tokio::test]
async fn an_access_rule_can_share_a_collection() {
    let rule: Access = Access::Rule(Arc::new(|principal: &str, owner: &str, operation| {
        principal == owner || (operation == Operation::Read && principal == "grace")
    }));
    let server = server(ConflictPolicy::LastWriterWins, rule);
    let (ada_link, grace_link) =
        (InMemory::new(Arc::clone(&server), "ada"), InMemory::new(Arc::clone(&server), "grace"));
    let (mut ada, mut grace) = (replica(1), replica(2));
    ada.put(&note("n1", "shared")).unwrap();
    ada.sync(&ada_link).await.unwrap();
    grace.sync(&grace_link).await.unwrap();
    assert_eq!(grace.get("n1").unwrap().text, "shared", "grace may read");
    grace.put(&note("n1", "grace's edit")).unwrap();
    let report = grace.sync(&grace_link).await.unwrap();
    assert_eq!(report.refused, 1, "but not write");
    assert_eq!(grace.get("n1").unwrap().text, "shared", "she gets the server's copy back");
}

// L9-F27: the client's `base` is checked against the record's sequence.
#[test]
fn a_forged_base_does_not_win_under_server_authority() {
    let server = server(ConflictPolicy::ServerAuthority, Access::Owner);
    let mut server = server.lock().unwrap();
    let push = |changes| Push { changes, versions: BTreeMap::new(), epoch: 0 };
    let first = server.push("ada", push(vec![change("n1", "v1", Hlc::default(), 0)]));
    let current = first.accepted[0].sequence;
    let second = server.push("ada", push(vec![change("n1", "v2", Hlc::default(), current)]));
    assert_eq!(second.accepted.len(), 0, "a push from another epoch is not trusted");

    let epoch = match server.pull("ada", &pull(0, 0)) {
        PullReply::Changes { epoch, .. } => epoch,
        PullReply::NeedsUpgrade { .. } => unreachable!(),
    };
    let push = |changes| Push { changes, versions: BTreeMap::new(), epoch };
    let accepted = server.push("ada", push(vec![change("n1", "v2", Hlc::default(), current)]));
    assert_eq!(accepted.accepted.len(), 1, "a write based on the current copy is accepted");
    let forged = server.push("ada", push(vec![change("n1", "stale", Hlc::default(), u64::MAX)]));
    assert_eq!(forged.accepted.len(), 0, "a base the server never issued is refused");
    assert_eq!(forged.refused[0].value.as_ref().unwrap()["text"], "v2");
}

fn pull(since: u64, epoch: u64) -> Pull {
    Pull { collection: "notes".into(), since, filter: None, version: 1, epoch }
}

// L9-F27, L9-F12: a writer's stamp is clamped to the server's time plus
// its drift bound, so a forged far-future stamp wins for that long at most.
#[tokio::test]
async fn a_forged_stamp_wins_for_the_drift_bound_at_most() {
    let time = rustnative_core::ManualClock::new();
    let epoch = std::time::Duration::from_secs(1_700_000_000);
    let server = Arc::new(Mutex::new(
        SyncServer::new()
            .with_clock(HlcClock::with_clock(0, Arc::new(time.clone()), epoch))
            .collection::<Note>(ConflictPolicy::LastWriterWins, 1, Access::Owner),
    ));
    let forged = Hlc { wall: u64::MAX - 1, counter: u32::MAX, replica: 666 };
    let reply = server.lock().unwrap().push(
        "ada",
        Push {
            changes: vec![change("n1", "forged", forged, 0)],
            versions: BTreeMap::new(),
            epoch: 0,
        },
    );
    let kept = reply.accepted[0].stamp;
    assert_eq!(kept.wall, 1_700_000_000_000 + 60_000, "clamped to now plus the bound");

    let link = InMemory::new(Arc::clone(&server), "ada");
    let mut ada = SyncedCollection::<Note>::new(Arc::new(HlcClock::with_clock(
        1,
        Arc::new(time.clone()),
        epoch,
    )));
    // A writer that has not seen the forged stamp writes before it...
    ada.put(&note("n1", "within the bound")).unwrap();
    assert_eq!(ada.sync(&link).await.unwrap().refused, 1, "inside the bound it still wins");

    time.advance(std::time::Duration::from_secs(61));
    ada.put(&note("n1", "after the bound")).unwrap();
    let report = ada.sync(&link).await.unwrap();
    assert_eq!(report.sent, 1, "once the bound has passed, an honest write wins");
    assert_eq!(ada.get("n1").unwrap().text, "after the bound");
}

// L9-F28; review I1: after a restart a replica sends only its own writes
// not yet accepted, never its copies of what the server lost (they may be
// stale, deleted since, or another principal's).
#[tokio::test]
async fn a_restarted_server_does_not_leave_clients_blind() {
    let server = server(ConflictPolicy::LastWriterWins, Access::Everyone);
    let (alice_link, bob_link) =
        (InMemory::new(Arc::clone(&server), "alice"), InMemory::new(Arc::clone(&server), "bob"));
    let (mut alice, mut bob) = (replica(1), replica(2));
    alice.put(&note("shared", "v1")).unwrap();
    alice.put(&note("doomed", "deleted later")).unwrap();
    alice.sync(&alice_link).await.unwrap();
    bob.sync(&bob_link).await.unwrap();
    // Alice moves on; bob's copies go stale.
    alice.put(&note("shared", "v2")).unwrap();
    alice.delete("doomed");
    alice.sync(&alice_link).await.unwrap();
    // Bob writes offline, so this write is pending across the restart.
    bob_link.set_online(false);
    bob.put(&note("bob's", "written before the restart")).unwrap();
    assert!(bob.sync(&bob_link).await.is_err());

    *server.lock().unwrap() =
        SyncServer::new().collection::<Note>(ConflictPolicy::LastWriterWins, 1, Access::Everyone);
    bob_link.set_online(true);
    bob.sync(&bob_link).await.unwrap();
    let report = alice.sync(&alice_link).await.unwrap();
    assert_eq!(report.received, 1, "bob's pending write reaches alice");
    assert_eq!(alice.get("bob's").unwrap().text, "written before the restart");
    for (who, replica) in [("alice", &alice), ("bob", &bob)] {
        assert_eq!(replica.pending(), 0, "{who} resends nothing it did not write");
        assert_eq!(replica.get("shared"), None, "{who} does not bring back a lost copy");
        assert_eq!(replica.get("doomed"), None, "{who} does not resurrect a deletion");
    }
    bob.sync(&bob_link).await.unwrap();
    assert_eq!(alice.list(), bob.list(), "both mirror the new server");
    assert_eq!(server.lock().unwrap().sequence(), 1, "the new server holds bob's write only");
}

// L9-F34: a pull is paged; a replica still receives everything.
#[tokio::test]
async fn a_pull_is_paged_and_a_replica_still_receives_everything() {
    let server = server(ConflictPolicy::LastWriterWins, Access::Owner);
    let link = InMemory::new(Arc::clone(&server), "ada");
    let mut writer = replica(1);
    for index in 0..2_500 {
        writer.put(&note(&format!("n{index:04}"), "x")).unwrap();
    }
    assert_eq!(writer.sync(&link).await.unwrap().sent, 2_500);

    match server.lock().unwrap().pull("ada", &pull(0, 0)) {
        PullReply::Changes { changes, more, .. } => {
            assert!(changes.len() <= 1_000, "one page: {}", changes.len());
            assert!(more);
        }
        PullReply::NeedsUpgrade { .. } => unreachable!(),
    }
    let mut reader = replica(2);
    assert_eq!(reader.sync(&link).await.unwrap().received, 2_500);
    assert_eq!(reader.list().len(), 2_500);
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Unserved {
    id: String,
}

impl Record for Unserved {
    const COLLECTION: &'static str = "unserved";
    fn id(&self) -> String {
        self.id.clone()
    }
}

// L9-F34: a write the server cannot take is refused, not resent forever.
#[tokio::test]
async fn a_write_to_an_unknown_collection_is_settled() {
    let server = server(ConflictPolicy::LastWriterWins, Access::Owner);
    let link = InMemory::new(server, "ada");
    let mut stray = SyncedCollection::<Unserved>::new(Arc::new(HlcClock::new(1)));
    stray.put(&Unserved { id: "x".into() }).unwrap();
    let report = stray.sync(&link).await.unwrap();
    assert_eq!((report.sent, report.refused), (0, 1));
    assert_eq!(stray.pending(), 0);
}

// L9-F34: a snapshot that cannot be read is an error, not silently ignored.
#[test]
fn restoring_an_unreadable_snapshot_is_an_error() {
    let mut collection = replica(1);
    collection.put(&note("n1", "kept")).unwrap();
    let error = collection.restore(json!({ "records": "typed" })).unwrap_err();
    assert!(matches!(error, SyncError::Decode(_)), "{error:?}");
    assert!(!error.to_string().contains("typed"), "{error}");
    assert_eq!(collection.get("n1").unwrap().text, "kept", "the local copy is untouched");
    let snapshot = collection.snapshot().unwrap();
    let mut restored = replica(1);
    restored.restore(snapshot).unwrap();
    assert_eq!(restored.get("n1").unwrap().text, "kept");
}
