//! A sync server that keeps its records in the server's database goes on
//! after a restart, and shares them with the others on it (L9-F28).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rustnative_server::db::Db;
use rustnative_sync::replica::{
    Access, Filter, Operation, PAGE, Pull, PullReply, Push, PushReply, SyncTransport,
};
use rustnative_sync::{
    Conflict, ConflictPolicy, HlcClock, InMemory, Record, SyncError, SyncServer, SyncedCollection,
    Wait, Wrote,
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

/// A server that keeps nothing: each one has an epoch of its own.
fn start_in_memory(policy: ConflictPolicy) -> Arc<Mutex<SyncServer>> {
    Arc::new(Mutex::new(SyncServer::new().collection::<Note>(policy, 1, Access::Owner)))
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
    ada.restore_unowned(unsent).unwrap();
    ada.sync(&link).await.unwrap();
    assert_eq!((ada.pending(), ada.get("n1").unwrap().text.as_str()), (0, "ada's"));
    assert_eq!(ada.conflicts(), Vec::new(), "the server has just what she wrote");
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
    db.blocking_writer().unwrap().execute("DELETE FROM _sync_records WHERE id = 'n2'", []).unwrap();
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
    assert_eq!(db.blocking_writer().unwrap().execute(broken, []).unwrap(), 1);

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
    db.blocking_writer().unwrap().execute_batch(full).unwrap();
    let link = InMemory::new(server, "ada");
    let mut ada = replica(1);
    ada.put(&note("n1", "x")).unwrap();
    ada.put(&note("n2", "x")).unwrap();
    let error = ada.sync(&link).await.unwrap_err();
    let SyncError::Unreachable(why) = &error else { panic!("{error:?}") };
    assert!(why.to_string().contains("full"), "{why}");
    // ERR-1: SQLite's own error, not only its text.
    let sqlite = why.as_error().source().and_then(|cause| cause.downcast_ref());
    assert!(
        matches!(sqlite, Some(rustnative_server::db::rusqlite::Error::SqliteFailure(..))),
        "{why:?}"
    );
    assert_eq!(ada.pending(), 2, "both are still to be sent");
    assert!(!woken.has_changed().unwrap(), "and nobody was told");
    let count = "SELECT count(*) FROM _sync_records";
    let stored: i64 = db.get().unwrap().query_row(count, [], |row| row.get(0)).unwrap();
    assert_eq!(stored, 0, "n1 was not stored without n2");

    db.blocking_writer().unwrap().execute_batch("DROP TRIGGER full").unwrap();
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

/// A line that breaks after `pulls` more pages.
struct Breaking {
    link: InMemory,
    pulls: AtomicUsize,
    /// Whether a push is passed on and answered.
    answers: bool,
}

impl Breaking {
    fn after(link: InMemory, pulls: usize) -> Self {
        Self { link, pulls: AtomicUsize::new(pulls), answers: true }
    }
}

#[async_trait::async_trait]
impl SyncTransport for Breaking {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        if !self.answers {
            return Ok(PushReply { accepted: Vec::new(), refused: Vec::new(), epoch: 0 });
        }
        self.link.push(push).await
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        let left = self.pulls.load(Ordering::Relaxed);
        self.pulls.store(left.saturating_sub(1), Ordering::Relaxed);
        if left == 0 {
            return Err(SyncError::Unreachable("the line broke".into()));
        }
        self.link.pull(pull).await
    }
}

/// The replica as the next start of its app finds it.
fn started_again(closed: &SyncedCollection<Note>, id: u64) -> SyncedCollection<Note> {
    let mut again = replica(id);
    again.restore_unowned(closed.snapshot().unwrap()).unwrap();
    again
}

/// `count` notes, `n0000` and on, sent by a replica of their own.
async fn fill(link: &InMemory, count: usize, text: &str) {
    let mut writer = replica(9);
    for index in 0..count {
        writer.put(&note(&format!("n{index:04}"), text)).unwrap();
    }
    assert_eq!(writer.sync(link).await.unwrap().sent, count);
}

// L9-F28: the first page of the new server's records moved the replica to its
// epoch. Cut off there, it kept what the server lacks for ever, and the edit
// of an old record was taken for one of the new record with that number.
#[tokio::test]
async fn a_reading_that_is_cut_off_goes_on_from_there_and_leaves_no_mix() {
    for restarted in [false, true] {
        let new_server = || start_in_memory(ConflictPolicy::ServerAuthority);
        let old = InMemory::new(new_server(), "ada");
        fill(&old, PAGE + 200, "old").await;
        let mut laptop = replica(1);
        laptop.put(&note("z-gone", "old")).unwrap();
        laptop.sync(&old).await.unwrap();
        let before = laptop.list();
        assert_eq!(before.len(), PAGE + 201);

        let link = InMemory::new(new_server(), "ada");
        fill(&link, PAGE + 100, "new").await;
        let breaking = Breaking::after(link, 1);
        assert!(laptop.sync(&breaking).await.is_err(), "the second page does not come");
        assert_eq!(laptop.list(), before, "it shows what it had, not some of each");
        assert!(!laptop.is_complete());
        if restarted {
            laptop = started_again(&laptop, 1);
            assert_eq!(laptop.list(), before);
        }
        // An edit of the old record; the new one has the same number.
        let edited = format!("n{:04}", PAGE + 50);
        laptop.put(&note(&edited, "edit of the old one")).unwrap();

        breaking.pulls.store(1, Ordering::Relaxed);
        let report =
            laptop.sync(&breaking).await.expect("one page is left, the first is not read again");
        assert_eq!((report.sent, report.refused), (0, 1), "its base is no record of this server's");
        assert_eq!((report.received, laptop.is_complete()), (PAGE + 100, true));
        let wrote = Wrote::Record(note(&edited, "edit of the old one"));
        assert_eq!(laptop.conflicts(), [Conflict { id: edited.clone(), wrote }]);
        assert_eq!(laptop.get("z-gone"), None, "the server lacks it");
        let list = laptop.list();
        assert_eq!(list.len(), PAGE + 100);
        assert!(list.iter().all(|note| note.text == "new"));

        // And it goes on as any other replica.
        laptop.put(&note(&edited, "edit of the new one")).unwrap();
        assert_eq!(laptop.sync(&breaking.link).await.unwrap().sent, 1);
    }
}

// Second pass 3: after a restart in the middle of a reading, the clock never
// heard of the pages read before it, and an edit of what was on them lost.
#[tokio::test]
async fn an_edit_after_a_restart_is_later_than_what_a_cut_off_reading_had() {
    let time = rustnative_core::ManualClock::new();
    let now = std::time::Duration::from_secs(1_700_000_000);
    let clock = |id, ahead| {
        let zero = now + std::time::Duration::from_secs(ahead);
        Arc::new(HlcClock::with_clock(id, Arc::new(time.clone()), zero))
    };
    let new_server = || {
        let server =
            SyncServer::new().with_clock(HlcClock::with_clock(0, Arc::new(time.clone()), now));
        let server = server.collection::<Note>(ConflictPolicy::LastWriterWins, 1, Access::Owner);
        InMemory::new(Arc::new(Mutex::new(server)), "ada")
    };
    let mut phone = SyncedCollection::<Note>::new(clock(1, 0));
    phone.sync(&new_server()).await.unwrap();

    // Another server: its first page is of a tablet 40 s ahead, and its last
    // one, which arrives after the restart, of a device that is not.
    let link = new_server();
    let mut tablet = SyncedCollection::<Note>::new(clock(2, 40));
    for index in 0..PAGE {
        tablet.put(&note(&format!("n{index:04}"), "on the tablet")).unwrap();
    }
    assert_eq!(tablet.sync(&link).await.unwrap().sent, PAGE);
    let mut laptop = SyncedCollection::<Note>::new(clock(3, 0));
    laptop.put(&note("z", "on the laptop")).unwrap();
    assert_eq!(laptop.sync(&link).await.unwrap().sent, 1);

    let breaking = Breaking::after(link, 1);
    assert!(phone.sync(&breaking).await.is_err(), "the second page does not come");
    let mut again = SyncedCollection::<Note>::new(clock(1, 0));
    again.restore_unowned(phone.snapshot().unwrap()).unwrap();
    again.sync(&breaking.link).await.unwrap();
    again.put(&note("n0000", "on the phone, after it")).unwrap();
    let report = again.sync(&breaking.link).await.unwrap();
    assert_eq!((report.sent, report.refused), (1, 0), "{report:?}");
}

// L9-F28: a first sync has nothing to mix the pages with.
#[tokio::test]
async fn a_first_sync_shows_each_page_as_it_arrives_and_says_that_more_are_missing() {
    let link = InMemory::new(start_in_memory(ConflictPolicy::ServerAuthority), "ada");
    fill(&link, PAGE + 1, "x").await;
    let breaking = Breaking::after(link, 1);
    let mut laptop = replica(1);
    assert!(!laptop.is_complete(), "it has read nothing");
    assert!(laptop.sync(&breaking).await.is_err());
    assert_eq!((laptop.list().len(), laptop.is_complete()), (PAGE, false));

    // An edit of a record that is there is no conflict.
    laptop.put(&note("n0001", "mine")).unwrap();
    laptop.put(&note("mine", "mine")).unwrap();
    // The push arrives, the page after it does not.
    assert!(laptop.sync(&breaking).await.is_err());
    let mut laptop = started_again(&laptop, 1);
    assert_eq!((laptop.pending(), laptop.list().len(), laptop.is_complete()), (0, PAGE + 1, false));
    assert_eq!(laptop.conflicts(), Vec::new());
    let report = laptop.sync(&breaking.link).await.unwrap();
    assert_eq!((report.received, laptop.is_complete()), (3, true), "the last page only");
    assert_eq!(laptop.list().len(), PAGE + 2);
    assert_eq!(laptop.get("n0001").unwrap().text, "mine");
}

// L9-F28: the server that accepted its first write is gone before it read a
// page of it.
#[tokio::test]
async fn a_first_sync_drops_what_only_an_earlier_server_had() {
    let lost = InMemory::new(start_in_memory(ConflictPolicy::ServerAuthority), "ada");
    let breaking = Breaking::after(lost, 0);
    let mut laptop = replica(1);
    laptop.put(&note("lost", "x")).unwrap();
    assert!(laptop.sync(&breaking).await.is_err());
    assert_eq!((laptop.pending(), laptop.list().len()), (0, 1), "accepted, and shown");

    let link = InMemory::new(start_in_memory(ConflictPolicy::ServerAuthority), "ada");
    fill(&link, PAGE + 1, "x").await;
    let breaking = Breaking::after(link, 1);
    assert!(laptop.sync(&breaking).await.is_err());
    assert_eq!(laptop.list().len(), PAGE + 1, "it may be on a page to come");
    laptop.sync(&breaking.link).await.unwrap();
    assert_eq!((laptop.get("lost"), laptop.list().len()), (None, PAGE + 1));
}

// L9-F28: an edit made while everything is read again is refused, for its base
// is of no known server, and only a count said so: the text was gone.
#[tokio::test]
async fn an_edit_refused_during_a_reading_is_a_conflict_with_its_text() {
    let policy = ConflictPolicy::ServerAuthority;
    let mut laptop = replica(1);
    laptop.put(&note("old", "x")).unwrap();
    laptop.sync(&InMemory::new(start_in_memory(policy.clone()), "ada")).await.unwrap();
    let link = InMemory::new(start_in_memory(policy), "ada");
    fill(&link, PAGE + 1, "x").await;
    let breaking = Breaking::after(link, 1);
    laptop.put(&note("letter", "first text")).unwrap();
    assert!(laptop.sync(&breaking).await.is_err());
    assert_eq!((laptop.pending(), laptop.is_complete()), (0, false), "accepted, and half read");

    laptop.put(&note("letter", "second text")).unwrap();
    let report = laptop.sync(&breaking.link).await.unwrap();
    assert_eq!((report.sent, report.refused), (0, 1), "the application is told");
    let mut laptop = started_again(&laptop, 1);
    assert_eq!(laptop.get("letter").unwrap().text, "first text", "the server's copy");
    let text = note("letter", "second text");
    let wrote = Wrote::Record(text.clone());
    assert_eq!(laptop.conflicts(), [Conflict { id: "letter".into(), wrote }]);

    // The person keeps their text.
    laptop.put(&text).unwrap();
    laptop.dismiss_conflict("letter");
    assert_eq!(laptop.sync(&breaking.link).await.unwrap().sent, 1);
    assert_eq!(laptop.get("letter").unwrap().text, "second text");
    assert_eq!(laptop.conflicts(), Vec::new());

    // Refused as an ordinary conflict: a deletion of what someone changed.
    let mut phone = replica(2);
    phone.sync(&breaking.link).await.unwrap();
    laptop.delete("letter");
    phone.put(&note("letter", "third text")).unwrap();
    phone.sync(&breaking.link).await.unwrap();
    assert_eq!(laptop.sync(&breaking.link).await.unwrap().refused, 1);
    assert_eq!(laptop.conflicts(), [Conflict { id: "letter".into(), wrote: Wrote::Deletion }]);
    assert_eq!(laptop.get("letter").unwrap().text, "third text");
}

/// A [`Note`] of the next version of the application, which has forgotten how
/// to read the earlier one's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Titled {
    id: String,
    title: String,
}

