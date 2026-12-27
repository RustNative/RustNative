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

use rustnative_sync::{
    Access, ConflictPolicy, Hlc, HlcClock, Pull, PullReply, Push, PushReply, Record, SyncServer,
    SyncedCollection, Wait, Waited,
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

#[test]
fn snapshot_v1_still_restores() {
    let frozen: Value =
        serde_json::from_str(include_str!("fixtures/replica/snapshot-v1.json")).unwrap();
    let mut notes = SyncedCollection::<Note>::new(Arc::new(HlcClock::new(1)));
    notes.restore(frozen.clone()).unwrap();
    assert_eq!(notes.get("n1"), Some(note("n1", "Buy milk")));
    assert_eq!(notes.get("n2"), Some(note("n2", "Call Grace")));
    assert_eq!(notes.pending(), 1, "the unsent write is still to be sent");
    assert_eq!(notes.snapshot().unwrap(), frozen, "it writes back what it read");
}

#[test]
fn protocol_v1_bodies_still_read_and_write_the_same() {
    let frozen: Value = serde_json::from_str(include_str!("fixtures/protocol/v1.json")).unwrap();
    let push: Push = serde_json::from_value(frozen["push"].clone()).unwrap();
    assert_eq!(push.epoch, 3);
    assert_eq!(push.changes[0].stamp, Hlc { wall: 1_700_000_000_500, counter: 1, replica: 1 });
    let reply: PushReply = serde_json::from_value(frozen["push_reply"].clone()).unwrap();
    assert_eq!(reply.accepted[0].sequence, 6);
    assert_eq!(reply.refused[0].value, None, "a refusal it may not see reads as a deletion");
    let pull: Pull = serde_json::from_value(frozen["pull"].clone()).unwrap();
    assert_eq!((pull.since, pull.epoch), (5, 3));
    assert_eq!(pull.filter.as_ref().unwrap().value, json!("ada"));
    let changes: PullReply = serde_json::from_value(frozen["pull_reply"].clone()).unwrap();
    assert!(matches!(changes, PullReply::Changes { cursor: 7, more: true, reset: false, .. }));
    let upgrade: PullReply = serde_json::from_value(frozen["pull_reply_upgrade"].clone()).unwrap();
    assert_eq!(upgrade, PullReply::NeedsUpgrade { minimum: 2 });
    for (key, value) in [
        ("push", serde_json::to_value(&push).unwrap()),
        ("push_reply", serde_json::to_value(&reply).unwrap()),
        ("pull", serde_json::to_value(&pull).unwrap()),
        ("pull_reply", serde_json::to_value(&changes).unwrap()),
        ("pull_reply_upgrade", serde_json::to_value(&upgrade).unwrap()),
    ] {
        assert_eq!(value, frozen[key], "{key} writes back what it read");
    }
}

// Version 1's was a number, answered to a `GET` (L9-F27).
#[test]
fn wait_v2_bodies_still_read_and_write_the_same() {
    let frozen: Value =
        serde_json::from_str(include_str!("fixtures/protocol/wait-v2.json")).unwrap();
    let wait: Wait = serde_json::from_value(frozen["wait"].clone()).unwrap();
    assert_eq!((wait.collection.as_str(), wait.since, wait.epoch), ("notes", 7, 3));
    let waited: Waited = serde_json::from_value(frozen["waited"].clone()).unwrap();
    assert_eq!(waited, Waited { epoch: 3, sequence: 9 });
    assert_eq!(serde_json::to_value(&wait).unwrap(), frozen["wait"]);
    assert_eq!(serde_json::to_value(waited).unwrap(), frozen["waited"]);
}

#[test]
fn server_records_v1_are_still_served() {
    let db = rustnative_server::db::Db::memory("sync-server-v1", 2).unwrap();
    db.writer().unwrap().execute_batch(include_str!("fixtures/replica/server-v1.sql")).unwrap();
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

    db.writer().unwrap().execute("UPDATE _sync_server SET format = 2", []).unwrap();
    let later = everyone(SyncServer::new()).with_database(db).err().unwrap().to_string();
    assert!(later.contains("format 2"), "{later}");
}
