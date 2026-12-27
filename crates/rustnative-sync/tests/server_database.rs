//! A sync server that keeps its records in the server's database goes on
//! after a restart, and shares them with the others on it (L9-F28).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::{Arc, Mutex};

use rustnative_server::db::Db;
use rustnative_sync::replica::{Access, Operation};
use rustnative_sync::{
    ConflictPolicy, HlcClock, InMemory, Record, SyncError, SyncServer, SyncedCollection, Wait,
};
use serde::{Deserialize, Serialize};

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

fn replica(id: u64) -> SyncedCollection<Note> {
    SyncedCollection::new(Arc::new(HlcClock::new(id)))
}

/// A server on `db`, as one that starts now.
fn start(db: &Db, policy: ConflictPolicy, access: Access) -> Arc<Mutex<SyncServer>> {
    let server = SyncServer::new().collection::<Note>(policy, 1, access);
    Arc::new(Mutex::new(server.with_database(db.clone()).unwrap()))
}

// L9-F28
#[tokio::test]
async fn a_server_with_a_database_goes_on_after_a_restart() {
    let db = Db::memory("sync-restart", 2).unwrap();
    let first = start(&db, ConflictPolicy::ServerAuthority, Access::Owner);
    let mut laptop = replica(1);
    laptop.put(&note("n1", "v1")).unwrap();
    laptop.put(&note("n2", "gone")).unwrap();
    laptop.sync(&InMemory::new(Arc::clone(&first), "ada")).await.unwrap();
    laptop.delete("n2");
    laptop.sync(&InMemory::new(Arc::clone(&first), "ada")).await.unwrap();
    let (epoch, cursor) = (laptop.epoch(), laptop.cursor());
    drop(first);

    let again = start(&db, ConflictPolicy::ServerAuthority, Access::Owner);
    let link = InMemory::new(Arc::clone(&again), "ada");
    let report = laptop.sync(&link).await.unwrap();
    assert_eq!((report.received, laptop.epoch(), laptop.cursor()), (0, epoch, cursor));
    laptop.put(&note("n1", "v2")).unwrap();
    assert_eq!(laptop.sync(&link).await.unwrap().sent, 1, "its base is still the record's");
    assert!(laptop.cursor() > cursor, "the numbers go on");

    let mut phone = replica(2);
    phone.sync(&link).await.unwrap();
    assert_eq!(phone.list(), vec![note("n1", "v2")], "all of it, the deletion too");
    let mut stranger = replica(3);
    stranger.sync(&InMemory::new(again, "mallory")).await.unwrap();
    assert_eq!(stranger.list(), Vec::new(), "whose it is was stored too");
}

// U11 review r5: with the records gone, whoever sent an id first after the
// restart owned it.
#[tokio::test]
async fn a_write_sent_again_after_a_restart_keeps_its_first_owner() {
    let own_writes = || {
        Access::Rule(Arc::new(|principal: &str, owner: &str, operation| {
            operation == Operation::Read || principal == owner
        }))
    };
    let db = Db::memory("sync-owner", 2).unwrap();
    let first = start(&db, ConflictPolicy::LastWriterWins, own_writes());
    let mut ada = replica(1);
    ada.put(&note("n1", "ada's")).unwrap();
    let unsent = ada.snapshot().unwrap();
    ada.sync(&InMemory::new(first, "ada")).await.unwrap();

    let again = start(&db, ConflictPolicy::LastWriterWins, own_writes());
    let mut grace = replica(2);
    grace.put(&note("n1", "grace's")).unwrap();
    let report = grace.sync(&InMemory::new(Arc::clone(&again), "grace")).await.unwrap();
    assert_eq!((report.sent, report.refused), (0, 1), "the id is ada's");
    assert_eq!(grace.get("n1").unwrap().text, "ada's");

    // The answer to ada's write was lost: she sends it again.
    let link = InMemory::new(again, "ada");
    ada.restore(unsent).unwrap();
    ada.sync(&link).await.unwrap();
    assert_eq!((ada.pending(), ada.get("n1").unwrap().text.as_str()), (0, "ada's"));
    ada.put(&note("n1", "still ada's")).unwrap();
    assert_eq!(ada.sync(&link).await.unwrap().sent, 1);
}