impl Record for Titled {
    const COLLECTION: &'static str = "notes";
    const VERSION: u32 = 2;
    fn id(&self) -> String {
        self.id.clone()
    }
}

// L9-F28: a text that an updated application cannot read was shown as a
// deletion, and a deletion took the place of a text nobody had settled.
#[tokio::test]
async fn a_refused_text_is_never_taken_for_a_deletion() {
    let link = InMemory::new(start_in_memory(ConflictPolicy::ServerAuthority), "ada");
    fill(&link, 1, "theirs").await;
    let mut laptop = replica(1);
    let mine = note("n0000", "mine");
    laptop.put(&mine).unwrap();
    assert_eq!(laptop.sync(&link).await.unwrap().refused, 1);

    // The deletion is based on what a third device changes meanwhile.
    laptop.delete("n0000");
    let mut phone = replica(2);
    phone.sync(&link).await.unwrap();
    phone.put(&note("n0000", "theirs again")).unwrap();
    phone.sync(&link).await.unwrap();
    assert_eq!(laptop.sync(&link).await.unwrap().refused, 1);
    let wrote = Wrote::Record(mine.clone());
    assert_eq!(laptop.conflicts(), [Conflict { id: "n0000".into(), wrote }]);

    let mut updated = SyncedCollection::<Titled>::new(Arc::new(HlcClock::new(1)));
    updated.restore_unowned(laptop.snapshot().unwrap()).unwrap();
    let wrote = Wrote::Unreadable { value: serde_json::to_value(&mine).unwrap(), version: 1 };
    assert_eq!(updated.conflicts(), [Conflict { id: "n0000".into(), wrote }]);
}

