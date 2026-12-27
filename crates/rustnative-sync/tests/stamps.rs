//! A stamp far in the future inside a record's value wins for the server's
//! drift bound at most, whatever settles the record (L9-F12): the registers
//! and maps of `rustnative_sync` keep their own stamps, which every replica
//! would otherwise believe for good.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustnative_core::ManualClock;
use rustnative_server::db::Db;
use rustnative_sync::replica::Access;
use rustnative_sync::{
    Change, ConflictPolicy, Crdt, Hlc, HlcClock, InMemory, LwwMap, LwwRegister, Push, Record, Rga,
    SyncServer, SyncedCollection,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const EPOCH: Duration = Duration::from_secs(1_700_000_000);
/// Past the drift bound of 60 s.
const PAST_THE_BOUND: Duration = Duration::from_secs(61);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Board {
    id: String,
    title: LwwRegister<String>,
    cells: LwwMap<String, String>,
}

impl Record for Board {
    const COLLECTION: &'static str = "boards";
    fn id(&self) -> String {
        self.id.clone()
    }
}

fn merge() -> ConflictPolicy {
    ConflictPolicy::Merge(Arc::new(|server, client| {
        let read = |value: &Value| serde_json::from_value::<Board>(value.clone()).unwrap();
        let (mut board, theirs) = (read(server), read(client));
        board.title.merge(&theirs.title);
        board.cells.merge(&theirs.cells);
        serde_json::to_value(board).unwrap()
    }))
}

/// A device, with the clock its registers and its collection share.
struct Device {
    clock: Arc<HlcClock>,
    boards: SyncedCollection<Board>,
    link: InMemory,
}

impl Device {
    fn new(id: u64, time: &ManualClock, epoch: Duration, server: &Arc<Mutex<SyncServer>>) -> Self {
        let clock = Arc::new(HlcClock::with_clock(id, Arc::new(time.clone()), epoch));
        let boards = SyncedCollection::new(Arc::clone(&clock));
        Self { clock, boards, link: InMemory::new(Arc::clone(server), "ada") }
    }

    /// Writes `text` as the title and a cell, as a component does: onto what
    /// this device holds.
    fn write(&mut self, text: &str) {
        let stamp = self.clock.now();
        let mut board = self.boards.get("b").unwrap_or_else(|| Board {
            id: "b".into(),
            title: LwwRegister::new(text.into(), stamp),
            cells: LwwMap::default(),
        });
        board.title.set(text.into(), stamp);
        board.cells.insert("cell".into(), text.into(), stamp);
        self.boards.put(&board).unwrap();
    }

    async fn sync(&mut self) {
        self.boards.sync(&self.link).await.unwrap();
    }

    /// What it shows: the title and the cell.
    fn shown(&self) -> (String, String) {
        let board = self.boards.get("b").unwrap();
        (board.title.get().clone(), board.cells.get(&"cell".into()).unwrap().clone())
    }
}

fn both(text: &str) -> (String, String) {
    (text.into(), text.into())
}

fn far_future() -> Duration {
    Duration::from_millis(u64::MAX - 1_000_000)
}

fn server(policy: ConflictPolicy, time: &ManualClock) -> SyncServer {
    SyncServer::new()
        .with_clock(HlcClock::with_clock(0, Arc::new(time.clone()), EPOCH))
        .collection::<Board>(policy, 1, Access::Owner)
}

#[tokio::test]
async fn a_register_stamped_far_ahead_wins_for_the_drift_bound_at_most() {
    for policy in [merge(), ConflictPolicy::LastWriterWins, ConflictPolicy::ServerAuthority] {
        let name = format!("{policy:?}");
        let time = ManualClock::new();
        let server = Arc::new(Mutex::new(server(policy, &time)));
        let mut wrong = Device::new(1, &time, far_future(), &server);
        let mut right = Device::new(2, &time, EPOCH, &server);

        wrong.write("from the future");
        wrong.sync().await;
        right.sync().await;
        assert_eq!(right.shown(), both("from the future"), "{name}");

        time.advance(PAST_THE_BOUND);
        right.write("later");
        assert_eq!(right.shown(), both("later"), "{name}: the device takes its own edit");
        right.sync().await;
        assert_eq!(right.shown(), both("later"), "{name}: and so does the server");
        wrong.sync().await;
        assert_eq!(wrong.boards.get("b"), right.boards.get("b"), "{name}: they agree");
    }
}

/// Both write at once, again and again, and the device with the wrong clock
/// holds the larger stamp until it has pushed.
#[tokio::test]
async fn two_devices_and_the_server_agree_after_every_exchange() {
    let time = ManualClock::new();
    let server = Arc::new(Mutex::new(server(merge(), &time)));
    let mut wrong = Device::new(1, &time, far_future(), &server);
    let mut right = Device::new(2, &time, EPOCH, &server);
    for round in 0..4 {
        time.advance(PAST_THE_BOUND);
        wrong.write(&format!("wrong {round}"));
        right.write(&format!("right {round}"));
        // Whichever is first.
        if round % 2 == 0 {
            wrong.sync().await;
            right.sync().await;
        } else {
            right.sync().await;
            wrong.sync().await;
        }
        wrong.sync().await;
        right.sync().await;
        let held = wrong.boards.get("b").unwrap();
        assert_eq!(right.boards.get("b").as_ref(), Some(&held), "round {round}");
        let limit = u64::try_from((EPOCH + PAST_THE_BOUND * (round + 1)).as_millis()).unwrap();
        assert_eq!(held.title.stamp().wall, limit + 60_000, "what the server kept");
        let mut fresh = Device::new(3, &time, EPOCH, &server);
        fresh.sync().await;
        assert_eq!(fresh.boards.get("b"), Some(held), "the server holds the same");
    }
    time.advance(PAST_THE_BOUND);
    right.write("the last word");
    right.sync().await;
    wrong.sync().await;
    assert_eq!((wrong.shown(), right.shown()), (both("the last word"), both("the last word")));
}

fn push(server: &mut SyncServer, value: Value) -> Value {
    let change = Change {
        collection: "boards".into(),
        id: "b".into(),
        value: Some(value),
        stamp: Hlc { wall: u64::MAX, counter: 0, replica: 1 },
        version: 1,
        base: 0,
        sequence: 0,
    };
    let push = Push { changes: vec![change], versions: BTreeMap::new(), epoch: 0 };
    server.push("ada", push).unwrap().accepted.remove(0).value.unwrap()
}

#[test]
fn clamping_a_value_again_changes_nothing() {
    let time = ManualClock::new();
    let mut server = server(merge(), &time);
    let far = Hlc { wall: u64::MAX, counter: 9, replica: 1 };
    let mut cells = LwwMap::default();
    cells.insert("cell".to_owned(), "x".to_owned(), far);
    cells.remove("gone".to_owned(), far);
    let board = Board { id: "b".into(), title: LwwRegister::new("x".into(), far), cells };
    let once = push(&mut server, serde_json::to_value(&board).unwrap());
    let limit = 1_700_000_000_000_u64 + 60_000;
    let kept = json!({ "wall": limit, "counter": 0, "replica": 1 });
    assert_eq!(once["title"]["stamp"], kept);
    assert_eq!(once["cells"]["entries"]["cell"]["stamp"], kept);
    assert_eq!(once["cells"]["entries"]["gone"]["stamp"], kept, "a removal is a write too");
    for _ in 0..2 {
        assert_eq!(push(&mut server, once.clone()), once);
        time.advance(Duration::from_secs(30));
    }
}

#[test]
fn only_the_stamps_of_registers_are_clamped() {
    let time = ManualClock::new();
    let far = |counter| Hlc { wall: u64::MAX, counter, replica: 1 };
    let mut text = Rga::<char>::default();
    text.insert(0, 'a', far(1));
    text.insert(1, 'b', far(2));
    let own = json!({
        // Names of elements: two would become one.
        "text": serde_json::to_value(&text).unwrap(),
        // Not a register's stamp.
        "entry": { "stamp": far(1) },
        "pair": ["x", [u64::MAX, 1, 2]],
        "event": { "value": 1, "stamp": "2026-12-27" },
        "sample": { "value": 1, "stamp": { "wall": u64::MAX, "unit": "ms" } },
        "seen": { "wall": u64::MAX, "counter": 1, "replica": 1 },
        // One within the bound.
        "near": { "value": 1, "stamp": { "wall": 1_700_000_060_000_u64, "counter": 7, "replica": 1 } },
    });
    let mut server = server(ConflictPolicy::LastWriterWins, &time);
    assert_eq!(push(&mut server, own.clone()), own);
}

/// serde passes over a field it does not know, so a register may have more
/// than the two, and its stamp more than the three.
#[test]
fn a_register_with_more_fields_is_clamped_too() {
    let time = ManualClock::new();
    let mut server = server(merge(), &time);
    let stamp = json!({ "wall": u64::MAX, "counter": 0, "replica": 1, "x": 0 });
    let forged = json!({
        "id": "b",
        "title": { "value": "x", "stamp": stamp, "y": 0 },
        "cells": { "entries": { "cell": { "value": null, "stamp": stamp, "y": 0 } } },
    });
    let kept = push(&mut server, forged);
    let board: Board = serde_json::from_value(kept.clone()).expect("it is a board");
    let limit = 1_700_000_000_000_u64 + 60_000;
    assert_eq!(board.title.stamp().wall, limit);
    assert_eq!(kept["cells"]["entries"]["cell"]["stamp"]["wall"], limit);
}

/// What the server does not know for a register is none for a replica either:
/// it would keep a stamp that nobody held to the bound.
#[test]
fn a_register_is_read_in_the_form_the_server_knows_only() {
    let stamp = json!({ "wall": u64::MAX, "counter": 0, "replica": 1 });
    let list = json!([u64::MAX, 0, 1]);
    for forged in [
        json!(["x", stamp]),
        json!(["x", list]),
        json!({ "value": "x", "stamp": list }),
        // In a map a removal, if the value may be missing.
        json!({ "stamp": stamp }),
    ] {
        let register = serde_json::from_value::<LwwRegister<Option<String>>>(forged.clone());
        assert!(register.is_err(), "{forged}");
        let text = serde_json::from_str::<LwwRegister<Option<String>>>(&forged.to_string());
        assert!(text.is_err(), "{forged}");
        let map = json!({ "entries": { "cell": forged } });
        assert!(serde_json::from_value::<LwwMap<String, String>>(map).is_err(), "{forged}");
    }
    let register = LwwRegister::new(None::<String>, Hlc { wall: 1, counter: 2, replica: 3 });
    let text = serde_json::to_string(&register).unwrap();
    assert_eq!(serde_json::from_str::<LwwRegister<Option<String>>>(&text).unwrap(), register);
}

/// A record that was stored before the server looked into values.
#[tokio::test]
async fn a_poisoned_record_in_the_database_recovers() {
    let time = ManualClock::new();
    let db = Db::memory("sync-poisoned", 2).unwrap();
    let server = Arc::new(Mutex::new(server(merge(), &time).with_database(db.clone()).unwrap()));
    let mut device = Device::new(2, &time, EPOCH, &server);
    device.write("first");
    device.sync().await;
    {
        let connection = db.blocking_writer().unwrap();
        let read = "SELECT change FROM _sync_records";
        let change: String = connection.query_row(read, [], |row| row.get(0)).unwrap();
        let mut change: Value = serde_json::from_str(&change).unwrap();
        change["value"]["title"] =
            json!({ "value": "stuck", "stamp": { "wall": u64::MAX, "counter": 0, "replica": 9 } });
        connection.execute("UPDATE _sync_records SET change = ?1", [change.to_string()]).unwrap();
    }
    device.write("second");
    device.sync().await;
    assert_eq!(device.shown().0, "stuck", "it is held to the bound from here on");
    time.advance(PAST_THE_BOUND);
    device.write("third");
    device.sync().await;
    assert_eq!(device.shown(), both("third"));
}