// L9-F28: an older copy of the records was put back, in the same epoch.
#[tokio::test]
async fn a_replica_that_read_past_what_is_stored_reads_it_again() {
    let db = Db::memory("sync-older", 2).unwrap();
    let link = InMemory::new(start(&db, ConflictPolicy::ServerAuthority, Access::Owner), "ada");
    let mut laptop = replica(1);
    for id in ["n1", "n2"] {
        laptop.put(&note(id, "x")).unwrap();
        laptop.sync(&link).await.unwrap();
    }
    db.writer().unwrap().execute("DELETE FROM _sync_records WHERE id = 'n2'", []).unwrap();
    laptop.sync(&link).await.unwrap();
    assert_eq!((laptop.cursor(), laptop.list()), (1, vec![note("n1", "x")]));
}

// U51 S2: a wait of such a replica ended as if nothing had happened.
#[tokio::test]
async fn a_wait_past_what_is_stored_says_to_read_again() {
    let every: Access = Access::Rule(Arc::new(|_: &str, _: &str, _| true));
    for (name, access) in [("own", Access::Owner), ("all", Access::Everyone), ("rule", every)] {
        let db = Db::memory(&format!("sync-wait-{name}"), 2).unwrap();
        let server = start(&db, ConflictPolicy::LastWriterWins, access);
        let mut ada = replica(1);
        ada.put(&note("n1", "x")).unwrap();
        ada.sync(&InMemory::new(Arc::clone(&server), "ada")).await.unwrap();
        let server = server.lock().unwrap();
        let newest = |since| {
            let wait = Wait { collection: "notes".into(), since, epoch: server.epoch() };
            server.newest("ada", &wait).unwrap().sequence
        };
        assert_eq!((newest(0), newest(1)), (1, 1), "{name}");
        assert_ne!(newest(2), 2, "{name}: it has read what is not there");
    }
}

// U51 S3: each waiter decoded every record that it may not read, and one
// that does not decode failed them all.
#[tokio::test]
async fn a_record_that_a_principal_may_not_read_is_not_decoded_for_it() {
    let db = Db::memory("sync-foreign", 2).unwrap();
    let own = Access::Rule(Arc::new(|principal: &str, owner: &str, _| principal == owner));
    let server = start(&db, ConflictPolicy::LastWriterWins, own);
    let (ada, grace) =
        (InMemory::new(Arc::clone(&server), "ada"), InMemory::new(Arc::clone(&server), "grace"));
    let (mut hers, mut theirs) = (replica(1), replica(2));
    hers.put(&note("n1", "ada's")).unwrap();
    hers.sync(&ada).await.unwrap();
    theirs.put(&note("n2", "grace's")).unwrap();
    theirs.sync(&grace).await.unwrap();
    let broken = "UPDATE _sync_records SET change = 'broken' WHERE id = 'n2'";
    assert_eq!(db.writer().unwrap().execute(broken, []).unwrap(), 1);

    let mut again = replica(3);
    again.sync(&ada).await.unwrap();
    assert_eq!(again.list(), vec![note("n1", "ada's")]);
    let newest = |principal: &str| {
        let server = server.lock().unwrap();
        let wait = Wait { collection: "notes".into(), since: 0, epoch: server.epoch() };
        server.newest(principal, &wait).map(|waited| waited.sequence)
    };
    assert_eq!(newest("ada"), Ok(1));
    assert_eq!(newest("grace"), Ok(2), "to say that it is there, it is not read");
    assert!(replica(4).sync(&grace).await.is_err(), "its owner is told");
}