// L9-F28: the server had said nothing yet of a write as everything was read
// again.
#[tokio::test]
async fn a_write_the_server_has_not_answered_stays_through_a_reading() {
    let policy = ConflictPolicy::ServerAuthority;
    let mut laptop = replica(1);
    laptop.put(&note("n0000", "old")).unwrap();
    laptop.sync(&InMemory::new(start_in_memory(policy.clone()), "ada")).await.unwrap();
    let link = InMemory::new(start_in_memory(policy), "ada");
    fill(&link, 2, "new").await;
    laptop.put(&note("n0000", "mine")).unwrap();
    let breaking = Breaking { answers: false, ..Breaking::after(link, 1) };
    laptop.sync(&breaking).await.unwrap();
    assert_eq!((laptop.pending(), laptop.list().len()), (1, 2));
    assert_eq!(laptop.get("n0000").unwrap().text, "mine", "it is still to be settled");
    // Its base is the number that the new server's record has too.
    let report = laptop.sync(&breaking.link).await.unwrap();
    assert_eq!((report.sent, report.refused, laptop.conflicts().len()), (0, 1, 1));
    assert_eq!(laptop.get("n0000").unwrap().text, "new");
}

/// An older copy of the records, with only `a` in it, is put back after a push.
struct PutBack(InMemory, Db);

#[async_trait::async_trait]
impl SyncTransport for PutBack {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        let reply = self.0.push(push).await;
        let writer = self.1.blocking_writer().unwrap();
        writer.execute("DELETE FROM _sync_records WHERE id <> 'a'", []).unwrap();
        reply
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        self.0.pull(pull).await
    }
}

// The number a push was answered with was somebody else's afterwards.
#[tokio::test]
async fn a_number_from_before_an_older_copy_was_put_back_is_no_base() {
    let db = Db::memory("sync-older-push", 2).unwrap();
    let link = InMemory::new(start(&db, ConflictPolicy::ServerAuthority, Access::Owner), "ada");
    let mut laptop = replica(1);
    for id in ["a", "z1", "z2"] {
        laptop.put(&note(id, "laptop's")).unwrap();
    }
    laptop.sync(&link).await.unwrap();
    let epoch = laptop.epoch();
    laptop.put(&note("n1", "laptop's")).unwrap();
    laptop.sync(&PutBack(link.clone(), db)).await.unwrap();
    assert_eq!((laptop.epoch(), laptop.list().len()), (epoch, 1), "it read again");

    let mut phone = replica(2);
    for id in ["p1", "p2", "n1"] {
        phone.put(&note(id, "phone's")).unwrap();
        phone.sync(&link).await.unwrap();
    }
    assert_eq!(phone.cursor(), 4, "the number that the laptop's had");
    laptop.put(&note("n1", "laptop's again")).unwrap();
    let report = laptop.sync(&link).await.unwrap();
    assert_eq!((report.sent, report.refused), (0, 1));
    assert_eq!(laptop.get("n1").unwrap().text, "phone's");
    assert_eq!(laptop.conflicts().len(), 1);
}