// U51 S5: they were dropped without a word.
#[tokio::test]
async fn a_server_that_has_records_is_not_given_a_database() {
    let server =
        SyncServer::new().collection::<Note>(ConflictPolicy::LastWriterWins, 1, Access::Owner);
    let server = Arc::new(Mutex::new(server));
    let mut ada = replica(1);
    ada.put(&note("n1", "x")).unwrap();
    ada.sync(&InMemory::new(Arc::clone(&server), "ada")).await.unwrap();
    let server = Arc::into_inner(server).unwrap().into_inner().unwrap();
    let error = server.with_database(Db::memory("sync-late", 2).unwrap()).err().unwrap();
    assert!(error.to_string().contains("before the first push"), "{error}");
}

// L9-F28: a write is accepted when it is stored, and a push is stored whole.
#[tokio::test]
async fn a_push_the_database_refuses_is_accepted_in_no_part() {
    let db = Db::memory("sync-refused", 2).unwrap();
    let server = start(&db, ConflictPolicy::LastWriterWins, Access::Owner);
    let woken = server.lock().unwrap().subscribe("ada", "notes").unwrap();
    let full = "CREATE TRIGGER full BEFORE INSERT ON _sync_records WHEN NEW.id = 'n2'
                BEGIN SELECT RAISE(ABORT, 'full'); END";
    db.writer().unwrap().execute_batch(full).unwrap();
    let link = InMemory::new(server, "ada");
    let mut ada = replica(1);
    ada.put(&note("n1", "x")).unwrap();
    ada.put(&note("n2", "x")).unwrap();
    let error = ada.sync(&link).await.unwrap_err();
    assert!(matches!(&error, SyncError::Unreachable(why) if why.contains("full")), "{error}");
    assert_eq!(ada.pending(), 2, "both are still to be sent");
    assert!(!woken.has_changed().unwrap(), "and nobody was told");
    let count = "SELECT count(*) FROM _sync_records";
    let stored: i64 = db.get().unwrap().query_row(count, [], |row| row.get(0)).unwrap();
    assert_eq!(stored, 0, "n1 was not stored without n2");

    db.writer().unwrap().execute_batch("DROP TRIGGER full").unwrap();
    assert_eq!(ada.sync(&link).await.unwrap().sent, 2);
}

#[tokio::test]
async fn two_servers_on_one_database_settle_as_one() {
    let db = Db::memory("sync-two", 4).unwrap();
    let start =
        || InMemory::new(start(&db, ConflictPolicy::ServerAuthority, Access::Everyone), "ada");
    let (one, two) = (start(), start());
    let (mut laptop, mut phone) = (replica(1), replica(2));
    laptop.put(&note("n1", "v1")).unwrap();
    laptop.sync(&one).await.unwrap();
    phone.sync(&two).await.unwrap();
    assert_eq!(phone.get("n1").unwrap().text, "v1");
    laptop.put(&note("n1", "laptop's")).unwrap();
    phone.put(&note("n1", "phone's")).unwrap();
    assert_eq!(laptop.sync(&one).await.unwrap().sent, 1);
    assert_eq!(phone.sync(&two).await.unwrap().refused, 1, "outdated at the other one too");
    phone.put(&note("n1", "phone's, from the laptop's")).unwrap();
    assert_eq!(phone.sync(&two).await.unwrap().sent, 1);
    laptop.sync(&one).await.unwrap();
    assert_eq!(laptop.list(), phone.list());
}

#[tokio::test]
async fn records_are_not_served_under_an_access_that_would_mix_them() {
    let db = Db::memory("sync-access", 2).unwrap();
    drop(start(&db, ConflictPolicy::LastWriterWins, Access::Owner));
    let shared =
        SyncServer::new().collection::<Note>(ConflictPolicy::LastWriterWins, 1, Access::Everyone);
    let error = shared.with_database(db.clone()).err().unwrap().to_string();
    assert!(error.contains("Access::Owner"), "{error}");

    // One added after the database was given would escape that check.
    let late = SyncServer::new().with_database(db).unwrap().collection::<Note>(
        ConflictPolicy::LastWriterWins,
        1,
        Access::Everyone,
    );
    let late = InMemory::new(Arc::new(Mutex::new(late)), "ada");
    let error = replica(1).sync(&late).await.unwrap_err();
    assert!(error.to_string().contains("with_database"), "{error}");
}