// The same for a replica that has read nothing from this server: that it is
// told to read all is no sign of an older copy.
#[tokio::test]
async fn nor_is_it_for_a_replica_that_begins_with_the_server() {
    let other = InMemory::new(start_in_memory(ConflictPolicy::ServerAuthority), "ada");
    let mut moved = replica(4);
    moved.put(&note("m", "of another server")).unwrap();
    moved.sync(&other).await.unwrap();
    for (name, mut laptop) in [("sync-older-first", replica(1)), ("sync-older-moved", moved)] {
        let db = Db::memory(name, 2).unwrap();
        let served = start(&db, ConflictPolicy::ServerAuthority, Access::Owner);
        let link = InMemory::new(served, "ada");
        let mut tablet = replica(3);
        for id in ["a", "z1", "z2"] {
            tablet.put(&note(id, "tablet's")).unwrap();
        }
        tablet.sync(&link).await.unwrap();
        laptop.put(&note("n1", "laptop's")).unwrap();
        laptop.sync(&PutBack(link.clone(), db)).await.unwrap();
        assert_eq!((laptop.cursor(), laptop.list().len()), (1, 1), "{name}: only `a` is left");

        let mut phone = replica(2);
        for id in ["p1", "p2", "n1"] {
            phone.put(&note(id, "phone's")).unwrap();
            phone.sync(&link).await.unwrap();
        }
        assert_eq!(phone.cursor(), 4, "{name}: the number that the laptop's had");
        laptop.put(&note("n1", "laptop's again")).unwrap();
        let report = laptop.sync(&link).await.unwrap();
        assert_eq!((report.sent, report.refused), (0, 1), "{name}");
        assert_eq!(laptop.get("n1").unwrap().text, "phone's", "{name}");
        assert_eq!(laptop.conflicts().len(), 1, "{name}");
    }
}

/// An older copy of the records, without `z…`, is put back after a push, and
/// a phone writes three between the first page and the next.
struct WrittenPast(InMemory, Db);

#[async_trait::async_trait]
impl SyncTransport for WrittenPast {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        let reply = self.0.push(push).await;
        let writer = self.1.blocking_writer().unwrap();
        writer.execute("DELETE FROM _sync_records WHERE id LIKE 'z%'", []).unwrap();
        reply
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        let reply = self.0.pull(pull).await?;
        if matches!(reply, PullReply::Changes { reset: true, .. }) {
            let mut phone = replica(3);
            for id in ["p1", "p2", "z3"] {
                phone.put(&note(id, "phone's")).unwrap();
            }
            phone.sync(&self.0).await?;
        }
        Ok(reply)
    }
}

// The number is not past the cursor any more once the reading is over, and
// nothing is said of the record that has it now: the filter does not want it.
#[tokio::test]
async fn nor_is_it_once_others_have_written_past_it() {
    let db = Db::memory("sync-older-past", 2).unwrap();
    let link = InMemory::new(start(&db, ConflictPolicy::ServerAuthority, Access::Owner), "ada");
    fill(&link, PAGE + 100, "x").await;
    let mut laptop = replica(1).filtered(Filter { field: "text".into(), value: "x".into() });
    laptop.put(&note("z1", "x")).unwrap();
    laptop.put(&note("z2", "x")).unwrap();
    laptop.sync(&link).await.unwrap();
    laptop.put(&note("z3", "x")).unwrap();
    laptop.sync(&WrittenPast(link.clone(), db)).await.unwrap();
    let read = u64::try_from(PAGE).unwrap() + 103;
    assert_eq!((laptop.cursor(), laptop.list().len()), (read, PAGE + 100), "it read again");

    laptop.put(&note("z3", "x")).unwrap();
    let report = laptop.sync(&link).await.unwrap();
    assert_eq!((report.sent, report.refused, laptop.conflicts().len()), (0, 1, 1));
}

// L9-F28: an older copy put back has the old epoch, and a number of it may
// have been given to another write since.
#[tokio::test]
async fn a_base_from_before_an_older_copy_was_put_back_is_not_trusted() {
    let db = Db::memory("sync-older-pages", 2).unwrap();
    let link = InMemory::new(start(&db, ConflictPolicy::ServerAuthority, Access::Owner), "ada");
    fill(&link, PAGE + 100, "x").await;
    let mut laptop = replica(1);
    for id in ["z1", "z2"] {
        laptop.put(&note(id, "laptop's")).unwrap();
        laptop.sync(&link).await.unwrap();
    }
    db.blocking_writer()
        .unwrap()
        .execute("DELETE FROM _sync_records WHERE id LIKE 'z%'", [])
        .unwrap();
    let mut phone = replica(2);
    phone.put(&note("z1", "phone's")).unwrap();
    assert_eq!(phone.sync(&link).await.unwrap().sent, 1, "it has the number z1 had");

    let breaking = Breaking::after(link, 1);
    assert!(laptop.sync(&breaking).await.is_err(), "it is told to read again, and is cut off");
    laptop.put(&note("z1", "edit of the laptop's")).unwrap();
    let report = laptop.sync(&breaking.link).await.unwrap();
    assert_eq!((report.sent, report.refused), (0, 1));
    assert_eq!(laptop.get("z1").unwrap().text, "phone's");
    assert_eq!((laptop.get("z2"), laptop.list()), (None, phone.list()));
}
